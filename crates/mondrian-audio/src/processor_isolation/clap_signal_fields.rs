//! Borrowed signal storage of the same retained CLAP object.
//! Inline and scoped DSP paths use the one production parameter/PCM algorithm.

use super::clap_discovery::{MAX_INPUT_PORTS, MAX_OUTPUT_PORTS};
use super::clap_output_events::{ClapOutputEvents, ClapOutputOrigin};
use super::clap_parameter_events::ClapInputEvents;
use super::clap_speaker_layout::{LaneOrder, PortLaneOrders, MAX_SURROUND_CHANNELS};
use super::clap_worker::{clap_transport, invalid, ClapHost, ClapHostShared, ClapPlaybackCycle};
use super::native_configuration_control::NativeConfigurationPhase;
use super::IsolatedAudioProcessorWorkerBlock;
use crate::{AudioProcessorAuxiliaryInputContract, AudioProcessorHostError, AudioProcessorTail};
use arrayvec::ArrayVec;
use clack_extensions::tail::{PluginTail, TailLength};
use clack_host::events::{EventFlags, EventHeader};
use clack_host::prelude::{
    AudioPortBuffer, AudioPortBufferType, AudioPorts, InputAudioBuffers, InputChannel,
    PluginAudioProcessor, ProcessStatus,
};
use mondrian_core::{MusicalTimeReference, TimelineTransportActivity};
use std::sync::atomic::Ordering;

// Ordinary sample progression belongs to the existing graph cursor.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ClapTransportContext {
    activity: Option<TimelineTransportActivity>,
    music: Option<MusicalTimeReference>,
    cycle: Option<[i64; 2]>,
}

#[derive(Default)]
pub(super) enum ClapProcessingActivity {
    #[default]
    Running,
    Tail {
        context: ClapTransportContext,
        quiet_frames: usize,
    },
    Sleeping(ClapTransportContext),
}

pub(super) struct ClapMainInputConversion {
    pub(super) mixer: crate::PreparedAudioChannelMixer,
    pub(super) samples: Vec<f32>,
}

impl ClapMainInputConversion {
    fn convert(
        &mut self,
        frames: usize,
        source: &[f32],
    ) -> Result<&[f32], AudioProcessorHostError> {
        let samples = frames
            .checked_mul(self.mixer.destination_layout().channel_count())
            .and_then(|extent| self.samples.get_mut(..extent))
            .ok_or_else(|| invalid("CLAP Main input conversion extent is invalid"))?;
        self.mixer
            .mix_into(
                crate::AudioKernelBackend::RuntimeVectorized,
                frames,
                source,
                samples,
            )
            .map_err(|_| invalid("CLAP Main input exceeds the prepared conversion shape"))?;
        if !mondrian_core::float_samples::all_finite_realtime(samples) {
            return Err(invalid(
                "CLAP Main input conversion produced non-finite PCM",
            ));
        }
        Ok(samples)
    }
}

pub(super) struct ClapSignalFields<'a> {
    pub(super) configuration_phase: &'a NativeConfigurationPhase,
    pub(super) note_ports: super::clap_note_input_contract::ClapNotePorts<'a>,
    pub(super) main_audio_input: super::ClapMainAudioInput,
    pub(super) main_input_conversion: Option<&'a mut ClapMainInputConversion>,
    pub(super) has_main_output: bool,
    pub(super) lane_orders: &'a PortLaneOrders,
    pub(super) input: &'a mut Vec<Vec<Vec<f32>>>,
    pub(super) output: &'a mut Vec<Vec<Vec<f32>>>,
    pub(super) auxiliary_outputs: &'a crate::AudioProcessorAuxiliaryOutputContract,
    pub(super) auxiliary_inputs: &'a AudioProcessorAuxiliaryInputContract,
    pub(super) input_ports: &'a mut AudioPorts,
    pub(super) output_ports: &'a mut AudioPorts,
    pub(super) parameter_lanes: &'a [super::clap_parameter_events::ClapParameterLane],
    pub(super) input_events: &'a mut ClapInputEvents,
    pub(super) output_events: &'a mut ClapOutputEvents,
    pub(super) generated_note_outputs:
        Option<&'a super::clap_generated_notes::GeneratedOutputRoster>,
    pub(super) last_end: &'a mut Option<i64>,
    pub(super) fresh_activation_available: &'a mut bool,
    pub(super) steady_sample: &'a mut u64,
    pub(super) activity: &'a mut ClapProcessingActivity,
    pub(super) native_tail: &'a mut AudioProcessorTail,
    pub(super) shared: &'a ClapHostShared,
}

#[cfg(test)]
mod parameter_benchmarks;

impl ClapSignalFields<'_> {
    /// The active CLAP parameter operation runs on this same exclusive DSP
    /// role. It cannot publish PCM, advance the transport or concurrent process.
    pub(super) fn flush_parameters(
        &mut self,
        native: &mut PluginAudioProcessor<ClapHost>,
        force: bool,
    ) -> Result<crate::NativeAudioAuthorParameterFlushOutcome, AudioProcessorHostError> {
        use crate::{
            NativeAudioAuthorParameterFlushOutcome as Outcome, NativeAudioAuthorRefusal as Refusal,
        };
        use clack_extensions::params::PluginParams;
        if !force
            && !native
                .access_shared_handler(|host| host.services.flush_requested.load(Ordering::Acquire))
        {
            return Ok(Outcome::Flushed);
        }
        if self.configuration_phase.blocked_request().is_some() {
            // Preserve the request for its actual owner lifecycle service.
            return Ok(Outcome::Refused(Refusal::AwaitingAcceptance));
        }
        let _audio_role = self.shared.enter_audio_thread();
        let Some(params) = native.plugin_handle().get_extension::<PluginParams>() else {
            return Ok(Outcome::Refused(Refusal::UnsupportedAdapter));
        };
        // Begin publication before claiming the request; exhaustion/busy cannot
        // consume a request without its actual exclusive native operation.
        let mut output = self
            .output_events
            .writer(ClapOutputOrigin::ActiveFlush)
            .map_err(|_| AudioProcessorHostError::NativeParameterSourceUnavailable)?;
        let claimed = native.access_shared_handler(|host| {
            host.services.flush_requested.swap(false, Ordering::AcqRel)
        });
        if !force && !claimed {
            return Ok(Outcome::Flushed);
        }
        let mut handle = native.plugin_handle();
        let empty = clack_host::events::io::InputEvents::empty();
        if self.last_end.is_some() {
            *self.fresh_activation_available = false;
        }
        params.flush_active(&mut handle, &empty, &mut output.as_output());
        // A flush can change the signal produced by an already active owner.
        *self.activity = ClapProcessingActivity::Running;
        // Requests made after the claim survive. The native void flush has now
        // completed; each output callback records its own success/refusal fact.
        Ok(Outcome::Flushed)
    }

    pub(super) fn process(
        &mut self,
        native: &mut PluginAudioProcessor<ClapHost>,
        mut block: IsolatedAudioProcessorWorkerBlock<'_>,
    ) -> Result<(), AudioProcessorHostError> {
        if let Some(request) = self.configuration_phase.blocked_request() {
            return Err(AudioProcessorHostError::ReprepareRequired(
                crate::NativeObservedRequest::RequestOnly(request),
            ));
        }
        native.access_shared_handler(|host| host.services.validate_processing_notifications())?;
        *self.fresh_activation_available = false;
        let frames = block.frames();
        let end_sample =
            block.execution_start_sample().checked_add(frames as i64).ok_or_else(|| {
                AudioProcessorHostError::Process("CLAP sample position overflowed".to_owned())
            })?;
        let channels = block.channel_layout().channel_count();
        let output_widths = || {
            self.has_main_output.then_some(channels).into_iter().chain(
                self.auxiliary_outputs
                    .buses
                    .iter()
                    .map(|bus| bus.channel_layout.channel_count()),
            )
        };
        let main_input_layout = self.main_audio_input.layout(block.channel_layout());
        let main_input_ports = usize::from(main_input_layout.is_some());
        let main_input_channels = main_input_layout.map_or(0, |layout| layout.channel_count());
        if *self.last_end != Some(block.execution_start_sample())
            || frames == 0
            || self.input.len() > MAX_INPUT_PORTS as usize
            || self.input.len() != main_input_ports + self.auxiliary_inputs.buses.len()
            || self.input.iter().enumerate().any(|(index, port)| {
                let width = if index < main_input_ports {
                    main_input_channels
                } else {
                    self.auxiliary_inputs.buses[index - main_input_ports]
                        .channel_layout
                        .channel_count()
                };
                port.len() != width || port.iter().any(|channel| frames > channel.len())
            })
            || self.output.len()
                != usize::from(self.has_main_output) + self.auxiliary_outputs.buses.len()
            || self.output.iter().zip(output_widths()).any(|(port, width)| {
                port.len() != width || port.iter().any(|channel| frames > channel.len())
            })
            || block.main_interleaved().len() != frames * channels
        {
            return Err(AudioProcessorHostError::Process(
                "CLAP block violates prepared continuity or extent".to_owned(),
            ));
        }
        let steady_sample = *self.steady_sample;
        let next_steady_sample = steady_sample
            .checked_add(frames as u64)
            .filter(|&sample| sample <= i64::MAX as u64)
            .ok_or_else(|| invalid("CLAP steady sample position overflowed"))?;
        // Lower the full transport window before DSP or a flush can consume it.
        let cycle = block
            .playback_cycle
            .map(|cycle| ClapPlaybackCycle::new(cycle, block.sample_rate()))
            .transpose()?;
        let mut transport = clap_transport(
            block.start_sample(),
            block.sample_rate(),
            block.musical_time_reference(),
            block.transport_activity(),
        )?;
        if let Some(cycle) = cycle {
            cycle.apply(&mut transport);
        }
        self.input_events.stage_parameters(self.parameter_lanes, &block)?;
        let note_contract = block.note_input_contract();
        let note_end_capacity = note_contract.limits.output_ends;
        for event in block.performance_events() {
            let accepted = match event {
                crate::AudioProcessorEvent::Note(note) => self.input_events.try_push_note(
                    note,
                    frames,
                    self.note_ports,
                    self.parameter_lanes,
                ),
                crate::AudioProcessorEvent::Channel(event) => {
                    self.input_events.try_push_channel(event, frames, self.note_ports)
                }
            };
            if !accepted {
                return Err(AudioProcessorHostError::Process(
                    "CLAP Note events violate prepared capacity or input contract".to_owned(),
                ));
            }
        }
        for change in block.tempo_changes() {
            let mut event = clap_transport(
                change.sample,
                block.sample_rate(),
                Some(change.reference),
                block.transport_activity(),
            )?;
            if let Some(cycle) = cycle {
                cycle.apply(&mut event);
            }
            event.header = EventHeader::new_core(
                block.tempo_change_offset(change.sample)?,
                EventFlags::empty(),
            );
            self.input_events.push_transport(event)?;
        }
        self.input_events.sort();
        for bus in &self.auxiliary_outputs.buses {
            if block
                .auxiliary_output(&bus.bus_key)
                .is_none_or(|output| output.len() != frames * bus.channel_layout.channel_count())
            {
                return Err(invalid(
                    "CLAP additional output extent differs from its prepared contract",
                ));
            }
        }
        // Borrow the validated host PCM in CLAP port order. Sleeping blocks
        // can establish silence here and leave the native planes untouched.
        let mut interleaved_inputs = [&[][..]; MAX_INPUT_PORTS as usize];
        let interleaved_inputs = &mut interleaved_inputs[..self.input.len()];
        let (main, auxiliary) = interleaved_inputs.split_at_mut(main_input_ports);
        if let [main] = main {
            *main = match self.main_input_conversion.as_deref_mut() {
                Some(conversion) => conversion.convert(frames, block.main)?,
                None => block.main,
            };
        }
        for (destination, bus) in auxiliary.iter_mut().zip(&self.auxiliary_inputs.buses) {
            let bus_channels = bus.channel_layout.channel_count();
            let samples = block.auxiliary_input(&bus.bus_key).ok_or_else(|| {
                AudioProcessorHostError::Process("CLAP auxiliary PCM is missing".to_owned())
            })?;
            if samples.len() != frames * bus_channels {
                return Err(AudioProcessorHostError::Process(
                    "CLAP auxiliary extent changed".to_owned(),
                ));
            }
            *destination = samples;
        }
        let transport_context = ClapTransportContext {
            activity: block.transport_activity(),
            music: block.musical_time_reference(),
            cycle: block.playback_cycle.map(|cycle| cycle.samples),
        };
        let input_events = self.input_events.as_input();
        // reset, stop_processing and idle flush can notify before this block.
        // Observe those changes even if this instance can skip today's DSP.
        let mut tail_changed = Self::observe_tail_change(self.shared, native, self.native_tail)?;
        if tail_changed {
            *self.activity = ClapProcessingActivity::Running;
        }
        if matches!(self.activity, ClapProcessingActivity::Sleeping(previous) if *previous == transport_context)
            && input_events.is_empty()
            && interleaved_inputs
                .iter()
                .all(|samples| samples.iter().all(|&sample| sample == 0.0))
            && !native.access_shared_handler(|host| {
                host.services.process_requested.load(Ordering::Acquire)
                    || host.services.flush_requested.load(Ordering::Acquire)
            })
        {
            native
                .access_shared_handler(|host| host.services.validate_processing_notifications())?;
            if self.has_main_output {
                block.main_interleaved().fill(0.0);
            }
            for bus in &self.auxiliary_outputs.buses {
                let output = block
                    .auxiliary_output(&bus.bus_key)
                    .ok_or_else(|| invalid("CLAP prepared output disappeared"))?;
                output.fill(0.0);
            }
            *self.last_end = Some(end_sample);
            *self.steady_sample = next_steady_sample;
            return Ok(());
        }
        for (index, (samples, port)) in
            interleaved_inputs.iter().zip(self.input.iter_mut()).enumerate()
        {
            let order = self.lane_orders.inputs[index].as_ref();
            for (frame, samples) in samples.chunks_exact(port.len()).enumerate() {
                for (channel, plane) in port.iter_mut().enumerate() {
                    plane[frame] = samples[order.map_or(channel, |map| map.canonical(channel))];
                }
            }
        }
        for port in self.output.iter_mut() {
            for channel in port {
                channel[..frames].fill(0.0);
            }
        }
        let mut expected_data = [core::ptr::null_mut(); MAX_OUTPUT_PORTS as usize];
        // Store only admitted planes. The full capacity is stack storage and
        // does not need initialization when fewer lanes are in use.
        let mut expected_channels =
            ArrayVec::<_, { MAX_SURROUND_CHANNELS * MAX_OUTPUT_PORTS as usize }>::new();
        for pcm in self.output.iter_mut().flatten() {
            expected_channels
                .try_push(pcm.as_mut_ptr())
                .map_err(|_| invalid("CLAP output exceeds the admitted plane bound"))?;
        }
        let frames_abi =
            u32::try_from(frames).map_err(|_| invalid("CLAP process extent exceeds u32"))?;
        let output_origin = ClapOutputOrigin::Process {
            start_sample: block.start_sample(),
            sample_rate: block.sample_rate(),
            frames: frames_abi,
        };
        let input_audio = self.input_ports.with_input_buffers(self.input.iter_mut().map(|port| {
            AudioPortBuffer {
                latency: 0,
                channels: AudioPortBufferType::f32_input_only(
                    port.iter_mut().map(|channel| InputChannel::variable(&mut channel[..frames])),
                ),
            }
        }));
        let input_audio = if self.has_main_output {
            input_audio
        } else {
            // Two empty port lists still represent a full scheduled block.
            InputAudioBuffers::empty_with_frames(frames_abi)
        };
        let mut output_audio =
            self.output_ports.with_output_buffers(self.output.iter_mut().map(|port| {
                AudioPortBuffer {
                    latency: 0,
                    channels: AudioPortBufferType::f32_output_only(
                        port.iter_mut().map(|channel| &mut channel[..frames]),
                    ),
                }
            }));
        for (index, port) in output_audio.as_raw_buffers().iter().enumerate() {
            expected_data[index] = port.data32;
        }
        let can_generate = block.generated_note_capacity() != 0;
        if can_generate != self.generated_note_outputs.is_some() {
            return Err(invalid(
                "CLAP Note output binding differs from the Process capacity",
            ));
        }
        let mut generated_refused = false;
        let (status, explicit_wake) = {
            let mut push_note = |event| block.try_push_generated_event(event);
            let _audio_role = self.shared.enter_audio_thread();
            let mut output = if note_end_capacity == 0 {
                self.output_events
                    .writer(output_origin)
                    .map_err(|_| AudioProcessorHostError::NativeParameterSourceUnavailable)?
            } else {
                self.output_events.writer_with_notes(
                    output_origin,
                    self.note_ports,
                    note_end_capacity,
                )?
            };
            if let Some(ports) = self.generated_note_outputs {
                output.route_generated_notes(ports, &mut push_note, &mut generated_refused);
            }
            // Claim before calling foreign code so requests made during Start,
            // Process or Stop remain pending for the next actual signal block.
            let process_claimed = native.access_shared_handler(|host| {
                host.services.process_requested.swap(false, Ordering::AcqRel)
            });
            let processor = match native.ensure_processing_started() {
                Ok(processor) => processor,
                Err(error) => {
                    if process_claimed {
                        native.access_shared_handler(|host| {
                            host.services.process_requested.store(true, Ordering::Release);
                        });
                    }
                    return Err(AudioProcessorHostError::Process(format!(
                        "CLAP start failed: {error}"
                    )));
                }
            };
            processor
                .access_shared_handler(|host| host.services.validate_processing_notifications())?;
            // Only this exclusive process/flush role may claim the request.
            // New requests during process remain set for a later actual service.
            let flush_claimed = processor.access_shared_handler(|host| {
                host.services.flush_requested.swap(false, Ordering::AcqRel)
            });
            // Once process sees this timestamp it cannot be reused on a retry.
            *self.steady_sample = next_steady_sample;
            let status = processor
                .process(
                    &input_audio,
                    &mut output_audio,
                    &input_events,
                    &mut output.as_output(),
                    Some(steady_sample),
                    Some(&transport),
                )
                .map_err(|error| {
                    if flush_claimed {
                        processor.access_shared_handler(|host| {
                            host.services.flush_requested.store(true, Ordering::Release);
                        });
                    }
                    if process_claimed {
                        processor.access_shared_handler(|host| {
                            host.services.process_requested.store(true, Ordering::Release);
                        });
                    }
                    AudioProcessorHostError::Process(format!("CLAP process failed: {error}"))
                })?;
            (status, process_claimed || flush_claimed)
        };
        native.access_shared_handler(|host| host.services.validate_processing_notifications())?;
        // A plugin may return metadata through these descriptors, but it cannot
        // replace the host-owned f32 storage. Never dereference a foreign replacement.
        let mut expected_channels = expected_channels.iter().copied();
        for (index, (port, width)) in
            output_audio.as_raw_buffers().iter().zip(output_widths()).enumerate()
        {
            if port.channel_count as usize != width
                || port.data32.is_null()
                || port.data32 != expected_data[index]
                || !port.data64.is_null()
            {
                return Err(invalid(
                    "CLAP changed a host-owned output buffer descriptor",
                ));
            }
            for (channel, expected) in expected_channels.by_ref().take(width).enumerate() {
                // SAFETY: data32 was compared to the original AudioPorts pointer
                // array, whose allocation and exclusive borrow remain live. This
                // reads a pointer value only; an unexpected PCM pointer is not dereferenced.
                if unsafe { port.data32.add(channel).read() } != expected {
                    return Err(invalid("CLAP changed a host-owned output channel pointer"));
                }
            }
        }
        // constant_mask is an optional hint. The official ABI requires every
        // constant sample to be filled; read all original samples at full precision.
        if self
            .output
            .iter()
            .flatten()
            .any(|channel| channel[..frames].iter().any(|sample| !sample.is_finite()))
        {
            return Err(AudioProcessorHostError::Process(
                "CLAP produced nonfinite PCM".to_owned(),
            ));
        }
        if generated_refused {
            return Err(AudioProcessorHostError::Process(
                "CLAP rejected a generated Note in the native operation".to_owned(),
            ));
        }
        if note_end_capacity != 0 {
            if self.output_events.note_failed() {
                return Err(AudioProcessorHostError::Process(
                    "CLAP rejected a NoteEnd callback in the native operation".to_owned(),
                ));
            }
            for &end in self.output_events.note_ends() {
                if !block.try_push_note_end(end) {
                    return Err(AudioProcessorHostError::Process(
                        "CLAP NoteEnd observations exceed admitted IPC storage".to_owned(),
                    ));
                }
            }
        }
        let changed_in_process = Self::observe_tail_change(self.shared, native, self.native_tail)?;
        tail_changed |= changed_in_process;
        // ContinueIfNotQuiet includes every native output, even an unrouted port.
        let mut next = ClapProcessingActivity::Running;
        let may_suspend = match status {
            _ if changed_in_process => false,
            ProcessStatus::Sleep => ports_are_silent(self.input, frames),
            ProcessStatus::ContinueIfNotQuiet => {
                ports_are_silent(self.output, frames) && ports_are_silent(self.input, frames)
            }
            ProcessStatus::Tail
                if !explicit_wake
                    && input_events.is_empty()
                    && ports_are_silent(self.input, frames) =>
            {
                let quiet_frames = match *self.activity {
                    ClapProcessingActivity::Tail { context, quiet_frames }
                        if context == transport_context =>
                    {
                        quiet_frames.saturating_add(frames)
                    }
                    ClapProcessingActivity::Tail { .. } | ClapProcessingActivity::Sleeping(_) => 0,
                    ClapProcessingActivity::Running => frames,
                };
                next = ClapProcessingActivity::Tail { context: transport_context, quiet_frames };
                self.tail_can_suspend(native, quiet_frames)
            }
            _ => false,
        };
        if may_suspend {
            {
                let _audio_role = self.shared.enter_audio_thread();
                native.ensure_processing_stopped();
            }
            next = ClapProcessingActivity::Sleeping(transport_context);
            // Stop can change the declaration too. Let the next window run
            // with the new tail before deciding to suspend again.
            if Self::observe_tail_change(self.shared, native, self.native_tail)? {
                tail_changed = true;
                next = ClapProcessingActivity::Running;
            }
        }
        native.access_shared_handler(|host| host.services.validate_processing_notifications())?;
        // Publish PCM after checking the notifications from native Process
        // and Stop callbacks against the active contract. A Note-only stage
        // leaves its host rack signal intact.
        if self.has_main_output {
            publish_output_planes(
                block.main_interleaved(),
                &self.output[0],
                self.lane_orders.outputs[0].as_ref(),
            );
        }
        for (index, bus) in self.auxiliary_outputs.buses.iter().enumerate() {
            let output = block
                .auxiliary_output(&bus.bus_key)
                .ok_or_else(|| invalid("CLAP prepared output disappeared"))?;
            let port = index + 1;
            publish_output_planes(
                output,
                &self.output[port],
                self.lane_orders.outputs[port].as_ref(),
            );
        }
        if tail_changed {
            block.report_tail(*self.native_tail);
        }
        *self.activity = next;
        *self.last_end = Some(end_sample);
        Ok(())
    }

    fn tail_can_suspend(
        &self,
        native: &mut PluginAudioProcessor<ClapHost>,
        quiet_frames: usize,
    ) -> bool {
        let frames = match *self.native_tail {
            AudioProcessorTail::None => 0,
            AudioProcessorTail::Finite(frames) if quiet_frames >= frames => frames,
            _ => return false,
        };
        let _audio_role = self.shared.enter_audio_thread();
        let handle = native.plugin_handle();
        // Keep processing when the current tail no longer agrees with the
        // last declared extent used by the host.
        handle.get_extension::<PluginTail>().is_some_and(|tail| {
            matches!(tail.get(&handle), TailLength::Finite(observed) if observed as usize == frames)
        })
    }

    fn observe_tail_change(
        shared: &ClapHostShared,
        native: &mut PluginAudioProcessor<ClapHost>,
        observed: &mut AudioProcessorTail,
    ) -> Result<bool, AudioProcessorHostError> {
        let notified = native.access_shared_handler(|host| {
            let changed = &host.services.tail_changed;
            changed.load(Ordering::Acquire) && changed.swap(false, Ordering::AcqRel)
        });
        if !notified {
            return Ok(false);
        }
        let _audio_role = shared.enter_audio_thread();
        let handle = native.plugin_handle();
        let extension = handle
            .get_extension::<PluginTail>()
            .ok_or_else(|| invalid("CLAP tail notification has no plugin tail extension"))?;
        let value = match extension.get(&handle) {
            TailLength::Finite(0) => AudioProcessorTail::None,
            TailLength::Finite(frames) => AudioProcessorTail::Finite(frames as usize),
            TailLength::Infinite => AudioProcessorTail::Infinite,
        };
        let changed = *observed != value;
        *observed = value;
        Ok(changed)
    }
}

fn publish_output_planes(output: &mut [f32], planes: &[Vec<f32>], order: Option<&LaneOrder>) {
    for (frame, samples) in output.chunks_exact_mut(planes.len()).enumerate() {
        for (channel, plane) in planes.iter().enumerate() {
            samples[order.map_or(channel, |map| map.canonical(channel))] = plane[frame];
        }
    }
}

fn ports_are_silent(ports: &[Vec<Vec<f32>>], frames: usize) -> bool {
    ports
        .iter()
        .flatten()
        .all(|channel| channel[..frames].iter().all(|&sample| sample == 0.0))
}
