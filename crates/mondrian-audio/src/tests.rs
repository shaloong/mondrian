use super::*;
use mondrian_core::{
    AssetId, AudioChannelLayout, AudioChannelMixEntry, AudioChannelMixMatrix, AudioChannelPosition,
    AudioComponentEditId, AudioSourceComponentId, AutomationSegmentInterpolation,
    ExactAutomationCurve, ExactAutomationKeyframe, ExactBezierHandle, ExecutionCancellationToken,
    ParameterId, TimeScale, TimelineTime, TimelineTimeRange,
};
use mondrian_timeline::audio::{
    AudioChannelStripOutputPort, AudioComponentChannelMapping, AudioFade, AudioFadeCurve,
    AudioMixBus, AudioProcessorInstance, AudioProcessorSidechainRoute, AudioRoute,
    AudioRouteDestination, AudioRouteSource, BUILTIN_GAIN_DEFINITION_ID,
    BUILTIN_SAMPLE_DELAY_DEFINITION_ID, CLIP_VOLUME_DB_PARAMETER_ID, FADER_DB_PARAMETER_ID,
    GAIN_DB_PARAMETER_ID, INPUT_GAIN_DB_PARAMETER_ID, ROUTE_GAIN_DB_PARAMETER_ID,
    SAMPLE_DELAY_FRAMES_PARAMETER_ID,
};
use mondrian_timeline::{Clip, Sequence};
use std::sync::{Arc, Mutex};

#[path = "tests/transport_activity.rs"]
mod transport_activity_tests;

#[path = "tests/continuity_evidence.rs"]
mod continuity_evidence_tests;

#[cfg(windows)]
#[path = "tests/native_reprepare_service.rs"]
mod native_reprepare_service;

#[path = "tests/published_clap_reprepare.rs"]
mod published_clap_reprepare;

#[path = "tests/steppe_reprepare.rs"]
pub(crate) mod steppe_reprepare;

#[path = "tests/lookahead_limiter.rs"]
mod lookahead_limiter_tests;

#[path = "tests/processor_inspection.rs"]
mod processor_inspection_tests;

#[path = "tests/note_model.rs"]
mod note_model_tests;

#[path = "tests/prepared_admission.rs"]
mod prepared_admission_tests;

#[path = "tests/processor_outputs.rs"]
pub(crate) mod processor_output_tests;

#[path = "tests/mixed_auxiliary_inputs.rs"]
mod mixed_auxiliary_inputs;

#[derive(Default)]
struct RampSource {
    block_reads: usize,
}

impl AudioPcmSource for RampSource {
    fn read_indexed_interleaved(
        &mut self,
        _edit: AudioComponentEditId,
        source_frames: &[i64],
        channel_layout: AudioChannelLayout,
        destination: &mut [f32],
    ) -> Result<(), AudioExecutionError> {
        let channels = channel_layout.channel_count();
        self.block_reads = self.block_reads.saturating_add(1);
        for (frame, source_frame) in source_frames.iter().copied().enumerate() {
            let value = if source_frame < 0 {
                0.0
            } else {
                source_frame as f32 + 1.0
            };
            destination[frame * channels..(frame + 1) * channels].fill(value);
        }
        Ok(())
    }
}

struct FailingSource;

impl AudioPcmSource for FailingSource {
    fn read_indexed_interleaved(
        &mut self,
        _edit: AudioComponentEditId,
        _source_frames: &[i64],
        _channel_layout: AudioChannelLayout,
        _destination: &mut [f32],
    ) -> Result<(), AudioExecutionError> {
        Err(AudioExecutionError::SourceUnavailable(
            "injected source failure".to_owned(),
        ))
    }
}

#[derive(Default)]
struct TestDelayProcessorResolver {
    latency_frames: usize,
    realtime_capable: bool,
    fail_first_state_entry: bool,
    panic_on_state_entry: bool,
    panic_on_process: bool,
}

impl AudioProcessorResolver for TestDelayProcessorResolver {
    fn prepare(
        &self,
        request: AudioProcessorPrepareRequest<'_>,
    ) -> Result<Arc<dyn AudioProcessorFactory>, AudioProcessorHostError> {
        if !matches!(
            request.definition(),
            mondrian_timeline::AudioProcessorDefinitionRef::Clap { plugin_id, .. }
                if plugin_id == "test.mondrian.delay"
        ) {
            return BuiltInAudioProcessorResolver.prepare(request);
        }
        if !matches!(
            request.occurrence(),
            AudioProcessorOccurrence {
                owner: AudioProcessorOccurrenceOwner::Bus(_),
                insertion: AudioProcessorInsertionPoint::PreFader,
                ..
            } | AudioProcessorOccurrence {
                owner: AudioProcessorOccurrenceOwner::Contribution { .. },
                insertion: AudioProcessorInsertionPoint::Scope,
                ..
            }
        ) {
            return Err(AudioProcessorHostError::InvalidContract(
                "test Delay must be realized on a Scope or Bus pre-fader rack".to_owned(),
            ));
        }
        if !request.parameters().is_empty() || request.opaque_state().is_some() {
            return Err(AudioProcessorHostError::InvalidContract(
                "test Delay requires no author parameters or state chunk".to_owned(),
            ));
        }
        let scratch_samples = self
            .latency_frames
            .checked_mul(request.render_contract().channel_count())
            .ok_or_else(|| {
                AudioProcessorHostError::InvalidContract(
                    "test Delay scratch capacity overflowed".to_owned(),
                )
            })?;
        let scratch_bytes =
            scratch_samples.checked_mul(std::mem::size_of::<f32>()).ok_or_else(|| {
                AudioProcessorHostError::InvalidContract(
                    "test Delay scratch bytes overflowed".to_owned(),
                )
            })?;
        let contract = AudioProcessorExecutionContract::new(
            self.latency_frames,
            AudioProcessorTail::None,
            self.latency_frames > 0,
            self.realtime_capable,
            true,
            scratch_bytes,
        )?;
        Ok(Arc::new(TestDelayProcessorFactory {
            contract,
            delay_samples: scratch_samples,
            fail_first_state_entry: self.fail_first_state_entry,
            panic_on_state_entry: self.panic_on_state_entry,
            panic_on_process: self.panic_on_process,
        }))
    }
}

struct TestDelayProcessorFactory {
    contract: AudioProcessorExecutionContract,
    delay_samples: usize,
    fail_first_state_entry: bool,
    panic_on_state_entry: bool,
    panic_on_process: bool,
}

impl AudioProcessorFactory for TestDelayProcessorFactory {
    fn execution_contract(&self) -> AudioProcessorExecutionContract {
        self.contract
    }

    fn create(
        &self,
        _native_child_settlement: Option<&mondrian_core::NativeChildSettlementRegistrar>,
    ) -> Result<Box<dyn AudioProcessor>, AudioProcessorHostError> {
        Ok(Box::new(TestDelayProcessor {
            samples: vec![0.0; self.delay_samples],
            cursor: 0,
            fail_first_state_entry: self.fail_first_state_entry,
            panic_on_state_entry: self.panic_on_state_entry,
            panic_on_process: self.panic_on_process,
        }))
    }
}

struct TestDelayProcessor {
    samples: Vec<f32>,
    cursor: usize,
    fail_first_state_entry: bool,
    panic_on_state_entry: bool,
    panic_on_process: bool,
}

struct TestSidechainResolver;

impl AudioProcessorResolver for TestSidechainResolver {
    fn prepare(
        &self,
        request: AudioProcessorPrepareRequest<'_>,
    ) -> Result<Arc<dyn AudioProcessorFactory>, AudioProcessorHostError> {
        if !matches!(
            request.definition(),
            mondrian_timeline::AudioProcessorDefinitionRef::Clap { plugin_id, .. }
                if plugin_id == "test.mondrian.sidechain_copy"
        ) {
            return BuiltInAudioProcessorResolver.prepare(request);
        }
        Ok(Arc::new(TestSidechainFactory {
            layout: request.render_contract().channel_layout,
        }))
    }
}

struct TestSidechainFactory {
    layout: AudioChannelLayout,
}

impl AudioProcessorFactory for TestSidechainFactory {
    fn execution_contract(&self) -> AudioProcessorExecutionContract {
        AudioProcessorExecutionContract::stateless()
    }

    fn auxiliary_input_contract(&self) -> AudioProcessorAuxiliaryInputContract {
        AudioProcessorAuxiliaryInputContract {
            buses: vec![AudioProcessorAuxiliaryInputBusContract {
                bus_key: "detector".to_owned(),
                channel_layout: self.layout,
            }],
        }
    }

    fn create(
        &self,
        _native_child_settlement: Option<&mondrian_core::NativeChildSettlementRegistrar>,
    ) -> Result<Box<dyn AudioProcessor>, AudioProcessorHostError> {
        Ok(Box::new(TestSidechainProcessor))
    }
}

struct TestSidechainProcessor;

impl AudioProcessor for TestSidechainProcessor {
    fn enter_state(&mut self, _start_sample: i64) -> Result<(), AudioProcessorHostError> {
        Ok(())
    }

    fn process(
        &mut self,
        _context: AudioProcessorProcessContext,
        audio: &mut dyn AudioProcessorAudioIo,
        _parameters: AudioParameterEventBatch<'_>,
    ) -> Result<(), AudioProcessorHostError> {
        let buses = audio.main_and_auxiliary_input("detector").ok_or_else(|| {
            AudioProcessorHostError::Process("detector bus was not supplied".to_owned())
        })?;
        buses.main_interleaved.copy_from_slice(buses.auxiliary.interleaved);
        Ok(())
    }
}

struct EditValueSource {
    values: std::collections::BTreeMap<AudioComponentEditId, f32>,
}

impl AudioPcmSource for EditValueSource {
    fn read_indexed_interleaved(
        &mut self,
        edit: AudioComponentEditId,
        source_frames: &[i64],
        channel_layout: AudioChannelLayout,
        destination: &mut [f32],
    ) -> Result<(), AudioExecutionError> {
        let value = self.values.get(&edit).copied().unwrap_or(0.0);
        let channels = channel_layout.channel_count();
        for (frame, source_frame) in source_frames.iter().enumerate() {
            destination[frame * channels..(frame + 1) * channels].fill(if *source_frame < 0 {
                0.0
            } else {
                value
            });
        }
        Ok(())
    }
}

impl AudioProcessor for TestDelayProcessor {
    fn enter_state(&mut self, _start_sample: i64) -> Result<(), AudioProcessorHostError> {
        assert!(
            !self.panic_on_state_entry,
            "injected processor state-entry panic"
        );
        if self.fail_first_state_entry {
            self.fail_first_state_entry = false;
            return Err(AudioProcessorHostError::StateEntry(
                "injected first-entry failure".to_owned(),
            ));
        }
        self.samples.fill(0.0);
        self.cursor = 0;
        Ok(())
    }

    fn process(
        &mut self,
        context: AudioProcessorProcessContext,
        audio: &mut dyn AudioProcessorAudioIo,
        _parameters: AudioParameterEventBatch<'_>,
    ) -> Result<(), AudioProcessorHostError> {
        assert!(!self.panic_on_process, "injected processor process panic");
        if let Some(range) = context.sample_loop() {
            let segment = range.segment_at(context.execution_start_sample());
            assert_eq!(context.request().start_sample, segment.project_start);
            assert!(context.request().frames as u64 <= segment.frames_until_wrap);
        }
        let expected = context
            .request()
            .frames
            .checked_mul(context.channel_layout().channel_count())
            .ok_or_else(|| {
                AudioProcessorHostError::Process("test Delay block overflowed".to_owned())
            })?;
        if audio.main_layout() != context.channel_layout()
            || audio.frames() != context.request().frames
            || audio.main_interleaved().len() != expected
        {
            return Err(AudioProcessorHostError::Process(
                "test Delay received a mismatched main bus".to_owned(),
            ));
        }
        if self.samples.is_empty() {
            return Ok(());
        }
        for sample in audio.main_interleaved() {
            std::mem::swap(sample, &mut self.samples[self.cursor]);
            self.cursor += 1;
            if self.cursor == self.samples.len() {
                self.cursor = 0;
            }
        }
        Ok(())
    }
}

struct RampDecodedSource;

impl AudioDecodedSource for RampDecodedSource {
    fn read_interleaved(
        &self,
        start_frame: i64,
        frames: usize,
        destination: &mut [f32],
        _cancellation: &ExecutionCancellationToken,
    ) -> Result<(), String> {
        let channels = 1;
        if destination.len() != frames {
            return Err("invalid destination extent".to_owned());
        }
        for frame in 0..frames {
            let value = start_frame.saturating_add(frame as i64).max(0) as f32 + 1.0;
            destination[frame * channels..(frame + 1) * channels].fill(value);
        }
        Ok(())
    }
}

pub(crate) struct RampResolver;

impl AudioMediaResolver for RampResolver {
    fn resolve(
        &self,
        _asset_id: AssetId,
        _component_id: AudioSourceComponentId,
        _sample_rate: u32,
    ) -> Result<ResolvedAudioSource, String> {
        Ok(ResolvedAudioSource::new(
            AudioChannelLayout::Mono,
            Arc::new(RampDecodedSource),
        ))
    }
}

#[derive(Default)]
struct RecordingResolver {
    resolved_assets: Mutex<Vec<AssetId>>,
}

impl AudioMediaResolver for RecordingResolver {
    fn resolve(
        &self,
        asset_id: AssetId,
        _component_id: AudioSourceComponentId,
        _sample_rate: u32,
    ) -> Result<ResolvedAudioSource, String> {
        self.resolved_assets
            .lock()
            .map_err(|_| "recording resolver lock poisoned".to_owned())?
            .push(asset_id);
        Ok(ResolvedAudioSource::new(
            AudioChannelLayout::Mono,
            Arc::new(RampDecodedSource),
        ))
    }
}

struct StereoRampDecodedSource;

impl AudioDecodedSource for StereoRampDecodedSource {
    fn read_interleaved(
        &self,
        start_frame: i64,
        frames: usize,
        destination: &mut [f32],
        _cancellation: &ExecutionCancellationToken,
    ) -> Result<(), String> {
        if destination.len() != frames.saturating_mul(2) {
            return Err("invalid stereo destination extent".to_owned());
        }
        for frame in 0..frames {
            let value = start_frame.saturating_add(frame as i64).max(0) as f32 + 1.0;
            destination[frame * 2] = value;
            destination[frame * 2 + 1] = -value;
        }
        Ok(())
    }
}

struct StereoRampResolver;

impl AudioMediaResolver for StereoRampResolver {
    fn resolve(
        &self,
        _asset_id: AssetId,
        _component_id: AudioSourceComponentId,
        _sample_rate: u32,
    ) -> Result<ResolvedAudioSource, String> {
        Ok(ResolvedAudioSource::new(
            AudioChannelLayout::Stereo,
            Arc::new(StereoRampDecodedSource),
        ))
    }
}

#[test]
#[ignore = "requires MONDRIAN_CLAP_TEST_HELPER and MONDRIAN_CLAP_TEST_PLUGIN"]
fn installed_clap_gain_matches_realtime_and_offline_signal_contracts() {
    struct ConstantStereoSource;

    impl AudioDecodedSource for ConstantStereoSource {
        fn read_interleaved(
            &self,
            _start_frame: i64,
            frames: usize,
            destination: &mut [f32],
            _cancellation: &ExecutionCancellationToken,
        ) -> Result<(), String> {
            if destination.len() != frames.saturating_mul(2) {
                return Err("invalid constant stereo extent".to_owned());
            }
            for pair in destination.chunks_exact_mut(2) {
                pair.copy_from_slice(&[0.25, -0.25]);
            }
            Ok(())
        }
    }

    struct ConstantStereoResolver;

    impl AudioMediaResolver for ConstantStereoResolver {
        fn resolve(
            &self,
            _asset_id: AssetId,
            _component_id: AudioSourceComponentId,
            sample_rate: u32,
        ) -> Result<ResolvedAudioSource, String> {
            if sample_rate != 48_000 {
                return Err("unexpected CLAP test rate".to_owned());
            }
            Ok(ResolvedAudioSource::new(
                AudioChannelLayout::Stereo,
                Arc::new(ConstantStereoSource),
            ))
        }
    }

    let helper = std::env::var_os("MONDRIAN_CLAP_TEST_HELPER")
        .map(std::path::PathBuf::from)
        .expect("built Mondrian executable");
    let library = std::env::var_os("MONDRIAN_CLAP_TEST_PLUGIN")
        .map(std::path::PathBuf::from)
        .expect("Clack reference gain plugin");
    let installed = DiscoveredClapAudioProcessorSpecResolver::discover(helper, [library])
        .expect("discover installed reference CLAP");
    let plugin_id = installed.descriptors()[0].plugin_id.clone();
    let render_contract = |processing_mode| AudioRenderContract {
        sample_rate: 48_000,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: 512,
        processing_mode,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let instance = installed
        .create_instance(
            &plugin_id,
            render_contract(AudioProcessingMode::Realtime),
            Some(0.5_f32.to_le_bytes().to_vec()),
        )
        .expect("capture pinned author instance");
    let resolver = IsolatedAudioProcessorResolver::new(Arc::new(installed));
    let mut sequence = Sequence::new("CLAP Preview and Export parity");
    sequence.settings.audio_channel_layout = AudioChannelLayout::Stereo;
    sequence.settings.audio_sample_rate = 48_000;
    let track_id = sequence.audio_tracks[0].id;
    sequence
        .add_media_audio_clip(
            track_id,
            Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).expect("audio clip"),
            AudioSourceComponentId::primary(),
        )
        .expect("route source into Program");
    sequence.audio_program.outputs[0].strip.pre_fader.processors.push(instance);

    let render = |mode, block_sizes: &[usize]| {
        let mut runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
            &sequence,
            &[],
            &ConstantStereoResolver,
            &resolver,
            render_contract(mode),
            None,
            AudioRuntimeResourceGrant::new(64, 512 * 1024 * 1024, 128 * 1024 * 1024),
        )
        .expect("prepare CLAP Program");
        if runtime.requires_state_entry() {
            runtime
                .enter_state(AudioStateEntry {
                    epoch: AudioContinuityEpoch::new(1),
                    start_sample: 0,
                })
                .expect("enter CLAP continuity");
        }
        let mut rendered = Vec::new();
        let mut start_sample = 0_i64;
        for &frames in block_sizes {
            let mut block = vec![0.0_f32; frames * 2];
            runtime
                .render_into(
                    AudioRenderRequest { transport_activity: None, start_sample, frames },
                    &mut block,
                )
                .expect("render CLAP block");
            rendered.extend(block);
            start_sample += frames as i64;
        }
        rendered
    };
    let preview = render(AudioProcessingMode::Realtime, &[16, 48]);
    let export = render(AudioProcessingMode::Offline, &[64]);
    assert_eq!(preview.len(), 128);
    assert_eq!(preview.len(), export.len());
    for (frame, (actual, offline)) in
        preview.chunks_exact(2).zip(export.chunks_exact(2)).enumerate()
    {
        for (channel, (&actual, &offline)) in actual.iter().zip(offline).enumerate() {
            let expected = if channel == 0 { 0.125 } else { -0.125 };
            assert!(
                (actual - expected).abs() <= 1e-6,
                "frame {frame} channel {channel}: {actual}"
            );
            assert!(
                (actual - offline).abs() <= 1e-6,
                "frame {frame} channel {channel}: Preview {actual}, Export {offline}"
            );
        }
    }
}

fn tt(numerator: i64, denominator: i64) -> TimelineTime {
    TimelineTime::new(numerator, denominator).expect("valid time")
}

fn gain_curve(start_db: f64, end_db: f64) -> ExactAutomationCurve {
    let parameter = ParameterId::new(GAIN_DB_PARAMETER_ID).expect("gain parameter");
    let mut curve = ExactAutomationCurve::new(parameter, start_db).expect("curve");
    curve
        .set_keyframe(ExactAutomationKeyframe::linear(
            TimelineTime::ZERO,
            start_db,
        ))
        .expect("first key");
    curve
        .set_keyframe(ExactAutomationKeyframe::linear(TimelineTime::ONE, end_db))
        .expect("second key");
    curve
}

fn route_gain_curve(start_db: f64, end_db: f64) -> ExactAutomationCurve {
    let parameter = ParameterId::new(ROUTE_GAIN_DB_PARAMETER_ID).expect("Route gain parameter");
    let mut curve = ExactAutomationCurve::new(parameter, start_db).expect("curve");
    curve
        .set_keyframe(ExactAutomationKeyframe::linear(
            TimelineTime::ZERO,
            start_db,
        ))
        .expect("first key");
    curve
        .set_keyframe(ExactAutomationKeyframe::linear(TimelineTime::ONE, end_db))
        .expect("second key");
    curve
}

fn db_curve(parameter_id: &'static str, start_db: f64, end_db: f64) -> ExactAutomationCurve {
    let parameter = ParameterId::new_static(parameter_id);
    let mut curve = ExactAutomationCurve::new(parameter, start_db).expect("curve");
    curve
        .set_keyframe(ExactAutomationKeyframe::linear(
            TimelineTime::ZERO,
            start_db,
        ))
        .expect("first key");
    curve
        .set_keyframe(ExactAutomationKeyframe::linear(TimelineTime::ONE, end_db))
        .expect("second key");
    curve
}

fn hold_then_bezier_gain_curve() -> ExactAutomationCurve {
    let parameter = ParameterId::new(GAIN_DB_PARAMETER_ID).expect("gain parameter");
    let mut curve = ExactAutomationCurve::new(parameter, 0.0).expect("curve");
    let mut first = ExactAutomationKeyframe::linear(TimelineTime::ZERO, 0.0);
    first.interpolation_to_next = AutomationSegmentInterpolation::Hold;
    let mut middle = ExactAutomationKeyframe::linear(TimelineTime::ONE, 6.0);
    middle.interpolation_to_next = AutomationSegmentInterpolation::Bezier;
    middle.out_handle = Some(ExactBezierHandle { time_offset: tt(1, 4), value_offset: -1.5 });
    let mut last = ExactAutomationKeyframe::linear(tt(2, 1), 0.0);
    last.in_handle = Some(ExactBezierHandle { time_offset: tt(-1, 4), value_offset: 1.5 });
    for keyframe in [first, middle, last] {
        curve.set_keyframe(keyframe).expect("valid prepared event key");
    }
    curve
}

pub(crate) fn sequence_with_audio_clip() -> Sequence {
    let mut sequence = Sequence::new("audio");
    sequence.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let track_id = sequence.audio_tracks[0].id;
    let clip =
        Clip::new(mondrian_core::AssetId::new(), TimelineTime::ZERO, tt(4, 1)).expect("clip");
    sequence
        .add_media_audio_clip(track_id, clip, AudioSourceComponentId::primary())
        .expect("authored audio Clip");
    sequence
}

fn sequence_with_parallel_hosted_delay() -> Sequence {
    sequence_with_parallel_processor(AudioProcessorInstance {
        id: mondrian_core::AudioProcessorInstanceId::new(),
        definition: mondrian_timeline::AudioProcessorDefinitionRef::Clap {
            plugin_id: "test.mondrian.delay".to_owned(),
            schema_version: 1,
            audio_port_config: None,
            binary_sha256: None,
        },
        bypassed: false,
        parameters: Default::default(),
        opaque_state: None,
    })
}

fn sequence_with_parallel_sample_delay(delay_frames: i64) -> Sequence {
    let mut processor = AudioProcessorInstance::built_in(BUILTIN_SAMPLE_DELAY_DEFINITION_ID, 1);
    processor
        .set_parameter_automation(
            ExactAutomationCurve::new(
                ParameterId::new_static(SAMPLE_DELAY_FRAMES_PARAMETER_ID),
                delay_frames as f64,
            )
            .expect("exact sample delay"),
        )
        .expect("valid sample delay");
    sequence_with_parallel_processor(processor)
}

fn sequence_with_scope_sample_delay(
    position: TimelineTime,
    duration: TimelineTime,
    delay_frames: i64,
) -> Sequence {
    let mut sequence = Sequence::new("scope delay");
    sequence.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let track_id = sequence.audio_tracks[0].id;
    let clip = Clip::new(AssetId::new(), position, duration).expect("Clip");
    sequence
        .add_media_audio_clip(track_id, clip, AudioSourceComponentId::primary())
        .expect("authored audio Clip");
    let scope_id = sequence.audio_tracks[0].clips[0].audio_components[0].processing.scope_id;
    let mut processor = AudioProcessorInstance::built_in(BUILTIN_SAMPLE_DELAY_DEFINITION_ID, 1);
    processor
        .set_parameter_automation(
            ExactAutomationCurve::new(
                ParameterId::new_static(SAMPLE_DELAY_FRAMES_PARAMETER_ID),
                delay_frames as f64,
            )
            .expect("exact sample delay"),
        )
        .expect("valid sample delay");
    sequence
        .audio_program
        .processing_scopes
        .iter_mut()
        .find(|scope| scope.id == scope_id)
        .expect("processing Scope")
        .processors
        .processors
        .push(processor);
    sequence
}

fn sequence_with_parallel_processor(processor: AudioProcessorInstance) -> Sequence {
    let mut sequence = sequence_with_audio_clip();
    let track_id = sequence.audio_tracks[0].id;
    let output_id = sequence.audio_program.outputs[0].id;
    let bus_id = mondrian_core::MixBusId::new();
    let mut strip = mondrian_timeline::AudioChannelStrip::default();
    strip.pre_fader.processors.push(processor);
    sequence.audio_program.buses.push(AudioMixBus {
        id: bus_id,
        name: "Delayed parallel".to_owned(),
        strip,
    });
    sequence.audio_program.routes.clear();
    sequence.audio_program.routes.extend([
        AudioRoute::new(
            AudioRouteSource::Track {
                track_id,
                port: AudioChannelStripOutputPort::PostMute,
            },
            AudioRouteDestination::Output(output_id),
        ),
        AudioRoute::new(
            AudioRouteSource::Track {
                track_id,
                port: AudioChannelStripOutputPort::PostMute,
            },
            AudioRouteDestination::Bus(bus_id),
        ),
        AudioRoute::new(
            AudioRouteSource::Bus {
                bus_id,
                port: AudioChannelStripOutputPort::PostMute,
            },
            AudioRouteDestination::Output(output_id),
        ),
    ]);
    sequence
}

fn prepared(sequence: &Sequence, max_frames: usize) -> Arc<PreparedAudioPlan> {
    prepared_with_backend(sequence, max_frames, AudioKernelBackend::RuntimeVectorized)
}

fn prepared_with_backend(
    sequence: &Sequence,
    max_frames: usize,
    backend: AudioKernelBackend,
) -> Arc<PreparedAudioPlan> {
    let output = sequence.audio_program.outputs[0].id;
    let compiled = compile_audio_program(sequence, AudioCompileRequest::program(output))
        .expect("compiled program");
    Arc::new(
        PreparedAudioPlan::prepare_with_backend(
            Arc::new(compiled),
            AudioRenderContract {
                sample_rate: 2,
                channel_layout: AudioChannelLayout::Mono,
                max_block_frames: max_frames,
                processing_mode: AudioProcessingMode::Offline,
                processor_session_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
                public_output_lookahead_budget_frames:
                    AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
                compensation_delay_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
            },
            backend,
        )
        .expect("prepared plan"),
    )
}

#[test]
fn compiler_derives_track_and_range_from_real_clip_placement() {
    let sequence = sequence_with_audio_clip();
    let clip = &sequence.audio_tracks[0].clips[0];
    let output = sequence.audio_program.outputs[0].id;
    let compiled =
        compile_audio_program(&sequence, AudioCompileRequest::program(output)).expect("compiled");
    assert_eq!(compiled.contributions().len(), 1);
    assert_eq!(compiled.contributions()[0].clip_id, clip.id);
    assert_eq!(
        compiled.contributions()[0].track_id,
        sequence.audio_tracks[0].id
    );
    assert_eq!(
        compiled.contributions()[0].sequence_range.start,
        clip.position
    );
    assert_eq!(
        compiled.contributions()[0].sequence_range.duration,
        clip.duration
    );
}

#[test]
fn prefader_sidechain_to_same_strip_postrack_publishes_current_block() {
    assert_stage_sidechain_pcm(StageSidechainScenario::SameStrip);
}

#[test]
fn reciprocal_prefader_sidechains_are_causal_and_partition_invariant() {
    assert_stage_sidechain_pcm(StageSidechainScenario::Reciprocal);
}

#[test]
fn prefader_main_send_can_return_from_bus_to_source_postrack() {
    assert_stage_sidechain_pcm(StageSidechainScenario::BusReturn);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StageSidechainScenario {
    SameStrip,
    Reciprocal,
    BusReturn,
}

fn assert_stage_sidechain_pcm(scenario: StageSidechainScenario) {
    let reciprocal = scenario == StageSidechainScenario::Reciprocal;
    struct VaryingSource(std::collections::BTreeMap<AudioComponentEditId, f32>);
    impl AudioPcmSource for VaryingSource {
        fn read_indexed_interleaved(
            &mut self,
            edit: AudioComponentEditId,
            frames: &[i64],
            layout: AudioChannelLayout,
            destination: &mut [f32],
        ) -> Result<(), AudioExecutionError> {
            for (frame, position) in frames.iter().copied().enumerate() {
                let value = if position < 0 {
                    0.0
                } else {
                    self.0[&edit] * (position as f32 + 1.0)
                };
                destination[frame * layout.channel_count()..(frame + 1) * layout.channel_count()]
                    .fill(value);
            }
            Ok(())
        }
    }
    let mut sequence = Sequence::new("causal stages");
    sequence.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let tracks = sequence
        .audio_tracks
        .iter()
        .take(if reciprocal { 2 } else { 1 })
        .map(|track| track.id)
        .collect::<Vec<_>>();
    let mut values = std::collections::BTreeMap::new();
    let mut processors = Vec::new();
    for (index, track) in tracks.iter().copied().enumerate() {
        sequence
            .add_media_audio_clip(
                track,
                Clip::new(AssetId::new(), TimelineTime::ZERO, tt(4, 1)).expect("clip"),
                AudioSourceComponentId::primary(),
            )
            .expect("audio source");
        let edit = sequence
            .audio_tracks
            .iter()
            .find(|candidate| candidate.id == track)
            .expect("track")
            .clips[0]
            .audio_components[0]
            .id;
        values.insert(edit, if index == 0 { 0.25 } else { 0.75 });
        let processor = AudioProcessorInstance {
            id: mondrian_core::AudioProcessorInstanceId::new(),
            definition: mondrian_timeline::AudioProcessorDefinitionRef::Clap {
                plugin_id: "test.mondrian.sidechain_copy".to_owned(),
                schema_version: 1,
                audio_port_config: None,
                binary_sha256: None,
            },
            bypassed: false,
            parameters: Default::default(),
            opaque_state: None,
        };
        processors.push(processor.id);
        let strip =
            &mut sequence.audio_program.track_channels.get_mut(&track).expect("strip").strip;
        strip.fader_db = -6.020_599_913_279_624;
        strip.post_fader.processors.push(processor);
    }
    for (index, processor_id) in processors.iter().copied().enumerate() {
        let source_track = tracks[if reciprocal { 1 - index } else { index }];
        sequence.audio_program.sidechain_routes.push(AudioProcessorSidechainRoute::new(
            AudioRouteSource::Track {
                track_id: source_track,
                port: AudioChannelStripOutputPort::PreFader,
            },
            processor_id,
            "detector",
        ));
    }
    if scenario == StageSidechainScenario::BusReturn {
        let bus_id = mondrian_core::MixBusId::new();
        sequence.audio_program.buses.push(AudioMixBus {
            id: bus_id,
            name: "pre-fader send return".to_owned(),
            strip: Default::default(),
        });
        sequence.audio_program.routes.clear();
        sequence.audio_program.routes.push(AudioRoute::new(
            AudioRouteSource::Track {
                track_id: tracks[0],
                port: AudioChannelStripOutputPort::PreFader,
            },
            AudioRouteDestination::Bus(bus_id),
        ));
        sequence.audio_program.routes.push(AudioRoute::new(
            AudioRouteSource::Track {
                track_id: tracks[0],
                port: AudioChannelStripOutputPort::PostMute,
            },
            AudioRouteDestination::Output(sequence.audio_program.outputs[0].id),
        ));
        sequence.audio_program.sidechain_routes[0].source = AudioRouteSource::Bus {
            bus_id,
            port: AudioChannelStripOutputPort::PostMute,
        };
    }
    let expected = (1..=8)
        .map(|position| position as f32 * if reciprocal { 1.0 } else { 0.25 })
        .collect::<Vec<_>>();
    for mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        for backend in [
            AudioKernelBackend::ScalarReference,
            AudioKernelBackend::RuntimeVectorized,
        ] {
            let compiled = compile_audio_program(
                &sequence,
                AudioCompileRequest::program(sequence.audio_program.outputs[0].id),
            )
            .expect("causal closure");
            let plan = Arc::new(
                PreparedAudioPlan::prepare_with_processor_resolver(
                    Arc::new(compiled),
                    AudioRenderContract {
                        sample_rate: 2,
                        channel_layout: AudioChannelLayout::Mono,
                        max_block_frames: 8,
                        processing_mode: mode,
                        processor_session_scratch_budget_bytes:
                            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
                        public_output_lookahead_budget_frames:
                            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
                        compensation_delay_scratch_budget_bytes:
                            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
                    },
                    backend,
                    &TestSidechainResolver,
                )
                .expect("stage preparation"),
            );
            let mut session = AudioRenderSession::new(plan).expect("session");
            for (epoch, partitions) in [(1, vec![8]), (2, vec![1, 2, 5]), (3, vec![3, 1, 4])] {
                session
                    .enter_state(AudioStateEntry {
                        epoch: AudioContinuityEpoch::new(epoch),
                        start_sample: 0,
                    })
                    .expect("fresh continuity");
                let mut source = VaryingSource(values.clone());
                let mut actual = Vec::new();
                let mut start_sample = 0;
                for frames in partitions {
                    let mut block = vec![0.0; frames];
                    session
                        .render_into(
                            &mut source,
                            AudioRenderRequest { transport_activity: None, start_sample, frames },
                            &mut block,
                        )
                        .expect("current-block sidechain");
                    actual.extend(block);
                    start_sample += frames as i64;
                }
                assert_eq!(actual, expected, "{mode:?} {backend:?} epoch {epoch}");
            }
        }
    }
    // Both final taps are after the target post rack: these really feed back.
    for port in [
        AudioChannelStripOutputPort::PostFaderPreMute,
        AudioChannelStripOutputPort::PostMute,
    ] {
        let mut invalid = sequence.clone();
        invalid.audio_program.sidechain_routes[0].source =
            AudioRouteSource::Track { track_id: tracks[0], port };
        assert!(compile_audio_program(
            &invalid,
            AudioCompileRequest::program(invalid.audio_program.outputs[0].id)
        )
        .is_err());
    }
}

#[test]
fn typed_sidechain_retains_detector_only_track_and_supplies_auxiliary_pcm() {
    let mut sequence = Sequence::new("sidechain");
    sequence.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let main_track = sequence.audio_tracks[0].id;
    let detector_track = sequence.add_audio_track();
    for (track_id, asset_id) in [
        (main_track, AssetId::new()),
        (detector_track, AssetId::new()),
    ] {
        let clip = Clip::new(asset_id, TimelineTime::ZERO, tt(4, 1)).expect("Clip");
        sequence
            .add_media_audio_clip(track_id, clip, AudioSourceComponentId::primary())
            .expect("authored audio Clip");
    }
    let main_edit = sequence
        .audio_tracks
        .iter()
        .find(|track| track.id == main_track)
        .and_then(|track| track.clips.first())
        .and_then(|clip| clip.audio_components.first())
        .map(|edit| edit.id)
        .expect("main edit");
    let detector_edit = sequence
        .audio_tracks
        .iter()
        .find(|track| track.id == detector_track)
        .and_then(|track| track.clips.first())
        .and_then(|clip| clip.audio_components.first())
        .map(|edit| edit.id)
        .expect("detector edit");
    let processor = AudioProcessorInstance {
        id: mondrian_core::AudioProcessorInstanceId::new(),
        definition: mondrian_timeline::AudioProcessorDefinitionRef::Clap {
            plugin_id: "test.mondrian.sidechain_copy".to_owned(),
            schema_version: 1,
            audio_port_config: None,
            binary_sha256: None,
        },
        bypassed: false,
        parameters: Default::default(),
        opaque_state: None,
    };
    let processor_id = processor.id;
    sequence.audio_program.outputs[0].strip.pre_fader.processors.push(processor);
    sequence
        .audio_program
        .routes
        .retain(|route| {
            !matches!(route.source, AudioRouteSource::Track { track_id, .. } if track_id == detector_track)
        });
    sequence.audio_program.sidechain_routes.push(AudioProcessorSidechainRoute::new(
        AudioRouteSource::Track {
            track_id: detector_track,
            port: AudioChannelStripOutputPort::PostMute,
        },
        processor_id,
        "detector",
    ));

    let output = sequence.audio_program.outputs[0].id;
    let compiled = compile_audio_program(&sequence, AudioCompileRequest::program(output))
        .expect("sidechain Signal Closure");
    assert_eq!(compiled.contributions().len(), 2);
    let plan = Arc::new(
        PreparedAudioPlan::prepare_with_processor_resolver(
            Arc::new(compiled),
            AudioRenderContract {
                sample_rate: 2,
                channel_layout: AudioChannelLayout::Mono,
                max_block_frames: 4,
                processing_mode: AudioProcessingMode::Offline,
                processor_session_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
                public_output_lookahead_budget_frames:
                    AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
                compensation_delay_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
            },
            AudioKernelBackend::ScalarReference,
            &TestSidechainResolver,
        )
        .expect("prepared typed sidechain"),
    );
    assert_eq!(plan.schedule_summary().sidechain_binding_count, 1);
    assert_eq!(plan.schedule_summary().sidechain_source_count, 1);
    let mut source = EditValueSource {
        values: [(main_edit, 0.25), (detector_edit, 0.75)].into_iter().collect(),
    };
    let output = render_audio(
        plan,
        &mut source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 4,
        },
    )
    .expect("sidechain render");
    assert_eq!(output, vec![0.75; 4]);

    let mut invalid = sequence.clone();
    invalid.audio_program.sidechain_routes[0].bus_key = "missing".to_owned();
    let compiled = compile_audio_program(
        &invalid,
        AudioCompileRequest::program(invalid.audio_program.outputs[0].id),
    )
    .expect("semantic sidechain remains definition-independent");
    let error = PreparedAudioPlan::prepare_with_processor_resolver(
        Arc::new(compiled),
        AudioRenderContract {
            sample_rate: 2,
            channel_layout: AudioChannelLayout::Mono,
            max_block_frames: 4,
            processing_mode: AudioProcessingMode::Offline,
            processor_session_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
            public_output_lookahead_budget_frames:
                AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
            compensation_delay_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
        },
        AudioKernelBackend::ScalarReference,
        &TestSidechainResolver,
    )
    .expect_err("undeclared auxiliary bus must fail preparation");
    assert!(error.to_string().contains("absent from the realized processor contract"));
}

#[test]
fn clip_static_gain_and_edge_fades_execute_identically_on_scalar_and_runtime_backends() {
    let mut sequence = sequence_with_audio_clip();
    let edit = &mut sequence.audio_tracks[0].clips[0].audio_components[0];
    edit.volume_db = -6.020_599_913_279_624;
    edit.fades.fade_in = Some(AudioFade {
        duration: TimelineTime::ONE,
        curve: AudioFadeCurve::ConstantGain,
    });
    edit.fades.fade_out = Some(AudioFade {
        duration: TimelineTime::ONE,
        curve: AudioFadeCurve::ConstantGain,
    });

    let scalar = prepared_with_backend(&sequence, 8, AudioKernelBackend::ScalarReference);
    let runtime = prepared_with_backend(&sequence, 8, AudioKernelBackend::RuntimeVectorized);
    let mut scalar_source = RampSource::default();
    let scalar_pcm = render_audio(
        scalar,
        &mut scalar_source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 8,
        },
    )
    .expect("scalar Clip edit");
    let mut runtime_source = RampSource::default();
    let runtime_pcm = render_audio(
        runtime,
        &mut runtime_source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 8,
        },
    )
    .expect("runtime Clip edit");

    assert_eq!(scalar_pcm, runtime_pcm);
    let expected = [0.0_f32, 0.5, 1.5, 2.0, 2.5, 3.0, 3.5, 2.0];
    for (sample, expected) in scalar_pcm.iter().zip(expected) {
        assert!((sample - expected).abs() <= 1.0e-6);
    }
}

#[test]
fn source_adapter_is_crossed_once_per_contribution_block() {
    let sequence = sequence_with_audio_clip();
    let mut source = RampSource::default();
    let pcm = render_audio(
        prepared(&sequence, 4),
        &mut source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 4,
        },
    )
    .expect("block render");

    assert_eq!(source.block_reads, 1);
    assert_eq!(pcm, vec![1.0, 2.0, 3.0, 4.0]);
}

#[test]
fn session_executes_preallocated_contribution_and_route_compensation_block_invariant() {
    fn plan_with_compensation(sequence: &Sequence) -> Arc<PreparedAudioPlan> {
        let mut plan = prepared(sequence, 12);
        let prepared = Arc::make_mut(&mut plan);
        let contribution_track_slot = prepared.schedule.contributions[0].track_slot;
        let contribution_route = prepared
            .schedule
            .routes
            .iter()
            .position(|route| route.source_slot == contribution_track_slot)
            .expect("Contribution Track route");
        prepared.schedule.contributions[0].compensation_delay_frames = 2;
        prepared.schedule.routes[contribution_route].compensation_delay_frames = 2;
        prepared.schedule.summary.maximum_compensation_frames = 2;
        prepared.schedule.summary.compensation_delay_samples = 4;
        prepared.schedule.summary.public_output_lookahead_frames = 4;
        prepared.schedule.summary.requires_state_entry = true;
        plan
    }

    let sequence = sequence_with_audio_clip();
    let whole_plan = plan_with_compensation(&sequence);
    let mut whole_session = AudioRenderSession::new(whole_plan).expect("whole Session");
    assert!(whole_session.requires_state_entry());
    assert_eq!(whole_session.capacity().compensation_delay_line_count, 2);
    assert_eq!(whole_session.capacity().compensation_delay_samples, 4);
    let mut whole_source = RampSource::default();
    let mut whole = vec![0.0; 12];
    let unentered = whole_session
        .render_into(
            &mut whole_source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 12,
            },
            &mut whole,
        )
        .expect_err("stateful Session must reject unentered execution");
    assert_eq!(unentered, AudioExecutionError::StateEntryRequired);
    let whole_epoch = AudioContinuityEpoch::new(7);
    whole_session
        .enter_state(AudioStateEntry { epoch: whole_epoch, start_sample: 0 })
        .expect("whole state entry");
    assert!(matches!(
        whole_session.enter_state(AudioStateEntry { epoch: whole_epoch, start_sample: 0 }),
        Err(AudioExecutionError::ReusedContinuityEpoch(epoch)) if epoch == whole_epoch
    ));
    whole_session
        .render_into(
            &mut whole_source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 12,
            },
            &mut whole,
        )
        .expect("whole render");

    let split_plan = plan_with_compensation(&sequence);
    let mut split_session = AudioRenderSession::new(split_plan).expect("split Session");
    let split_epoch = AudioContinuityEpoch::new(8);
    split_session
        .enter_state(AudioStateEntry { epoch: split_epoch, start_sample: 0 })
        .expect("split state entry");
    let mut split_source = RampSource::default();
    let mut split = Vec::new();
    for start_sample in [0, 2, 4, 6, 8, 10] {
        let mut block = vec![0.0; 2];
        split_session
            .render_into(
                &mut split_source,
                AudioRenderRequest { transport_activity: None, start_sample, frames: 2 },
                &mut block,
            )
            .expect("split render");
        split.extend(block);
    }

    assert_eq!(
        whole,
        [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 0.0, 0.0, 0.0, 0.0]
    );
    assert_eq!(split, whole);

    assert!(matches!(
        split_session.render_into(
            &mut split_source,
            AudioRenderRequest { transport_activity: None, start_sample: 14, frames: 2 },
            &mut [0.0; 2],
        ),
        Err(AudioExecutionError::NonContiguousBlock {
            epoch,
            expected_start_sample: 12,
            actual_start_sample: 14,
        }) if epoch == split_epoch
    ));
    split_session
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(9),
            start_sample: 4,
        })
        .expect("fresh discontinuity entry");
    let mut reset_output = [1.0; 2];
    split_session
        .render_into(
            &mut split_source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 4,
                frames: 2,
            },
            &mut reset_output,
        )
        .expect("reset render");
    assert_eq!(reset_output, [5.0, 6.0]);

    let poisoned_epoch = AudioContinuityEpoch::new(10);
    split_session
        .enter_state(AudioStateEntry { epoch: poisoned_epoch, start_sample: 6 })
        .expect("failure entry");
    assert!(matches!(
        split_session.render_into(
            &mut FailingSource,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 6,
                frames: 2
            },
            &mut [0.0; 2],
        ),
        Err(AudioExecutionError::SourceUnavailable(_))
    ));
    assert_eq!(
        split_session
            .render_into(
                &mut split_source,
                AudioRenderRequest {
                    transport_activity: None,
                    start_sample: 6,
                    frames: 2
                },
                &mut [0.0; 2],
            )
            .expect_err("partially advanced epoch must stay poisoned"),
        AudioExecutionError::ContinuityPoisoned(poisoned_epoch)
    );
}

#[test]
fn prepared_source_schedule_preserves_unit_rate_boundary_across_block_partitions() {
    for (origin, scale, expected) in [
        (tt(-1, 4), TimeScale::ONE, [0.0, 1.0, 2.0, 3.0, 4.0]),
        (tt(2, 1), TimeScale::NEGATIVE_ONE, [4.0, 3.0, 2.0, 1.0, 0.0]),
        (tt(9, 4), TimeScale::NEGATIVE_ONE, [5.0, 4.0, 3.0, 2.0, 1.0]),
    ] {
        let mut sequence = sequence_with_audio_clip();
        sequence.audio_tracks[0].clips[0]
            .set_constant_source_time_map(origin, scale)
            .unwrap();
        let plan = prepared(&sequence, expected.len());
        for partitions in [&[5][..], &[2, 3][..]] {
            let mut session = AudioRenderSession::new(Arc::clone(&plan)).unwrap();
            let mut source = RampSource::default();
            let mut actual = [f32::NAN; 5];
            let mut start = 0;
            for &frames in partitions {
                session
                    .render_into(
                        &mut source,
                        AudioRenderRequest {
                            transport_activity: None,
                            start_sample: start as i64,
                            frames,
                        },
                        &mut actual[start..start + frames],
                    )
                    .unwrap();
                start += frames;
            }
            assert_eq!(
                actual, expected,
                "source origin {origin:?}, scale {scale:?}"
            );
        }
    }
}

#[test]
fn prepared_source_schedule_preserves_fractional_forward_retime() {
    let mut sequence = sequence_with_audio_clip();
    let clip = &mut sequence.audio_tracks[0].clips[0];
    clip.set_constant_source_time_map(tt(1, 4), TimeScale::new(3, 2).expect("exact forward scale"))
        .expect("set source map");

    let mut source = RampSource::default();
    let pcm = render_audio(
        prepared(&sequence, 4),
        &mut source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 4,
        },
    )
    .expect("fractional forward render");

    assert_eq!(source.block_reads, 1);
    assert_eq!(pcm, vec![1.0, 3.0, 4.0, 6.0]);
}

#[test]
fn prepared_source_schedule_preserves_fractional_reverse_retime() {
    let mut sequence = sequence_with_audio_clip();
    let clip = &mut sequence.audio_tracks[0].clips[0];
    let clip_id = clip.id;
    clip.set_constant_source_time_map(
        tt(3, 1),
        TimeScale::new(-1, 2).expect("exact reverse scale"),
    )
    .expect("set source map");

    let mut source = RampSource::default();
    let pcm = render_audio(
        prepared(&sequence, 4),
        &mut source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 4,
        },
    )
    .expect("fractional reverse render");

    assert_eq!(source.block_reads, 1);
    assert_eq!(pcm, vec![6.0, 6.0, 5.0, 5.0]);
    let output_id = sequence.audio_program.outputs[0].id;
    let compiled = compile_audio_program(&sequence, AudioCompileRequest::program(output_id))
        .expect("compile reverse Program");
    let contribution = compiled
        .contributions()
        .iter()
        .find(|contribution| contribution.clip_id == clip_id)
        .expect("reverse contribution");
    let target = contribution
        .source_time_map
        .sample(TimelineTime::ZERO)
        .expect("complete reverse target");
    assert_eq!(
        target,
        mondrian_core::SourceSampleTarget::strict_predecessor(tt(3, 1))
    );
    assert_eq!(
        target
            .to_frame_position(mondrian_core::Rational::new(2, 1))
            .expect("lower reverse target")
            .frame,
        5
    );
}

#[test]
fn clip_track_bus_output_math_is_unclipped_and_block_invariant() {
    let mut sequence = sequence_with_audio_clip();
    let track_id = sequence.audio_tracks[0].id;
    let output_id = sequence.audio_program.outputs[0].id;
    let scope_id = sequence.audio_tracks[0].clips[0].audio_components[0].processing.scope_id;
    let mut processor = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
    let curve = gain_curve(0.0, 6.0);
    processor.set_parameter_automation(curve).expect("valid gain automation");
    sequence
        .audio_program
        .processing_scopes
        .iter_mut()
        .find(|scope| scope.id == scope_id)
        .expect("scope")
        .processors
        .processors
        .push(processor);

    sequence.audio_program.routes.clear();
    let bus_id = mondrian_core::MixBusId::new();
    sequence.audio_program.buses.push(AudioMixBus {
        id: bus_id,
        name: "Bus".to_owned(),
        strip: mondrian_timeline::AudioChannelStrip::default(),
    });
    sequence.audio_program.routes.extend([
        AudioRoute::new(
            AudioRouteSource::Track {
                track_id,
                port: AudioChannelStripOutputPort::PostMute,
            },
            AudioRouteDestination::Bus(bus_id),
        ),
        AudioRoute::new(
            AudioRouteSource::Bus {
                bus_id,
                port: AudioChannelStripOutputPort::PostMute,
            },
            AudioRouteDestination::Output(output_id),
        ),
    ]);

    let plan = prepared(&sequence, 8);
    assert_eq!(
        plan.schedule_summary(),
        PreparedAudioScheduleSummary {
            node_count: 3,
            track_count: 1,
            bus_count: 1,
            contribution_count: 1,
            maximum_source_channels: 1,
            channel_mix_coefficient_count: 1,
            route_count: 2,
            processor_auxiliary_bus_count: 0,
            processor_output_buffer_count: 0,
            processor_output_channels: 0,
            maximum_processor_auxiliary_buses: 0,
            maximum_processor_auxiliary_channels: 0,
            maximum_sidechain_mix_channels: 0,
            maximum_sidechain_channels: 0,
            sidechain_binding_count: 0,
            sidechain_source_count: 0,
            sidechain_source_channels: 0,
            transition_binding_count: 0,
            automation_curve_count: 1,
            automation_event_span_count: 2,
            processor_occurrence_count: 1,
            processor_parameter_lane_count: 1,
            maximum_parameter_events_per_block: 8,
            processor_session_scratch_bytes: 96,
            scratch_slot_count: 2,
            compensation_delay_samples: 0,
            public_output_lookahead_frames: 0,
            maximum_compensation_frames: 0,
            requires_state_entry: false,
        }
    );
    let mut source = RampSource::default();
    let mut meter_session = AudioRenderSession::new(Arc::clone(&plan)).expect("meter Session");
    let mut meter_pcm = vec![0.0; 4];
    meter_session
        .render_into(
            &mut source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4,
            },
            &mut meter_pcm,
        )
        .expect("metered graph");
    let meter = meter_session.latest_meter_frame();
    let track_peak = meter.target(AudioMeterTarget::Track(track_id)).expect("Track meter").channels
        [0]
    .sample_peak_linear;
    let bus_peak = meter.target(AudioMeterTarget::Bus(bus_id)).expect("Bus meter").channels[0]
        .sample_peak_linear;
    let output_peak = meter
        .target(AudioMeterTarget::ProgramOutput(output_id))
        .expect("Program Output meter")
        .channels[0]
        .sample_peak_linear;
    assert!(track_peak > 1.0);
    assert_eq!(bus_peak, track_peak);
    assert_eq!(output_peak, track_peak);

    let whole = render_audio(
        Arc::clone(&plan),
        &mut source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 4,
        },
    )
    .expect("whole");
    let first = render_audio(
        Arc::clone(&plan),
        &mut source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 2,
        },
    )
    .expect("first");
    let second = render_audio(
        plan,
        &mut source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 2,
            frames: 2,
        },
    )
    .expect("second");
    assert_eq!(whole, [first, second].concat());
    assert!(
        whole[2] > 3.0,
        "internal float PCM must not be clipped or tanh-shaped"
    );
}

#[test]
fn parallel_route_is_a_sample_accurate_block_invariant_send() {
    let mut sequence = sequence_with_audio_clip();
    let track_id = sequence.audio_tracks[0].id;
    let output_id = sequence.audio_program.outputs[0].id;
    let bus_id = mondrian_core::MixBusId::new();
    sequence.audio_program.buses.push(AudioMixBus {
        id: bus_id,
        name: "Parallel".to_owned(),
        strip: mondrian_timeline::AudioChannelStrip::default(),
    });
    sequence.audio_program.routes.clear();
    let direct = AudioRoute::new(
        AudioRouteSource::Track {
            track_id,
            port: AudioChannelStripOutputPort::PostMute,
        },
        AudioRouteDestination::Output(output_id),
    );
    let curve = route_gain_curve(0.0, -6.020_599_913_279_624);
    let mut send = AudioRoute::new(
        AudioRouteSource::Track {
            track_id,
            port: AudioChannelStripOutputPort::PostMute,
        },
        AudioRouteDestination::Bus(bus_id),
    );
    send.gain_automation = Some(curve.clone());
    let return_route = AudioRoute::new(
        AudioRouteSource::Bus {
            bus_id,
            port: AudioChannelStripOutputPort::PostMute,
        },
        AudioRouteDestination::Output(output_id),
    );
    sequence.audio_program.routes.extend([direct, send, return_route]);

    let runtime_plan = prepared_with_backend(&sequence, 4, AudioKernelBackend::RuntimeVectorized);
    assert_eq!(runtime_plan.schedule_summary().route_count, 3);
    assert_eq!(runtime_plan.schedule_summary().automation_curve_count, 1);
    assert_eq!(
        runtime_plan.schedule_summary().automation_event_span_count,
        2
    );
    let scalar_plan = prepared_with_backend(&sequence, 4, AudioKernelBackend::ScalarReference);

    let mut runtime_source = RampSource::default();
    let runtime = render_audio(
        runtime_plan,
        &mut runtime_source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 4,
        },
    )
    .expect("runtime send");
    let mut scalar_source = RampSource::default();
    let scalar = render_audio(
        scalar_plan,
        &mut scalar_source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 4,
        },
    )
    .expect("scalar send");

    for (sample, (runtime, scalar)) in runtime.iter().zip(&scalar).enumerate() {
        let time = tt(i64::try_from(sample).expect("sample index"), 2);
        let send_gain = dsp::db_to_linear(curve.evaluate(time).expect("Route automation"));
        let source = sample as f32 + 1.0;
        let expected = source * (1.0 + send_gain);
        assert!((runtime - expected).abs() <= 1.0e-6);
        assert!((scalar - expected).abs() <= 1.0e-6);
    }

    let split_plan = prepared(&sequence, 2);
    let mut split_source = RampSource::default();
    let first = render_audio(
        Arc::clone(&split_plan),
        &mut split_source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 2,
        },
    )
    .expect("first partition");
    let second = render_audio(
        split_plan,
        &mut split_source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 2,
            frames: 2,
        },
    )
    .expect("second partition");
    assert_eq!([first, second].concat(), runtime);
}

#[test]
fn disabled_route_is_absent_from_the_compiled_signal_closure() {
    let mut sequence = sequence_with_audio_clip();
    for route in &mut sequence.audio_program.routes {
        route.enabled = false;
    }
    let plan = prepared(&sequence, 4);

    assert_eq!(plan.schedule_summary().track_count, 0);
    assert_eq!(plan.schedule_summary().contribution_count, 0);
    assert_eq!(plan.schedule_summary().route_count, 0);
    let mut source = RampSource::default();
    let rendered = render_audio(
        plan,
        &mut source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 4,
        },
    )
    .expect("disabled Route");
    assert_eq!(rendered, vec![0.0; 4]);
    assert_eq!(source.block_reads, 0);
}

#[test]
fn prepared_automation_event_spans_preserve_hold_bezier_and_block_partitioning() {
    let mut sequence = sequence_with_audio_clip();
    let scope_id = sequence.audio_tracks[0].clips[0].audio_components[0].processing.scope_id;
    let curve = hold_then_bezier_gain_curve();
    let mut processor = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
    processor
        .set_parameter_automation(curve.clone())
        .expect("valid gain automation");
    sequence
        .audio_program
        .processing_scopes
        .iter_mut()
        .find(|scope| scope.id == scope_id)
        .expect("scope")
        .processors
        .processors
        .push(processor);

    let plan = prepared(&sequence, 6);
    let summary = plan.schedule_summary();
    assert_eq!(summary.automation_curve_count, 1);
    assert_eq!(summary.automation_event_span_count, 3);

    let mut source = RampSource::default();
    let whole = render_audio(
        Arc::clone(&plan),
        &mut source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 6,
        },
    )
    .expect("whole prepared automation render");
    let mut partitioned = Vec::new();
    for start_sample in [0, 2, 4] {
        partitioned.extend(
            render_audio(
                Arc::clone(&plan),
                &mut source,
                AudioRenderRequest { transport_activity: None, start_sample, frames: 2 },
            )
            .expect("partitioned prepared automation render"),
        );
    }
    assert_eq!(whole, partitioned);

    let expected = (0..6)
        .map(|sample| {
            let gain_db = curve.evaluate(tt(sample, 2)).expect("reference curve");
            (sample as f32 + 1.0) * (10.0_f64.powf(gain_db / 20.0) as f32)
        })
        .collect::<Vec<_>>();
    assert_eq!(whole, expected);

    let mut session = AudioRenderSession::new(plan).expect("preallocated realtime Session");
    let capacity = session.capacity();
    let mut destination = vec![0.0; capacity.max_block_frames * capacity.channels];
    session
        .render_into(
            &mut source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: capacity.max_block_frames,
            },
            &mut destination,
        )
        .expect("render within fixed allocation envelope");
    assert_eq!(session.capacity(), capacity);
}

#[test]
fn processor_parameter_batches_are_sample_accurate_and_preallocated() {
    let mut sequence = sequence_with_audio_clip();
    let scope = sequence.audio_program.processing_scopes.first_mut().expect("scope");
    let mut processor = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
    processor
        .set_parameter_automation(gain_curve(0.0, 6.0))
        .expect("gain automation");
    scope.processors.processors.push(processor);

    let plan = prepared(&sequence, 8);
    assert_eq!(plan.schedule_summary().processor_occurrence_count, 1);
    assert_eq!(plan.schedule_summary().processor_parameter_lane_count, 1);
    assert_eq!(
        plan.schedule_summary().maximum_parameter_events_per_block,
        8
    );
    let mut session = AudioRenderSession::new(plan).expect("Session");
    assert_eq!(session.capacity().processor_occurrences, 1);
    assert_eq!(session.capacity().maximum_processor_parameter_lanes, 1);
    assert_eq!(session.capacity().parameter_event_capacity, 8);
    assert_eq!(session.capacity().processor_session_scratch_bytes, 96);
    assert_eq!(session.capacity().meter_target_count, 4);
    assert_eq!(session.capacity().meter_channel_state_count, 4);

    let lanes = session
        .processor_parameter_events_for_test(
            0,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4,
            },
        )
        .expect("parameter batch");
    assert_eq!(lanes.len(), 1);
    assert_eq!(lanes[0].0.as_str(), GAIN_DB_PARAMETER_ID);
    assert_eq!(
        lanes[0].1.iter().map(|event| event.sample_offset).collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    assert_eq!(
        lanes[0].1.iter().map(|event| event.value).collect::<Vec<_>>(),
        vec![0.0, 3.0, 6.0, 6.0]
    );
}

#[test]
fn shared_scope_definition_materializes_independent_processor_occurrences() {
    let mut sequence = sequence_with_audio_clip();
    let track_id = sequence.audio_tracks[0].id;
    let shared_scope_id = sequence.audio_program.processing_scopes[0].id;
    let processor = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
    let processor_id = processor.id;
    sequence.audio_program.processing_scopes[0]
        .processors
        .processors
        .push(processor);

    let second_clip = Clip::new(AssetId::new(), TimelineTime::ZERO, tt(4, 1)).expect("second Clip");
    let second_clip_id = sequence
        .add_media_audio_clip(track_id, second_clip, AudioSourceComponentId::primary())
        .expect("second audio Clip");
    let second_edit_id = {
        let clip = sequence.audio_tracks[0]
            .clips
            .iter_mut()
            .find(|clip| clip.id == second_clip_id)
            .expect("second Clip");
        clip.audio_components[0].processing.scope_id = shared_scope_id;
        clip.audio_components[0].id
    };
    let first_edit_id = sequence.audio_tracks[0].clips[0].audio_components[0].id;
    sequence.audio_program.compact_for_tracks(&sequence.audio_tracks);

    let plan = prepared(&sequence, 8);
    assert_eq!(plan.schedule_summary().processor_occurrence_count, 2);
    assert_eq!(plan.schedule_summary().processor_parameter_lane_count, 2);
    assert_eq!(
        plan.schedule_summary().maximum_parameter_events_per_block,
        1
    );
    let occurrences = plan
        .schedule
        .processors
        .iter()
        .map(|processor| processor.occurrence)
        .collect::<Vec<_>>();
    assert!(occurrences.iter().all(|occurrence| occurrence.instance_id == processor_id));
    assert!(occurrences.iter().any(|occurrence| matches!(
        occurrence.owner,
        crate::AudioProcessorOccurrenceOwner::Contribution { edit_id, scope_id }
            if edit_id == first_edit_id && scope_id == shared_scope_id
    )));
    assert!(occurrences.iter().any(|occurrence| matches!(
        occurrence.owner,
        crate::AudioProcessorOccurrenceOwner::Contribution { edit_id, scope_id }
            if edit_id == second_edit_id && scope_id == shared_scope_id
    )));

    let session = AudioRenderSession::new(plan).expect("Session");
    assert_eq!(session.capacity().processor_occurrences, 2);
}

#[test]
fn scalar_reference_and_runtime_vectorized_schedule_are_pcm_equivalent() {
    let mut sequence = sequence_with_audio_clip();
    while sequence.audio_tracks.len() < 8 {
        sequence.add_audio_track();
    }
    let additional_tracks =
        sequence.audio_tracks[1..8].iter().map(|track| track.id).collect::<Vec<_>>();
    for track_id in additional_tracks {
        let clip = Clip::new(AssetId::new(), TimelineTime::ZERO, tt(4, 1)).expect("clip");
        sequence
            .add_media_audio_clip(track_id, clip, AudioSourceComponentId::primary())
            .expect("authored audio Clip");
    }
    let scalar = prepared_with_backend(&sequence, 257, AudioKernelBackend::ScalarReference);
    let vectorized = prepared_with_backend(&sequence, 257, AudioKernelBackend::RuntimeVectorized);
    assert_eq!(scalar.schedule_summary(), vectorized.schedule_summary());
    assert_eq!(scalar.schedule_summary().track_count, 8);
    assert_eq!(scalar.schedule_summary().contribution_count, 8);
    assert_eq!(scalar.schedule_summary().route_count, 8);

    let mut scalar_source = RampSource::default();
    let mut vectorized_source = RampSource::default();
    let scalar_pcm = render_audio(
        scalar,
        &mut scalar_source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 257,
        },
    )
    .expect("scalar render");
    let vectorized_pcm = render_audio(
        vectorized,
        &mut vectorized_source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 257,
        },
    )
    .expect("vectorized render");
    assert_eq!(scalar_pcm, vectorized_pcm);
    assert_eq!(scalar_source.block_reads, 8);
    assert_eq!(vectorized_source.block_reads, 8);
}

#[test]
fn track_mute_closes_post_mute_path_before_dependency_binding() {
    let mut sequence = sequence_with_audio_clip();
    sequence.audio_tracks[0].is_muted = true;
    let output = sequence.audio_program.outputs[0].id;
    let compiled =
        compile_audio_program(&sequence, AudioCompileRequest::program(output)).expect("compiled");
    assert_eq!(
        compiled.execution_demand(),
        AudioProgramExecutionDemand::ProvenSilent
    );
    assert!(compiled.contributions().is_empty());

    let mut source = RampSource::default();
    let pcm = render_audio(
        prepared(&sequence, 4),
        &mut source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 4,
        },
    )
    .expect("muted render");
    assert_eq!(pcm, vec![0.0; 4]);
    assert_eq!(source.block_reads, 0);
}

#[test]
fn audio_track_visibility_does_not_gate_the_program_signal() {
    let mut sequence = sequence_with_audio_clip();
    sequence.audio_tracks[0].is_visible = false;
    let output = sequence.audio_program.outputs[0].id;
    let compiled =
        compile_audio_program(&sequence, AudioCompileRequest::program(output)).expect("compiled");
    assert_eq!(
        compiled.execution_demand(),
        AudioProgramExecutionDemand::RequiresExecution
    );
    assert_eq!(compiled.contributions().len(), 1);

    let mut source = RampSource::default();
    let pcm = render_audio(
        prepared(&sequence, 4),
        &mut source,
        AudioRenderRequest {
            transport_activity: None,
            start_sample: 0,
            frames: 4,
        },
    )
    .expect("visibility-independent render");
    assert_eq!(pcm, vec![1.0, 2.0, 3.0, 4.0]);
    assert_eq!(source.block_reads, 1);
}

#[test]
fn muted_track_pre_mute_sends_retain_the_source_execution_branch() {
    for port in [
        AudioChannelStripOutputPort::PreFader,
        AudioChannelStripOutputPort::PostFaderPreMute,
    ] {
        let mut sequence = sequence_with_audio_clip();
        sequence.audio_tracks[0].is_muted = true;
        let track_id = sequence.audio_tracks[0].id;
        sequence.audio_program.routes[0].source = AudioRouteSource::Track { track_id, port };
        let output = sequence.audio_program.outputs[0].id;
        let compiled = compile_audio_program(&sequence, AudioCompileRequest::program(output))
            .expect("compiled pre-mute send");
        assert_eq!(
            compiled.execution_demand(),
            AudioProgramExecutionDemand::RequiresExecution
        );
        assert_eq!(compiled.contributions().len(), 1);

        let mut source = RampSource::default();
        let pcm = render_audio(
            prepared(&sequence, 4),
            &mut source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4,
            },
        )
        .expect("pre-mute send render");
        assert_eq!(pcm, vec![1.0, 2.0, 3.0, 4.0]);
        assert_eq!(source.block_reads, 1);
    }
}

#[test]
fn selected_bus_processor_prevents_unprepared_silence_substitution() {
    let mut sequence = Sequence::new("generator-capable Bus");
    sequence.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let output_id = sequence.audio_program.outputs[0].id;
    let bus_id = mondrian_core::MixBusId::new();
    let mut strip = mondrian_timeline::AudioChannelStrip::default();
    strip.pre_fader.processors.push(AudioProcessorInstance {
        id: mondrian_core::AudioProcessorInstanceId::new(),
        definition: mondrian_timeline::AudioProcessorDefinitionRef::Clap {
            plugin_id: "test.mondrian.generator-capable".to_owned(),
            schema_version: 1,
            audio_port_config: None,
            binary_sha256: None,
        },
        bypassed: false,
        parameters: Default::default(),
        opaque_state: None,
    });
    sequence.audio_program.buses.push(AudioMixBus {
        id: bus_id,
        name: "Generator-capable Bus".to_owned(),
        strip,
    });
    sequence.audio_program.routes.push(AudioRoute::new(
        AudioRouteSource::Bus {
            bus_id,
            port: AudioChannelStripOutputPort::PreFader,
        },
        AudioRouteDestination::Output(output_id),
    ));

    let compiled = compile_audio_program(&sequence, AudioCompileRequest::program(output_id))
        .expect("compiled selected Bus");
    assert!(compiled.contributions().is_empty());
    assert_eq!(
        compiled.execution_demand(),
        AudioProgramExecutionDemand::RequiresExecution
    );
}

#[test]
fn pre_fader_tap_does_not_retain_an_unreachable_post_fader_processor() {
    let mut sequence = Sequence::new("pre-fader-only Bus");
    sequence.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let output_id = sequence.audio_program.outputs[0].id;
    let bus_id = mondrian_core::MixBusId::new();
    let mut strip = mondrian_timeline::AudioChannelStrip::default();
    strip.post_fader.processors.push(AudioProcessorInstance {
        id: mondrian_core::AudioProcessorInstanceId::new(),
        definition: mondrian_timeline::AudioProcessorDefinitionRef::Clap {
            plugin_id: "test.mondrian.unreachable-generator".to_owned(),
            schema_version: 1,
            audio_port_config: None,
            binary_sha256: None,
        },
        bypassed: false,
        parameters: Default::default(),
        opaque_state: None,
    });
    sequence.audio_program.buses.push(AudioMixBus {
        id: bus_id,
        name: "Pre-fader-only Bus".to_owned(),
        strip,
    });
    sequence.audio_program.routes.push(AudioRoute::new(
        AudioRouteSource::Bus {
            bus_id,
            port: AudioChannelStripOutputPort::PreFader,
        },
        AudioRouteDestination::Output(output_id),
    ));

    let compiled = compile_audio_program(&sequence, AudioCompileRequest::program(output_id))
        .expect("compiled pre-fader-only Bus");
    assert_eq!(
        compiled.execution_demand(),
        AudioProgramExecutionDemand::ProvenSilent
    );
}

#[test]
fn unresolved_plugin_survives_semantic_ir_and_fails_at_preparation() {
    let mut sequence = sequence_with_audio_clip();
    let track_id = sequence.audio_tracks[0].id;
    let mut authored_processor = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
    authored_processor.definition = mondrian_timeline::AudioProcessorDefinitionRef::Clap {
        plugin_id: "com.example.effect".to_owned(),
        schema_version: 1,
        audio_port_config: None,
        binary_sha256: None,
    };
    authored_processor.opaque_state = Some(vec![1, 2, 3].into());
    sequence
        .audio_program
        .track_channels
        .get_mut(&track_id)
        .expect("track channel")
        .strip
        .pre_fader
        .processors
        .push(authored_processor);
    let output = sequence.audio_program.outputs[0].id;
    let compiled = compile_audio_program(&sequence, AudioCompileRequest::program(output))
        .expect("semantic compilation preserves unresolved plugin intent");
    let authored_processor = &mut sequence
        .audio_program
        .track_channels
        .get_mut(&track_id)
        .expect("author Track channel")
        .strip
        .pre_fader
        .processors[0];
    authored_processor.opaque_state.as_mut().expect("author opaque state").push(4);
    authored_processor
        .parameters
        .get_mut(&ParameterId::new_static(GAIN_DB_PARAMETER_ID))
        .expect("author gain parameter")
        .automation
        .as_mut()
        .expect("bound host curve")
        .default_value = 6.0;
    let processor = &compiled
        .track_channels
        .get(&track_id)
        .expect("compiled Track channel")
        .strip
        .pre_fader
        .processors[0];
    assert!(matches!(
        processor.definition,
        mondrian_timeline::AudioProcessorDefinitionRef::Clap { ref plugin_id, .. }
            if plugin_id == "com.example.effect"
    ));
    assert_eq!(
        processor.opaque_state.as_deref(),
        Some([1, 2, 3].as_slice())
    );
    assert_eq!(
        processor.parameters[&ParameterId::new_static(GAIN_DB_PARAMETER_ID)]
            .automation
            .as_ref()
            .expect("bound host curve")
            .default_value,
        0.0
    );

    let error = PreparedAudioPlan::prepare(
        Arc::new(compiled),
        AudioRenderContract {
            sample_rate: 48_000,
            channel_layout: AudioChannelLayout::Mono,
            max_block_frames: 256,
            processing_mode: AudioProcessingMode::Realtime,
            processor_session_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
            public_output_lookahead_budget_frames:
                AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
            compensation_delay_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
        },
    )
    .expect_err("default resolver must fail closed");
    assert!(matches!(
        error,
        AudioCompileError::ProcessorPreparation(AudioProcessorHostError::Unavailable(_))
    ));
}

#[test]
fn built_in_sample_delay_preserves_audible_delay_state_and_partitioned_pcm() {
    let sequence = sequence_with_parallel_sample_delay(2);
    let output = sequence.audio_program.outputs[0].id;
    let compiled = Arc::new(
        compile_audio_program(&sequence, AudioCompileRequest::program(output))
            .expect("semantic program"),
    );
    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 5,
        processing_mode: AudioProcessingMode::Realtime,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let plan = Arc::new(
        PreparedAudioPlan::prepare_with_backend(
            compiled,
            contract,
            AudioKernelBackend::RuntimeVectorized,
        )
        .expect("sample-delay plan"),
    );
    assert_eq!(plan.public_output_lookahead_frames(), 0);
    assert!(plan.requires_state_entry());
    assert_eq!(plan.schedule_summary().processor_occurrence_count, 1);
    assert_eq!(plan.schedule_summary().maximum_compensation_frames, 0);
    assert_eq!(plan.schedule_summary().processor_session_scratch_bytes, 8);

    let mut whole = AudioRenderSession::new(Arc::clone(&plan)).expect("whole Session");
    assert_eq!(whole.capacity().processor_session_scratch_bytes, 8);
    assert_eq!(whole.capacity().public_output_lookahead_frames, 0);
    assert_eq!(whole.capacity().meter_target_count, 3);
    assert_eq!(whole.capacity().meter_channel_state_count, 3);
    whole
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(1),
            start_sample: 0,
        })
        .expect("state entry");
    let mut source = RampSource::default();
    let mut whole_pcm = vec![0.0; 5];
    whole
        .render_into(
            &mut source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 5,
            },
            &mut whole_pcm,
        )
        .expect("whole hosted block");
    assert_eq!(whole_pcm, vec![1.0, 2.0, 4.0, 6.0, 8.0]);
    let meter = whole.latest_meter_frame();
    assert_eq!(meter.block_serial, 1);
    assert_eq!(meter.start_sample, 0);
    let output_meter = meter
        .target(AudioMeterTarget::ProgramOutput(output))
        .expect("Program Output meter");
    assert_eq!(output_meter.channels[0].sample_peak_linear, 8.0);
    assert_eq!(output_meter.channels[0].clipped_sample_count, 4);

    let mut split = AudioRenderSession::new(plan).expect("split Session");
    split
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(2),
            start_sample: 0,
        })
        .expect("split state entry");
    let mut split_source = RampSource::default();
    let mut first = vec![0.0; 2];
    let mut second = vec![0.0; 3];
    split
        .render_into(
            &mut split_source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 2,
            },
            &mut first,
        )
        .expect("first partition");
    split
        .render_into(
            &mut split_source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 2,
                frames: 3,
            },
            &mut second,
        )
        .expect("second partition");
    assert_eq!([first, second].concat(), whole_pcm);
    assert_eq!(split.latest_meter_frame().block_serial, 2);

    split
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(3),
            start_sample: 0,
        })
        .expect("fresh seek entry");
    let mut after_seek = vec![0.0; 2];
    split
        .render_into(
            &mut split_source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 2,
            },
            &mut after_seek,
        )
        .expect("render after seek");
    assert_eq!(after_seek, vec![1.0, 2.0]);
}

#[test]
fn contribution_processor_activates_lazily_and_flushes_its_declared_tail() {
    let sequence = sequence_with_scope_sample_delay(tt(2, 1), tt(1, 1), 2);
    let plan = prepared(&sequence, 4);
    let contribution = &plan.schedule.contributions[0];
    assert_eq!(contribution.sequence_start_sample, 4);
    assert_eq!(contribution.sequence_end_sample, 6);
    assert_eq!(
        contribution.execution_end(contribution.scope_rack.tail),
        Some(Some(8))
    );
    assert_eq!(contribution.scope_rack.algorithmic_latency_frames, 0);
    assert_eq!(contribution.scope_rack.tail, AudioProcessorTail::Finite(2));

    let mut session = AudioRenderSession::new(Arc::clone(&plan)).expect("Session");
    session
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(40),
            start_sample: 0,
        })
        .expect("root entry");
    let mut source = RampSource::default();
    for start_sample in [0, 2] {
        let mut silence = [1.0; 2];
        session
            .render_into(
                &mut source,
                AudioRenderRequest { transport_activity: None, start_sample, frames: 2 },
                &mut silence,
            )
            .expect("pre-Contribution block");
        assert_eq!(silence, [0.0, 0.0]);
    }
    assert_eq!(source.block_reads, 0);

    let mut active_and_tail = [0.0; 4];
    session
        .render_into(
            &mut source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 4,
                frames: 4,
            },
            &mut active_and_tail,
        )
        .expect("active interval and declared tail");
    assert_eq!(active_and_tail, [0.0, 0.0, 1.0, 2.0]);
    assert_eq!(source.block_reads, 1);

    session
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(41),
            start_sample: 5,
        })
        .expect("seek into Contribution");
    let mut seek_output = [0.0; 3];
    session
        .render_into(
            &mut source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 5,
                frames: 3,
            },
            &mut seek_output,
        )
        .expect("cold Contribution-local entry");
    assert_eq!(seek_output, [0.0, 0.0, 2.0]);

    let immediate = sequence_with_scope_sample_delay(TimelineTime::ZERO, tt(1, 1), 2);
    let immediate_plan = prepared(&immediate, 4);
    let mut whole = AudioRenderSession::new(Arc::clone(&immediate_plan)).expect("whole Session");
    whole
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(42),
            start_sample: 0,
        })
        .expect("whole entry");
    let mut whole_source = RampSource::default();
    let mut whole_pcm = [0.0; 4];
    whole
        .render_into(
            &mut whole_source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4,
            },
            &mut whole_pcm,
        )
        .expect("whole interval");

    let mut split = AudioRenderSession::new(immediate_plan).expect("split Session");
    split
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(43),
            start_sample: 0,
        })
        .expect("split entry");
    let mut split_source = RampSource::default();
    let mut split_pcm = Vec::new();
    for start_sample in 0..4 {
        let mut sample = [0.0; 1];
        split
            .render_into(
                &mut split_source,
                AudioRenderRequest { transport_activity: None, start_sample, frames: 1 },
                &mut sample,
            )
            .expect("single-frame partition");
        split_pcm.push(sample[0]);
    }
    assert_eq!(whole_pcm, [0.0, 0.0, 1.0, 2.0]);
    assert_eq!(split_pcm, whole_pcm);
}

#[test]
fn looped_clip_preserves_the_pcm_that_reports_a_shorter_tail() {
    struct TailReporter(AudioProcessorExecutionContract);

    impl AudioProcessorResolver for TailReporter {
        fn prepare(
            &self,
            _request: AudioProcessorPrepareRequest<'_>,
        ) -> Result<Arc<dyn AudioProcessorFactory>, AudioProcessorHostError> {
            Ok(Arc::new(Self(self.0)))
        }
    }

    impl AudioProcessorFactory for TailReporter {
        fn execution_contract(&self) -> AudioProcessorExecutionContract {
            self.0
        }

        fn create(
            &self,
            _registrar: Option<&mondrian_core::NativeChildSettlementRegistrar>,
        ) -> Result<Box<dyn AudioProcessor>, AudioProcessorHostError> {
            Ok(Box::new(Self(self.0)))
        }
    }

    impl AudioProcessor for TailReporter {
        fn enter_state(&mut self, _start_sample: i64) -> Result<(), AudioProcessorHostError> {
            Ok(())
        }

        fn process(
            &mut self,
            context: AudioProcessorProcessContext,
            audio: &mut dyn AudioProcessorAudioIo,
            _parameters: AudioParameterEventBatch<'_>,
        ) -> Result<(), AudioProcessorHostError> {
            if context.request().start_sample == 4 {
                assert_eq!(audio.main_interleaved(), [0.0, 0.0]);
                audio.main_interleaved().fill(0.25);
                audio.report_tail(AudioProcessorTail::None);
            } else {
                audio.main_interleaved().fill(0.0);
            }
            Ok(())
        }
    }

    let mut sequence = sequence_with_scope_sample_delay(tt(1, 1), tt(1, 1), 0);
    sequence.audio_program.processing_scopes[0].processors.processors[0] = AudioProcessorInstance {
        id: mondrian_core::AudioProcessorInstanceId::new(),
        definition: mondrian_timeline::AudioProcessorDefinitionRef::Clap {
            plugin_id: "test.mondrian.tail_reporter".into(),
            schema_version: 1,
            audio_port_config: None,
            binary_sha256: None,
        },
        bypassed: false,
        parameters: Default::default(),
        opaque_state: None,
    };
    let program = compile_audio_program(
        &sequence,
        AudioCompileRequest::program(sequence.audio_program.outputs[0].id),
    )
    .unwrap();
    let rate = mondrian_core::AudioSampleRate::new(2).unwrap();
    // Only the program after the Clip loops. The first accepted tail block
    // returns PCM and reports that future blocks have no tail.
    let loop_range = mondrian_core::AudioSampleLoop::from_timeline(
        TimelineTimeRange::new(tt(2, 1), tt(4, 1)).unwrap(),
        rate,
    )
    .unwrap();
    let resolver = TailReporter(
        AudioProcessorExecutionContract::new(0, AudioProcessorTail::Finite(4), true, true, true, 0)
            .unwrap(),
    );
    let plan = PreparedAudioPlan::prepare_with_processor_resolver(
        Arc::new(program),
        AudioRenderContract {
            sample_rate: rate.hz(),
            channel_layout: AudioChannelLayout::Mono,
            max_block_frames: 2,
            processing_mode: AudioProcessingMode::Offline,
            processor_session_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
            public_output_lookahead_budget_frames:
                AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
            compensation_delay_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
        },
        AudioKernelBackend::ScalarReference,
        &resolver,
    )
    .unwrap();
    let mut session = AudioRenderSession::new(Arc::new(plan)).unwrap();
    session
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(1),
            start_sample: 0,
        })
        .unwrap();
    let mut source = RampSource::default();
    for (start, expected) in [(0, 0.0), (2, 0.0), (4, 0.25), (6, 0.0), (8, 0.0)] {
        let mut output = [0.0; 2];
        session
            .render_into_admitted(
                &mut source,
                AudioRenderRequest {
                    transport_activity: None,
                    start_sample: start,
                    frames: output.len(),
                },
                &mut output,
                None,
                Some(loop_range),
            )
            .unwrap();
        assert_eq!(output, [expected; 2], "block starting at sample {start}");
    }
    assert_eq!(source.block_reads, 1);
}

#[test]
fn hosted_algorithmic_latency_drives_pdc_and_partitioned_pcm() {
    let sequence = sequence_with_parallel_hosted_delay();
    let output = sequence.audio_program.outputs[0].id;
    let compiled = Arc::new(
        compile_audio_program(&sequence, AudioCompileRequest::program(output))
            .expect("semantic program"),
    );
    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 5,
        processing_mode: AudioProcessingMode::Realtime,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let resolver = TestDelayProcessorResolver {
        latency_frames: 2,
        realtime_capable: true,
        fail_first_state_entry: false,
        ..Default::default()
    };
    let plan = Arc::new(
        PreparedAudioPlan::prepare_with_processor_resolver(
            compiled,
            contract,
            AudioKernelBackend::RuntimeVectorized,
            &resolver,
        )
        .expect("hosted latency plan"),
    );
    assert_eq!(plan.public_output_lookahead_frames(), 2);
    assert_eq!(plan.schedule_summary().maximum_compensation_frames, 2);
    assert!(plan.requires_state_entry());

    let mut whole = AudioRenderSession::new(Arc::clone(&plan)).expect("whole Session");
    assert_eq!(whole.capacity().public_output_lookahead_frames, 2);
    whole
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(20),
            start_sample: 0,
        })
        .expect("whole entry");
    let mut source = RampSource::default();
    let mut whole_pcm = vec![0.0; 5];
    whole
        .render_into(
            &mut source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 5,
            },
            &mut whole_pcm,
        )
        .expect("whole block");
    assert_eq!(whole_pcm, vec![2.0, 4.0, 6.0, 8.0, 10.0]);

    let mut split = AudioRenderSession::new(plan).expect("split Session");
    split
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(21),
            start_sample: 0,
        })
        .expect("split entry");
    let mut split_source = RampSource::default();
    let mut first = vec![0.0; 2];
    let mut second = vec![0.0; 3];
    split
        .render_into(
            &mut split_source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 2,
            },
            &mut first,
        )
        .expect("first partition");
    split
        .render_into(
            &mut split_source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 2,
                frames: 3,
            },
            &mut second,
        )
        .expect("second partition");
    assert_eq!([first, second].concat(), whole_pcm);

    let long_resolver = TestDelayProcessorResolver {
        latency_frames: 7,
        realtime_capable: true,
        fail_first_state_entry: false,
        ..Default::default()
    };
    let long_sequence = sequence_with_parallel_hosted_delay();
    let long_output = long_sequence.audio_program.outputs[0].id;
    let long_program = Arc::new(
        compile_audio_program(&long_sequence, AudioCompileRequest::program(long_output))
            .expect("long-lookahead semantic program"),
    );
    let long_plan = Arc::new(
        PreparedAudioPlan::prepare_with_processor_resolver(
            long_program,
            AudioRenderContract {
                sample_rate: 2,
                channel_layout: AudioChannelLayout::Mono,
                max_block_frames: 3,
                processing_mode: AudioProcessingMode::Realtime,
                processor_session_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
                public_output_lookahead_budget_frames:
                    AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
                compensation_delay_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
            },
            AudioKernelBackend::RuntimeVectorized,
            &long_resolver,
        )
        .expect("long-lookahead plan"),
    );
    assert_eq!(long_plan.public_output_lookahead_frames(), 7);
    let mut long_session = AudioRenderSession::new(long_plan).expect("long Session");
    long_session
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(22),
            start_sample: 0,
        })
        .expect("long entry");
    let mut long_source = RampSource::default();
    let mut aligned = [0.0; 3];
    long_session
        .render_into(
            &mut long_source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 3,
            },
            &mut aligned,
        )
        .expect("lookahead larger than max block");
    assert_eq!(aligned, [2.0, 4.0, 6.0]);
}

#[test]
fn algorithmic_latency_preserves_signal_time_for_every_downstream_automation_stage() {
    let mut sequence = sequence_with_audio_clip();
    let track_id = sequence.audio_tracks[0].id;
    let scope_id = sequence.audio_tracks[0].clips[0].audio_components[0].processing.scope_id;
    sequence.audio_tracks[0].clips[0].audio_components[0].volume_automation =
        Some(db_curve(CLIP_VOLUME_DB_PARAMETER_ID, 0.0, 6.0));
    sequence
        .audio_program
        .track_channels
        .get_mut(&track_id)
        .expect("Track channel")
        .strip
        .fader_automation = Some(db_curve(FADER_DB_PARAMETER_ID, 0.0, 6.0));
    sequence.audio_program.routes[0].gain_automation = Some(route_gain_curve(0.0, 6.0));

    let scope = sequence
        .audio_program
        .processing_scopes
        .iter_mut()
        .find(|scope| scope.id == scope_id)
        .expect("processing Scope");
    scope.input_gain_automation = Some(db_curve(INPUT_GAIN_DB_PARAMETER_ID, 0.0, 6.0));
    scope.processors.processors.push(AudioProcessorInstance {
        id: mondrian_core::AudioProcessorInstanceId::new(),
        definition: mondrian_timeline::AudioProcessorDefinitionRef::Clap {
            plugin_id: "test.mondrian.delay".to_owned(),
            schema_version: 1,
            audio_port_config: None,
            binary_sha256: None,
        },
        bypassed: false,
        parameters: Default::default(),
        opaque_state: None,
    });
    let mut gain = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
    gain.set_parameter_automation(gain_curve(0.0, 6.0)).expect("Gain automation");
    scope.processors.processors.push(gain);

    let output = sequence.audio_program.outputs[0].id;
    let compiled = Arc::new(
        compile_audio_program(&sequence, AudioCompileRequest::program(output))
            .expect("semantic program"),
    );
    let resolver = TestDelayProcessorResolver {
        latency_frames: 2,
        realtime_capable: true,
        fail_first_state_entry: false,
        ..Default::default()
    };
    let plan = Arc::new(
        PreparedAudioPlan::prepare_with_processor_resolver(
            compiled,
            AudioRenderContract {
                sample_rate: 2,
                channel_layout: AudioChannelLayout::Mono,
                max_block_frames: 5,
                processing_mode: AudioProcessingMode::Realtime,
                processor_session_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
                public_output_lookahead_budget_frames:
                    AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
                compensation_delay_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
            },
            AudioKernelBackend::RuntimeVectorized,
            &resolver,
        )
        .expect("stage-time plan"),
    );
    assert_eq!(plan.public_output_lookahead_frames(), 2);
    assert_eq!(plan.schedule.processors.len(), 2);
    assert_eq!(plan.schedule.processors[0].input_signal_delay_frames, 0);
    assert_eq!(plan.schedule.processors[1].input_signal_delay_frames, 2);

    let mut session = AudioRenderSession::new(Arc::clone(&plan)).expect("Session");
    let gain_events = session
        .processor_parameter_events_for_test(
            1,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 2,
                frames: 3,
            },
        )
        .expect("stage-local Gain events");
    assert_eq!(
        gain_events[0].1.iter().map(|event| event.value).collect::<Vec<_>>(),
        vec![0.0, 3.0, 6.0]
    );
    session
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(50),
            start_sample: 0,
        })
        .expect("entry");
    let mut source = RampSource::default();
    let mut pcm = [0.0; 5];
    session
        .render_into(
            &mut source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 5,
            },
            &mut pcm,
        )
        .expect("Timeline-aligned render");
    for (sample, (source_value, db)) in pcm.iter().zip([
        (1.0_f32, 0.0),
        (2.0, 3.0),
        (3.0, 6.0),
        (4.0, 6.0),
        (5.0, 6.0),
    ]) {
        let expected = source_value * crate::dsp::db_to_linear(db).powi(5);
        assert!(
            (sample - expected).abs() <= 1.0e-4,
            "sample={sample} expected={expected}"
        );
    }

    let rate = mondrian_core::AudioSampleRate::new(plan.contract().sample_rate).unwrap();
    let loop_range = mondrian_core::AudioSampleLoop::from_timeline(
        TimelineTimeRange::new(tt(1, 2), tt(4, 2)).unwrap(),
        rate,
    )
    .unwrap();
    let mut looped = AudioRenderSession::new(plan).expect("looping session");
    looped
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(1),
            start_sample: 0,
        })
        .unwrap();
    let mut loop_source = RampSource::default();
    for (start_sample, expected) in [(0, pcm), (5, [pcm[1], pcm[2], pcm[3], pcm[4], pcm[1]])] {
        let mut actual = [0.0; 5];
        looped
            .render_into_admitted(
                &mut loop_source,
                AudioRenderRequest {
                    transport_activity: None,
                    start_sample,
                    frames: actual.len(),
                },
                &mut actual,
                None,
                Some(loop_range),
            )
            .unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn processor_session_scratch_budget_fails_closed_during_preparation() {
    let sequence = sequence_with_parallel_sample_delay(2);
    let output = sequence.audio_program.outputs[0].id;
    let compiled = Arc::new(
        compile_audio_program(&sequence, AudioCompileRequest::program(output))
            .expect("semantic program"),
    );
    let error = PreparedAudioPlan::prepare(
        compiled,
        AudioRenderContract {
            sample_rate: 2,
            channel_layout: AudioChannelLayout::Mono,
            max_block_frames: 5,
            processing_mode: AudioProcessingMode::Realtime,
            processor_session_scratch_budget_bytes: 7,
            public_output_lookahead_budget_frames:
                AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
            compensation_delay_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
        },
    )
    .expect_err("eight bytes cannot fit a seven-byte budget");
    assert_eq!(
        error,
        AudioCompileError::ProcessorScratchBudgetExceeded { required_bytes: 8, budget_bytes: 7 }
    );
}

#[test]
fn public_lookahead_and_compensation_storage_fail_closed_at_preparation() {
    let identity_sequence = sequence_with_audio_clip();
    let identity_output = identity_sequence.audio_program.outputs[0].id;
    let identity_program = Arc::new(
        compile_audio_program(
            &identity_sequence,
            AudioCompileRequest::program(identity_output),
        )
        .expect("identity semantic program"),
    );
    PreparedAudioPlan::prepare(
        identity_program,
        AudioRenderContract {
            sample_rate: 2,
            channel_layout: AudioChannelLayout::Mono,
            max_block_frames: 5,
            processing_mode: AudioProcessingMode::Realtime,
            processor_session_scratch_budget_bytes: 0,
            public_output_lookahead_budget_frames: 0,
            compensation_delay_scratch_budget_bytes: 0,
        },
    )
    .expect("zero budgets admit a plan with no corresponding storage or lookahead");

    let sequence = sequence_with_parallel_hosted_delay();
    let output = sequence.audio_program.outputs[0].id;
    let compiled = Arc::new(
        compile_audio_program(&sequence, AudioCompileRequest::program(output))
            .expect("semantic program"),
    );
    let resolver = TestDelayProcessorResolver {
        latency_frames: 2,
        realtime_capable: true,
        fail_first_state_entry: false,
        ..Default::default()
    };
    let lookahead_error = PreparedAudioPlan::prepare_with_processor_resolver(
        Arc::clone(&compiled),
        AudioRenderContract {
            sample_rate: 2,
            channel_layout: AudioChannelLayout::Mono,
            max_block_frames: 5,
            processing_mode: AudioProcessingMode::Realtime,
            processor_session_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
            public_output_lookahead_budget_frames: 1,
            compensation_delay_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
        },
        AudioKernelBackend::RuntimeVectorized,
        &resolver,
    )
    .expect_err("two frames cannot fit a one-frame public lookahead budget");
    assert_eq!(
        lookahead_error,
        AudioCompileError::PublicOutputLookaheadBudgetExceeded {
            required_frames: 2,
            budget_frames: 1,
        }
    );

    let compensation_error = PreparedAudioPlan::prepare_with_processor_resolver(
        compiled,
        AudioRenderContract {
            sample_rate: 2,
            channel_layout: AudioChannelLayout::Mono,
            max_block_frames: 5,
            processing_mode: AudioProcessingMode::Realtime,
            processor_session_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
            public_output_lookahead_budget_frames:
                AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
            compensation_delay_scratch_budget_bytes: 7,
        },
        AudioKernelBackend::RuntimeVectorized,
        &resolver,
    )
    .expect_err("two mono PDC frames require eight bytes");
    assert_eq!(
        compensation_error,
        AudioCompileError::CompensationScratchBudgetExceeded { required_bytes: 8, budget_bytes: 7 }
    );
}

#[test]
fn processor_mode_capability_is_enforced_during_preparation() {
    let sequence = sequence_with_parallel_hosted_delay();
    let output = sequence.audio_program.outputs[0].id;
    let compiled = Arc::new(
        compile_audio_program(&sequence, AudioCompileRequest::program(output))
            .expect("semantic program"),
    );
    let resolver = TestDelayProcessorResolver {
        latency_frames: 2,
        realtime_capable: false,
        fail_first_state_entry: false,
        ..Default::default()
    };
    let error = PreparedAudioPlan::prepare_with_processor_resolver(
        compiled,
        AudioRenderContract {
            sample_rate: 48_000,
            channel_layout: AudioChannelLayout::Mono,
            max_block_frames: 256,
            processing_mode: AudioProcessingMode::Realtime,
            processor_session_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
            public_output_lookahead_budget_frames:
                AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
            compensation_delay_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
        },
        AudioKernelBackend::RuntimeVectorized,
        &resolver,
    )
    .expect_err("offline-only processor cannot enter realtime plan");
    assert!(matches!(
        error,
        AudioCompileError::ProcessorPreparation(AudioProcessorHostError::InvalidContract(_))
    ));
}

#[test]
fn failed_processor_state_entry_poisons_the_new_epoch_before_partial_reset() {
    let sequence = sequence_with_parallel_hosted_delay();
    let output = sequence.audio_program.outputs[0].id;
    let compiled = Arc::new(
        compile_audio_program(&sequence, AudioCompileRequest::program(output))
            .expect("semantic program"),
    );
    let resolver = TestDelayProcessorResolver {
        latency_frames: 2,
        realtime_capable: true,
        fail_first_state_entry: true,
        ..Default::default()
    };
    let plan = Arc::new(
        PreparedAudioPlan::prepare_with_processor_resolver(
            compiled,
            AudioRenderContract {
                sample_rate: 2,
                channel_layout: AudioChannelLayout::Mono,
                max_block_frames: 4,
                processing_mode: AudioProcessingMode::Realtime,
                processor_session_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
                public_output_lookahead_budget_frames:
                    AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
                compensation_delay_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
            },
            AudioKernelBackend::RuntimeVectorized,
            &resolver,
        )
        .expect("hosted plan"),
    );
    let mut session = AudioRenderSession::new(plan).expect("Session");
    let first_epoch = AudioContinuityEpoch::new(10);
    assert!(matches!(
        session.enter_state(AudioStateEntry { epoch: first_epoch, start_sample: 0 }),
        Err(AudioExecutionError::ProcessorHost(
            AudioProcessorHostError::StateEntry(_)
        ))
    ));
    let mut source = RampSource::default();
    let mut pcm = vec![0.0; 4];
    assert_eq!(
        session.render_into(
            &mut source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4
            },
            &mut pcm,
        ),
        Err(AudioExecutionError::ContinuityPoisoned(first_epoch))
    );
    assert_eq!(
        session.enter_state(AudioStateEntry { epoch: first_epoch, start_sample: 0 }),
        Err(AudioExecutionError::ReusedContinuityEpoch(first_epoch))
    );

    session
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(11),
            start_sample: 0,
        })
        .expect("fresh epoch recovers");
    session
        .render_into(
            &mut source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4,
            },
            &mut pcm,
        )
        .expect("recovered render");
    assert_eq!(pcm, vec![2.0, 4.0, 6.0, 8.0]);
}

#[test]
fn processor_panic_is_contained_and_poisons_stateful_continuity() {
    let resolver = TestDelayProcessorResolver {
        latency_frames: 2,
        realtime_capable: true,
        panic_on_process: true,
        ..Default::default()
    };
    let plan = prepared_parallel_delay_plan(&resolver);
    let mut session = AudioRenderSession::new(plan).expect("Session");
    let epoch = AudioContinuityEpoch::new(70);
    session
        .enter_state(AudioStateEntry { epoch, start_sample: 0 })
        .expect("state entry before injected process panic");
    let mut source = RampSource::default();
    let mut pcm = vec![0.0; 4];
    assert!(matches!(
        session.render_into(
            &mut source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4
            },
            &mut pcm,
        ),
        Err(AudioExecutionError::ProcessorHost(
            AudioProcessorHostError::AdapterPanicked("block processing")
        ))
    ));
    assert_eq!(
        session.render_into(
            &mut source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4
            },
            &mut pcm,
        ),
        Err(AudioExecutionError::ContinuityPoisoned(epoch))
    );
}

#[test]
fn failed_stateless_processor_instance_cannot_be_reused() {
    let resolver = TestDelayProcessorResolver {
        latency_frames: 0,
        realtime_capable: true,
        panic_on_process: true,
        ..Default::default()
    };
    let plan = prepared_parallel_delay_plan(&resolver);
    assert!(!plan.requires_state_entry());
    let mut session = AudioRenderSession::new(plan).expect("Session");
    let mut source = RampSource::default();
    let mut pcm = vec![0.0; 4];
    assert!(matches!(
        session.render_into(
            &mut source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4
            },
            &mut pcm,
        ),
        Err(AudioExecutionError::ProcessorHost(
            AudioProcessorHostError::AdapterPanicked("block processing")
        ))
    ));
    assert_eq!(
        session.render_into(
            &mut source,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4
            },
            &mut pcm,
        ),
        Err(AudioExecutionError::ProcessorHost(
            AudioProcessorHostError::PoisonedInstance
        ))
    );
}

#[test]
fn looped_session_preserves_compensated_output_and_publishes_one_meter_per_request() {
    let resolver = TestDelayProcessorResolver {
        latency_frames: 2,
        realtime_capable: true,
        ..Default::default()
    };
    let plan = prepared_parallel_delay_plan(&resolver);
    assert_eq!(plan.public_output_lookahead_frames(), 2);
    let rate = mondrian_core::AudioSampleRate::new(2).unwrap();
    let loop_range = mondrian_core::AudioSampleLoop::from_timeline(
        TimelineTimeRange::new(tt(1, 2), tt(4, 2)).unwrap(),
        rate,
    )
    .unwrap();
    let mut session = AudioRenderSession::new(plan).unwrap();
    session
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(1),
            start_sample: 0,
        })
        .unwrap();
    let mut source = RampSource::default();

    for (block, expected) in [
        [2.0, 4.0, 6.0, 8.0],
        [10.0, 4.0, 6.0, 8.0],
        [10.0, 4.0, 6.0, 8.0],
    ]
    .into_iter()
    .enumerate()
    {
        let start_sample = i64::try_from(block * expected.len()).unwrap();
        let mut pcm = [0.0; 4];
        session
            .render_into_admitted(
                &mut source,
                AudioRenderRequest {
                    transport_activity: None,
                    start_sample,
                    frames: pcm.len(),
                },
                &mut pcm,
                None,
                Some(loop_range),
            )
            .unwrap();
        assert_eq!(pcm, expected);
        let meter = session.latest_meter_frame();
        assert_eq!(meter.block_serial, (block + 1) as u64);
        assert_eq!(meter.start_sample, loop_range.project_sample(start_sample));
        assert_eq!(meter.frames, pcm.len());
    }
}

fn prepared_parallel_delay_plan(resolver: &TestDelayProcessorResolver) -> Arc<PreparedAudioPlan> {
    parallel_delay_chain(resolver, 1)
}

fn parallel_delay_chain(
    resolver: &TestDelayProcessorResolver,
    depth: usize,
) -> Arc<PreparedAudioPlan> {
    let mut sequence = sequence_with_parallel_hosted_delay();
    let inserts = &mut sequence.audio_program.buses[0].strip.pre_fader.processors;
    for _ in 1..depth {
        let mut next = inserts[0].clone();
        next.id = mondrian_core::AudioProcessorInstanceId::new();
        inserts.push(next);
    }
    let output = sequence.audio_program.outputs[0].id;
    let compiled = Arc::new(
        compile_audio_program(&sequence, AudioCompileRequest::program(output))
            .expect("semantic program"),
    );
    Arc::new(
        PreparedAudioPlan::prepare_with_processor_resolver(
            compiled,
            AudioRenderContract {
                sample_rate: 2,
                channel_layout: AudioChannelLayout::Mono,
                max_block_frames: 4,
                processing_mode: AudioProcessingMode::Realtime,
                processor_session_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
                public_output_lookahead_budget_frames:
                    AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
                compensation_delay_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
            },
            AudioKernelBackend::RuntimeVectorized,
            resolver,
        )
        .expect("hosted plan"),
    )
}

#[test]
fn serial_inserts_keep_wraps_local_without_multiplying_source_reads() {
    let rate = mondrian_core::AudioSampleRate::new(2).unwrap();
    let range = mondrian_core::AudioSampleLoop::from_timeline(
        TimelineTimeRange::new(tt(1, 2), tt(4, 2)).unwrap(),
        rate,
    )
    .unwrap();
    // The chain delay exceeds a loop. Compare the same aggregate delay
    // with one insert, including the initial pull and non-aligned windows.
    let render = |depth, latency_frames| {
        let resolver = TestDelayProcessorResolver {
            latency_frames,
            realtime_capable: true,
            ..Default::default()
        };
        let mut session = AudioRenderSession::new(parallel_delay_chain(&resolver, depth)).unwrap();
        session
            .enter_state(AudioStateEntry {
                epoch: AudioContinuityEpoch::new(1),
                start_sample: 0,
            })
            .unwrap();
        let mut source = RampSource::default();
        let mut pcm = Vec::new();
        for (index, frames) in [4, 3, 1, 2, 4].into_iter().enumerate() {
            let start = pcm.len();
            pcm.resize(start + frames, 0.0);
            session
                .render_into_admitted(
                    &mut source,
                    AudioRenderRequest {
                        transport_activity: None,
                        start_sample: start as i64,
                        frames,
                    },
                    &mut pcm[start..],
                    None,
                    Some(range),
                )
                .unwrap();
            assert_eq!(session.latest_meter_frame().block_serial, index as u64 + 1);
        }
        for (index, sample) in pcm.iter().enumerate() {
            assert_eq!(
                *sample,
                2.0 * (range.project_sample(index as i64) + 1) as f32
            );
        }
        (pcm, source.block_reads)
    };
    assert_eq!(render(4, 1), render(1, 4));
}

#[test]
fn delivery_retains_graph_clip_and_stateful_nested_owners() {
    let program = sequence_with_parallel_sample_delay(2);
    let scoped = sequence_with_scope_sample_delay(tt(1, 1), tt(3, 2), 2);
    let mut nested = Sequence::new("nested stateful source");
    nested.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let nested_clip =
        Clip::new_nested_sequence(program.id, TimelineTime::ZERO, tt(4, 1), None).unwrap();
    nested
        .add_nested_audio_clip(
            nested.audio_tracks[0].id,
            nested_clip,
            program.audio_program.outputs[0].id,
        )
        .unwrap();
    let mut retimed = Sequence::new("fast nested source with a cold first repeat");
    retimed.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let mut clip =
        Clip::new_nested_sequence(program.id, TimelineTime::ZERO, tt(2, 1), None).unwrap();
    clip.set_constant_source_time_map(tt(1, 2), TimeScale::new(2, 1).unwrap())
        .unwrap();
    retimed
        .add_nested_audio_clip(
            retimed.audio_tracks[0].id,
            clip,
            program.audio_program.outputs[0].id,
        )
        .unwrap();
    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 4,
        processing_mode: AudioProcessingMode::Realtime,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let loop_range = mondrian_core::AudioSampleLoop::from_timeline(
        TimelineTimeRange::new(TimelineTime::ZERO, tt(4, 1)).unwrap(),
        mondrian_core::AudioSampleRate::new(contract.sample_rate).unwrap(),
    )
    .unwrap();
    let cancel = ExecutionCancellationToken::new();
    for (sequence, children) in [
        (&program, &[][..]),
        (&scoped, &[][..]),
        (&nested, std::slice::from_ref(&program)),
        (&retimed, std::slice::from_ref(&program)),
    ] {
        let runtime = AudioProgramRuntime::build(
            sequence,
            children,
            &RecordingResolver::default(),
            contract,
            None,
        )
        .unwrap();
        let mut delivery =
            crate::AudioProgramDeliveryRuntime::prepare_standard(runtime, contract.channel_layout)
                .unwrap();
        let epoch = AudioContinuityEpoch::new(1);
        delivery
            .enter_playback_loop_cancellable(epoch, 20, loop_range, &cancel)
            .unwrap();
        assert_eq!(delivery.retained_playback_loop(), Some(loop_range));
        assert_eq!(delivery.submitted_window_for_test(), Some((epoch, 4)));
        let mut pcm = [0.0; 4];
        delivery
            .render_into_cancellable(
                AudioRenderRequest {
                    start_sample: 20,
                    frames: 4,
                    transport_activity: None,
                },
                &mut pcm,
                &cancel,
            )
            .unwrap();
        assert_eq!(delivery.submitted_window_for_test(), Some((epoch, 8)));
        let followup: &[(i64, [f32; 4])] = if sequence.id == scoped.id {
            // The authored two-sample delay is audible and is uncompensated.
            assert_eq!(pcm, [0.0, 0.0, 3.0, 0.0]);
            &[
                (24, [0.0, 0.0, 0.0, 0.0]),
                (28, [1.0, 2.0, 3.0, 0.0]),
                (32, [0.0, 0.0, 0.0, 0.0]),
            ]
        } else if sequence.id == nested.id {
            assert_eq!(pcm, [5.0, 6.0, 12.0, 14.0]);
            // The first two samples of each repeat include the delayed
            // final two samples from the preceding child interval.
            &[
                (24, [8.0, 10.0, 4.0, 6.0]),
                (28, [8.0, 10.0, 12.0, 14.0]),
                (32, [8.0, 10.0, 4.0, 6.0]),
            ]
        } else if sequence.id == retimed.id {
            assert_eq!(pcm, [0.0; 4]);
            // Demand selects child samples 1/3/5/7. Sample 8 at the far
            // edge is skipped by the parent but must advance the child DSP.
            &[
                (24, [2.0, 6.0, 10.0, 14.0]),
                (28, [0.0; 4]),
                (32, [10.0, 6.0, 10.0, 14.0]),
            ]
        } else {
            &[]
        };
        for &(start_sample, expected) in followup {
            delivery
                .render_into_cancellable(
                    AudioRenderRequest { start_sample, frames: 4, transport_activity: None },
                    &mut pcm,
                    &cancel,
                )
                .unwrap();
            assert_eq!(pcm, expected);
        }
    }
}

#[test]
fn nested_public_output_uses_an_independent_recursive_session() {
    let child = sequence_with_audio_clip();
    let child_output = child.audio_program.outputs[0].id;

    let mut root = Sequence::new("root");
    root.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let root_track = root.audio_tracks[0].id;
    let nested_clip = Clip::new_nested_sequence(
        child.id,
        TimelineTime::ZERO,
        tt(4, 1),
        Some("child".to_owned()),
    )
    .expect("nested clip");
    root.add_nested_audio_clip(root_track, nested_clip, child_output)
        .expect("nested audio authoring");

    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 8,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let mut runtime = AudioProgramRuntime::build(&root, &[child], &RampResolver, contract, None)
        .expect("recursive runtime");
    assert_eq!(runtime.public_output_lookahead_frames(), 0);
    let mut pcm = vec![0.0; 4];
    runtime
        .render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4,
            },
            &mut pcm,
        )
        .expect("nested render");
    assert_eq!(pcm, vec![1.0, 2.0, 3.0, 4.0]);
}

#[test]
fn range_scoped_runtime_binds_only_audible_intersecting_sources() {
    let mut sequence = Sequence::new("range-scoped Runtime");
    sequence.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let track_id = sequence.audio_tracks[0].id;
    let selected_asset = AssetId::new();
    let off_range_asset = AssetId::new();
    sequence
        .add_media_audio_clip(
            track_id,
            Clip::new(selected_asset, tt(0, 1), tt(4, 1)).expect("selected Clip"),
            AudioSourceComponentId::primary(),
        )
        .expect("selected audio");
    sequence
        .add_media_audio_clip(
            track_id,
            Clip::new(off_range_asset, tt(10, 1), tt(4, 1)).expect("off-range Clip"),
            AudioSourceComponentId::primary(),
        )
        .expect("off-range audio");
    let resolver = RecordingResolver::default();
    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 8,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let mut runtime = AudioProgramRuntime::build_for_range_with_resource_grant(
        &sequence,
        &[],
        &resolver,
        contract,
        None,
        TimelineTimeRange::new(tt(0, 1), tt(4, 1)).expect("selection"),
        AudioRuntimeResourceGrant::new(8, 64 * 1024 * 1024, 64 * 1024 * 1024),
    )
    .expect("range-scoped Runtime");

    assert_eq!(
        resolver.resolved_assets.lock().expect("recorded sources").as_slice(),
        &[selected_asset]
    );
    let mut pcm = [0.0; 4];
    runtime
        .render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4,
            },
            &mut pcm,
        )
        .expect("selected render");
    assert_eq!(pcm, [1.0, 2.0, 3.0, 4.0]);
}

#[test]
fn whole_program_runtime_does_not_bind_a_mute_gated_post_mute_source() {
    let mut sequence = sequence_with_audio_clip();
    sequence.audio_tracks[0].is_muted = true;
    let resolver = RecordingResolver::default();
    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 8,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let mut runtime = AudioProgramRuntime::build(&sequence, &[], &resolver, contract, None)
        .expect("mute-gated Runtime");

    assert_eq!(
        runtime.execution_demand(),
        AudioProgramExecutionDemand::ProvenSilent
    );
    assert!(resolver.resolved_assets.lock().expect("recorded sources").is_empty());
    let mut pcm = [1.0; 4];
    runtime
        .render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4,
            },
            &mut pcm,
        )
        .expect("silent Runtime");
    assert_eq!(pcm, [0.0; 4]);
}

#[test]
fn root_audition_compiles_only_soloed_tracks_and_meters_the_executed_closure() {
    let mut sequence = sequence_with_audio_clip();
    let first_track = sequence.audio_tracks[0].id;
    let second_track = sequence.add_audio_track();
    sequence
        .add_media_audio_clip(
            second_track,
            Clip::new(AssetId::new(), TimelineTime::ZERO, tt(4, 1)).expect("second Clip"),
            AudioSourceComponentId::primary(),
        )
        .expect("second audio Clip");
    let output_id = sequence.audio_program.outputs[0].id;
    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 8,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let mut runtime = AudioProgramRuntime::build_with_compile_request_and_resource_grant(
        &sequence,
        &[],
        &RampResolver,
        contract,
        AudioCompileRequest {
            output_id,
            audition: AudioAuditionOverlay {
                soloed_tracks: std::collections::BTreeSet::from([second_track]),
            },
        },
        AudioRuntimeResourceGrant::new(8, 64 * 1024 * 1024, 64 * 1024 * 1024),
    )
    .expect("soloed Runtime");
    let mut pcm = [0.0; 4];
    runtime
        .render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4,
            },
            &mut pcm,
        )
        .expect("soloed render");

    assert_eq!(pcm, [1.0, 2.0, 3.0, 4.0]);
    let meter = runtime.latest_meter_frame();
    assert_eq!(meter.block_serial, 1);
    assert!(meter.target(AudioMeterTarget::Track(first_track)).is_none());
    assert!(meter.target(AudioMeterTarget::Track(second_track)).is_some());
    assert!(meter.target(AudioMeterTarget::ProgramOutput(output_id)).is_some());
}

#[test]
fn root_audition_does_not_leak_parent_track_identity_into_nested_programs() {
    let child = sequence_with_audio_clip();
    let child_output = child.audio_program.outputs[0].id;
    let mut root = Sequence::new("soloed nested root");
    root.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let root_track = root.audio_tracks[0].id;
    root.add_nested_audio_clip(
        root_track,
        Clip::new_nested_sequence(
            child.id,
            TimelineTime::ZERO,
            tt(4, 1),
            Some("child".to_owned()),
        )
        .expect("nested Clip"),
        child_output,
    )
    .expect("nested audio");
    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 8,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let root_output = root.audio_program.outputs[0].id;
    let mut runtime = AudioProgramRuntime::build_with_compile_request_and_resource_grant(
        &root,
        std::slice::from_ref(&child),
        &RampResolver,
        contract,
        AudioCompileRequest {
            output_id: root_output,
            audition: AudioAuditionOverlay {
                soloed_tracks: std::collections::BTreeSet::from([root_track]),
            },
        },
        AudioRuntimeResourceGrant::new(8, 64 * 1024 * 1024, 64 * 1024 * 1024),
    )
    .expect("nested solo Runtime");
    let mut pcm = [0.0; 4];
    runtime
        .render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4,
            },
            &mut pcm,
        )
        .expect("nested solo render");

    assert_eq!(pcm, [1.0, 2.0, 3.0, 4.0]);
}

#[test]
fn repeated_nested_sequence_placements_consume_distinct_runtime_occurrences() {
    let child = sequence_with_audio_clip();
    let child_output = child.audio_program.outputs[0].id;
    let mut root = Sequence::new("repeated child");
    root.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let root_track = root.audio_tracks[0].id;
    for start in [TimelineTime::ZERO, tt(4, 1)] {
        let nested = Clip::new_nested_sequence(
            child.id,
            start,
            tt(4, 1),
            Some("child occurrence".to_owned()),
        )
        .expect("nested Clip");
        root.add_nested_audio_clip(root_track, nested, child_output)
            .expect("nested authoring");
    }
    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 8,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let baseline = AudioProgramRuntime::build(
        &root,
        std::slice::from_ref(&child),
        &RampResolver,
        contract,
        None,
    )
    .expect("baseline Runtime");
    let footprint = baseline.resource_footprint();
    assert_eq!(footprint.runtime_occurrences, 3);
    assert!(footprint.fixed_resident_bytes > 0);
    assert!(footprint.prepared_logical_bytes > 0);

    let error = match AudioProgramRuntime::build_with_resource_grant(
        &root,
        std::slice::from_ref(&child),
        &RampResolver,
        contract,
        None,
        AudioRuntimeResourceGrant::new(
            2,
            footprint.fixed_resident_bytes,
            footprint.prepared_logical_bytes,
        ),
    ) {
        Ok(_) => panic!("two occurrence slots cannot admit two placements plus the root"),
        Err(error) => error,
    };
    assert!(matches!(
        error,
        AudioRuntimeBuildError::ResourceGrantExceeded {
            category: AudioRuntimeResourceCategory::RuntimeOccurrences,
            required: 3,
            granted: 2,
            ..
        }
    ));

    let exact = AudioProgramRuntime::build_with_resource_grant(
        &root,
        &[child],
        &RampResolver,
        contract,
        None,
        AudioRuntimeResourceGrant::new(
            footprint.runtime_occurrences,
            footprint.fixed_resident_bytes,
            footprint.prepared_logical_bytes,
        ),
    )
    .expect("exact closure grant");
    assert_eq!(exact.resource_footprint(), footprint);
}

#[test]
fn nested_public_output_hides_child_lookahead_without_double_compensation() {
    let child = sequence_with_parallel_hosted_delay();
    let child_output = child.audio_program.outputs[0].id;
    let mut root = Sequence::new("root");
    root.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let root_track = root.audio_tracks[0].id;
    let nested_clip = Clip::new_nested_sequence(
        child.id,
        TimelineTime::ZERO,
        tt(4, 1),
        Some("lookahead child".to_owned()),
    )
    .expect("nested Clip");
    root.add_nested_audio_clip(root_track, nested_clip, child_output)
        .expect("nested audio authoring");

    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 4,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let resolver = TestDelayProcessorResolver {
        latency_frames: 2,
        realtime_capable: true,
        fail_first_state_entry: false,
        ..Default::default()
    };
    let mut runtime =
        AudioProgramRuntime::build_with_compile_request_processor_resolver_and_resource_grant(
            &root,
            &[child],
            &RampResolver,
            &resolver,
            contract,
            AudioCompileRequest::program(root.audio_program.outputs[0].id),
            AudioRuntimeResourceGrant::new(64, 512 * 1024 * 1024, 128 * 1024 * 1024),
        )
        .expect("recursive lookahead runtime");
    assert_eq!(runtime.public_output_lookahead_frames(), 0);
    assert!(runtime.requires_state_entry());
    runtime
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(60),
            start_sample: 0,
        })
        .expect("root entry");
    let mut pcm = [0.0; 4];
    runtime
        .render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4,
            },
            &mut pcm,
        )
        .expect("nested normalized render");
    assert_eq!(pcm, [2.0, 4.0, 6.0, 8.0]);
}

#[test]
fn standard_component_mapping_converts_native_media_before_sequence_processing() {
    let mut sequence = sequence_with_audio_clip();
    sequence.settings.audio_channel_layout = AudioChannelLayout::Stereo;
    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: 8,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let mut runtime = AudioProgramRuntime::build(&sequence, &[], &RampResolver, contract, None)
        .expect("mono source mapped to stereo Sequence");
    let mut pcm = vec![0.0; 6];
    runtime
        .render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 3,
            },
            &mut pcm,
        )
        .expect("mapped media render");
    assert_eq!(pcm, vec![1.0, 1.0, 2.0, 2.0, 3.0, 3.0]);
}

#[test]
fn standard_stereo_component_mapping_preserves_surround_front_pair() {
    for channel_layout in [
        AudioChannelLayout::Surround51Side,
        AudioChannelLayout::Surround71,
    ] {
        let mut sequence = sequence_with_audio_clip();
        sequence.settings.audio_channel_layout = channel_layout;
        let contract = AudioRenderContract {
            sample_rate: 2,
            channel_layout,
            max_block_frames: 8,
            processing_mode: AudioProcessingMode::Offline,
            processor_session_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
            public_output_lookahead_budget_frames:
                AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
            compensation_delay_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
        };
        let mut runtime =
            AudioProgramRuntime::build(&sequence, &[], &StereoRampResolver, contract, None)
                .expect("stereo source mapped to surround Sequence");
        let channels = channel_layout.channel_count();
        let mut pcm = vec![f32::NAN; 3 * channels];
        runtime
            .render_into(
                AudioRenderRequest {
                    transport_activity: None,
                    start_sample: 0,
                    frames: 3,
                },
                &mut pcm,
            )
            .expect("mapped media render");
        for (frame, samples) in pcm.chunks_exact(channels).enumerate() {
            let value = (frame + 1) as f32;
            assert_eq!(&samples[..2], &[value, -value], "{channel_layout}");
            assert!(
                samples[2..].iter().all(|sample| *sample == 0.0),
                "{channel_layout}"
            );
        }
    }
}

#[test]
fn explicit_component_matrix_executes_in_the_shared_prepared_schedule() {
    let mut sequence = Sequence::new("explicit matrix");
    let track_id = sequence.audio_tracks[0].id;
    let clip = Clip::new(AssetId::new(), TimelineTime::ZERO, tt(4, 1)).expect("clip");
    sequence
        .add_media_audio_clip(track_id, clip, AudioSourceComponentId::primary())
        .expect("audio Clip");
    sequence.audio_tracks[0].clips[0].audio_components[0].channel_mapping =
        AudioComponentChannelMapping::Explicit(
            AudioChannelMixMatrix::new(
                AudioChannelLayout::Stereo,
                AudioChannelLayout::Stereo,
                [
                    AudioChannelMixEntry::new(1, 0, 1.0).expect("right to left"),
                    AudioChannelMixEntry::new(0, 1, 1.0).expect("left to right"),
                ],
            )
            .expect("swap matrix"),
        );
    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: 8,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let mut runtime =
        AudioProgramRuntime::build(&sequence, &[], &StereoRampResolver, contract, None)
            .expect("explicit matrix runtime");
    let mut pcm = vec![0.0; 4];
    runtime
        .render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 2,
            },
            &mut pcm,
        )
        .expect("explicit matrix render");
    assert_eq!(pcm, vec![-1.0, 1.0, -2.0, 2.0]);
}

#[test]
fn nested_output_uses_child_layout_then_parent_component_mapping() {
    let child = sequence_with_audio_clip();
    let child_output = child.audio_program.outputs[0].id;
    let mut root = Sequence::new("stereo parent");
    let track_id = root.audio_tracks[0].id;
    let nested = Clip::new_nested_sequence(
        child.id,
        TimelineTime::ZERO,
        tt(4, 1),
        Some("mono child".to_owned()),
    )
    .expect("nested Clip");
    root.add_nested_audio_clip(track_id, nested, child_output)
        .expect("nested audio");
    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: 8,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let mut runtime = AudioProgramRuntime::build(&root, &[child], &RampResolver, contract, None)
        .expect("child output mapped to parent layout");
    let mut pcm = vec![0.0; 4];
    runtime
        .render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 2,
            },
            &mut pcm,
        )
        .expect("nested mapped render");
    assert_eq!(pcm, vec![1.0, 1.0, 2.0, 2.0]);
}

#[test]
fn nested_stereo_reads_preserve_clip_edges_and_cache_crossings() {
    let contract = AudioRenderContract {
        sample_rate: 48_000,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: 11,
        processing_mode: AudioProcessingMode::Realtime,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let time = |frame| tt(frame, i64::from(contract.sample_rate));
    // Neither the media read nor the parent placement starts at a block edge.
    let mut child = Sequence::new("child");
    child.settings.audio_sample_rate = contract.sample_rate;
    child.settings.audio_channel_layout = contract.channel_layout;
    let mut media = Clip::new(AssetId::new(), time(0), time(64)).unwrap();
    media.set_constant_source_time_map(time(5), TimeScale::ONE).unwrap();
    child
        .add_media_audio_clip(
            child.audio_tracks[0].id,
            media,
            AudioSourceComponentId::primary(),
        )
        .unwrap();

    for (num, den) in [(1, 1), (3, 2), (2, 3), (-1, 1)] {
        let mut root = Sequence::new("parent");
        root.settings.audio_sample_rate = contract.sample_rate;
        root.settings.audio_channel_layout = contract.channel_layout;
        let mut clip = Clip::new_nested_sequence(child.id, time(3), time(34), None).unwrap();
        let origin = if num < 0 { 34 } else { 0 };
        clip.set_constant_source_time_map(time(origin), TimeScale::new(num, den).unwrap())
            .unwrap();
        root.add_nested_audio_clip(
            root.audio_tracks[0].id,
            clip,
            child.audio_program.outputs[0].id,
        )
        .unwrap();
        let mut runtime = AudioProgramRuntime::build(
            &root,
            std::slice::from_ref(&child),
            &StereoRampResolver,
            contract,
            None,
        )
        .unwrap();
        let mut start_sample = 0;
        for frames in [11, 6, 11, 11] {
            let mut pcm = vec![f32::NAN; frames * contract.channel_count()];
            runtime
                .render_into(
                    AudioRenderRequest { transport_activity: None, start_sample, frames },
                    &mut pcm,
                )
                .unwrap();
            for (i, pair) in pcm.chunks_exact(2).enumerate() {
                let local = start_sample + i as i64 - 3;
                let value = if (0..34).contains(&local) {
                    // At integer reverse boundaries the previous sample owns the edge.
                    let child_frame = if num < 0 {
                        origin - 1 - local
                    } else {
                        local * num / den
                    };
                    (child_frame + 5 + 1) as f32
                } else {
                    0.0
                };
                assert_eq!(pair, &[value, -value], "{num}/{den} local frame {local}");
            }
            start_sample += frames as i64;
        }
    }
}

#[test]
fn stateless_nested_runtime_preserves_fractional_reverse_mapping() {
    let child = sequence_with_audio_clip();
    let child_output = child.audio_program.outputs[0].id;
    let mut root = Sequence::new("root");
    root.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let root_track = root.audio_tracks[0].id;
    let mut nested_clip = Clip::new_nested_sequence(
        child.id,
        TimelineTime::ZERO,
        tt(4, 1),
        Some("reversed child".to_owned()),
    )
    .expect("nested clip");
    nested_clip
        .set_constant_source_time_map(
            tt(3, 1),
            TimeScale::new(-1, 2).expect("exact reverse scale"),
        )
        .expect("set source map");
    root.add_nested_audio_clip(root_track, nested_clip, child_output)
        .expect("nested audio authoring");

    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 4,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let mut runtime = AudioProgramRuntime::build(&root, &[child], &RampResolver, contract, None)
        .expect("stateless recursive runtime");
    let mut pcm = vec![0.0; 4];
    runtime
        .render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4,
            },
            &mut pcm,
        )
        .expect("stateless nested reverse render");
    // Source targets are 3, 2.75, 2.5, and 2.25 seconds. On the 2 Hz
    // child grid strict-predecessor lowering selects frames 5, 5, 4, 4;
    // RampSource exposes each zero-based frame as frame + 1.
    assert_eq!(pcm, vec![6.0, 6.0, 5.0, 5.0]);
}

#[test]
fn stateful_nested_runtime_replays_forward_mapping_across_child_blocks() {
    let child = sequence_with_audio_clip();
    let child_output = child.audio_program.outputs[0].id;

    let mut root = Sequence::new("root");
    root.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let root_track = root.audio_tracks[0].id;
    let mut nested_clip = Clip::new_nested_sequence(
        child.id,
        TimelineTime::ZERO,
        tt(4, 1),
        Some("retimed child".to_owned()),
    )
    .expect("nested clip");
    nested_clip
        .set_constant_source_time_map(tt(1, 4), TimeScale::new(3, 2).expect("exact forward scale"))
        .expect("set source map");
    root.add_nested_audio_clip(root_track, nested_clip, child_output)
        .expect("nested audio authoring");

    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 4,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let mut runtime = AudioProgramRuntime::build(&root, &[child], &RampResolver, contract, None)
        .expect("recursive runtime");
    runtime.require_state_entry_recursively_for_test();
    assert!(runtime.requires_state_entry());
    runtime
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(41),
            start_sample: 0,
        })
        .expect("recursive state entry");

    let mut first = vec![0.0; 2];
    runtime
        .render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 2,
            },
            &mut first,
        )
        .expect("first stateful nested retime block");
    let mut second = vec![0.0; 2];
    runtime
        .render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 2,
                frames: 2,
            },
            &mut second,
        )
        .expect("second stateful nested retime block");
    assert_eq!(first, vec![1.0, 3.0]);
    assert_eq!(second, vec![4.0, 6.0]);
}

#[test]
fn stateful_nested_runtime_rejects_reverse_state_evaluation() {
    let child = sequence_with_audio_clip();
    let child_output = child.audio_program.outputs[0].id;
    let mut root = Sequence::new("root");
    root.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let root_track = root.audio_tracks[0].id;
    let mut nested_clip = Clip::new_nested_sequence(
        child.id,
        TimelineTime::ZERO,
        tt(4, 1),
        Some("reversed child".to_owned()),
    )
    .expect("nested clip");
    nested_clip
        .set_constant_source_time_map(tt(3, 1), TimeScale::NEGATIVE_ONE)
        .expect("set source map");
    root.add_nested_audio_clip(root_track, nested_clip, child_output)
        .expect("nested audio authoring");

    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 4,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let mut runtime = AudioProgramRuntime::build(&root, &[child], &RampResolver, contract, None)
        .expect("recursive runtime");
    runtime.require_state_entry_recursively_for_test();
    runtime
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(42),
            start_sample: 0,
        })
        .expect("recursive state entry");

    let edit_id = root.audio_tracks[0].clips[0].audio_components[0].id;
    let error = runtime
        .render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4,
            },
            &mut [0.0; 4],
        )
        .expect_err("generic stateful child must not pretend to execute backwards");
    assert_eq!(
        error,
        AudioExecutionError::UnsupportedNestedStateDirection(edit_id)
    );
}

#[test]
fn stateful_nested_runtime_reenters_after_root_discontinuity() {
    let child = sequence_with_audio_clip();
    let child_output = child.audio_program.outputs[0].id;
    let mut root = Sequence::new("root");
    root.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let root_track = root.audio_tracks[0].id;
    let nested_clip = Clip::new_nested_sequence(
        child.id,
        TimelineTime::ZERO,
        tt(8, 1),
        Some("child".to_owned()),
    )
    .expect("nested clip");
    root.add_nested_audio_clip(root_track, nested_clip, child_output)
        .expect("nested audio authoring");

    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 2,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let mut runtime = AudioProgramRuntime::build(&root, &[child], &RampResolver, contract, None)
        .expect("recursive runtime");
    runtime.require_state_entry_recursively_for_test();
    runtime
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(51),
            start_sample: 0,
        })
        .expect("first recursive state entry");
    let mut first = vec![0.0; 2];
    runtime
        .render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 2,
            },
            &mut first,
        )
        .expect("first nested block");

    runtime
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(52),
            start_sample: 6,
        })
        .expect("seek recursive state entry");
    let mut after_seek = vec![0.0; 2];
    runtime
        .render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 6,
                frames: 2,
            },
            &mut after_seek,
        )
        .expect("nested block after seek");

    assert_eq!(first, vec![1.0, 2.0]);
    assert_eq!(after_seek, vec![7.0, 8.0]);
}

#[test]
fn direct_plan_preparation_rejects_unprepared_nested_source_dependency() {
    struct UnexpectedFactory;
    impl AudioProcessorResolver for UnexpectedFactory {
        fn prepare(
            &self,
            _: AudioProcessorPrepareRequest<'_>,
        ) -> Result<Arc<dyn AudioProcessorFactory>, AudioProcessorHostError> {
            panic!("unresolved child must fail before processor preparation");
        }
    }

    let child = sequence_with_audio_clip();
    let child_output = child.audio_program.outputs[0].id;
    let mut root = Sequence::new("root");
    root.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let root_track = root.audio_tracks[0].id;
    let nested_clip = Clip::new_nested_sequence(
        child.id,
        TimelineTime::ZERO,
        tt(4, 1),
        Some("child".to_owned()),
    )
    .expect("nested clip");
    root.add_nested_audio_clip(root_track, nested_clip, child_output)
        .expect("nested audio authoring");
    root.audio_program
        .track_channels
        .get_mut(&root_track)
        .unwrap()
        .strip
        .pre_fader
        .processors
        .push(AudioProcessorInstance::built_in(
            BUILTIN_GAIN_DEFINITION_ID,
            1,
        ));
    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 8,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let output = root.audio_program.outputs[0].id;
    let music = mondrian_core::MusicalTimeReference::new(tt(-7, 3), tt(3, 4)).unwrap();
    for reference in [None, Some(music)] {
        root.audio_program.set_constant_musical_time_reference(reference);
        let program = Arc::new(
            compile_audio_program(&root, AudioCompileRequest::program(output))
                .expect("semantic program"),
        );
        let error = PreparedAudioPlan::prepare_with_processor_resolver(
            program,
            contract,
            AudioKernelBackend::ScalarReference,
            &UnexpectedFactory,
        )
        .expect_err("nested source facts must be supplied by recursive preparation");
        assert!(matches!(
            error,
            AudioCompileError::InvalidPreparedGraph(reason)
                if reason.contains("no prepared child-output dependency")
        ));
    }
}

#[test]
fn nested_runtime_rejects_depth_beyond_the_shared_sequence_contract() {
    let mut child = sequence_with_audio_clip();
    let mut children = Vec::new();
    for index in 0..=mondrian_timeline::sequence::MAX_NESTED_SEQUENCE_RENDER_DEPTH {
        let child_output = child.audio_program.outputs[0].id;
        let mut parent = Sequence::new(format!("nested-{index}"));
        parent.settings.audio_channel_layout = AudioChannelLayout::Mono;
        let parent_track = parent.audio_tracks[0].id;
        let nested_clip = Clip::new_nested_sequence(
            child.id,
            TimelineTime::ZERO,
            tt(4, 1),
            Some(child.name.clone()),
        )
        .expect("nested clip");
        parent
            .add_nested_audio_clip(parent_track, nested_clip, child_output)
            .expect("nested audio authoring");
        children.push(child);
        child = parent;
    }

    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 8,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let error = match AudioProgramRuntime::build(&child, &children, &RampResolver, contract, None) {
        Ok(_) => panic!("depth above contract must fail"),
        Err(error) => error,
    };
    assert!(matches!(
        error,
        AudioRuntimeBuildError::NestedDepthExceeded { .. }
    ));
}

#[test]
fn clip_balance_targets_semantic_front_pair_without_touching_surround_channels() {
    const FRAMES: usize = 3;
    let mut sequence = sequence_with_audio_clip();
    sequence.audio_tracks[0].clips[0].audio_components[0].pan = 1.0;
    let output = sequence.audio_program.outputs[0].id;
    let program = Arc::new(
        compile_audio_program(&sequence, AudioCompileRequest::program(output))
            .expect("semantic program"),
    );

    for (layout, expected) in [
        (AudioChannelLayout::Mono, vec![1.0]),
        (AudioChannelLayout::Stereo, vec![0.0, 1.0]),
        (
            AudioChannelLayout::Surround51Side,
            vec![0.0, 1.0, 1.0, 1.0, 1.0, 1.0],
        ),
        (
            AudioChannelLayout::speakers([
                AudioChannelPosition::FrontLeft,
                AudioChannelPosition::FrontRight,
                AudioChannelPosition::TopCenter,
            ])
            .expect("custom speaker layout"),
            vec![0.0, 1.0, 1.0],
        ),
        (
            AudioChannelLayout::discrete(4).expect("discrete layout"),
            vec![1.0, 1.0, 1.0, 1.0],
        ),
    ] {
        let plan = Arc::new(
            PreparedAudioPlan::prepare(
                Arc::clone(&program),
                AudioRenderContract {
                    sample_rate: 2,
                    channel_layout: layout,
                    max_block_frames: FRAMES,
                    processing_mode: AudioProcessingMode::Offline,
                    processor_session_scratch_budget_bytes:
                        AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
                    public_output_lookahead_budget_frames:
                        AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
                    compensation_delay_scratch_budget_bytes:
                        AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
                },
            )
            .expect("layout-specific plan"),
        );
        let actual = render_audio(
            plan,
            &mut RampSource::default(),
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: FRAMES,
            },
        )
        .expect("rendered layout");
        assert_eq!(actual.len(), FRAMES * expected.len());
        for (frame, actual) in actual.chunks_exact(expected.len()).enumerate() {
            let source_value = frame as f32 + 1.0;
            for (actual, gain) in actual.iter().zip(&expected) {
                assert!(
                    (actual - source_value * gain).abs() <= 1.0e-6,
                    "layout={layout:?}, frame={frame}"
                );
            }
        }
    }
}

struct LateSidechainResolver;
impl AudioProcessorResolver for LateSidechainResolver {
    fn prepare(
        &self,
        request: AudioProcessorPrepareRequest<'_>,
    ) -> Result<Arc<dyn AudioProcessorFactory>, AudioProcessorHostError> {
        match request.definition() {
            mondrian_timeline::AudioProcessorDefinitionRef::Clap { plugin_id, .. }
                if plugin_id == "test.mondrian.weighted_aux" =>
            {
                Ok(Arc::new(WeightedAuxFactory(
                    request.render_contract().channel_layout,
                )))
            }
            _ => TestDelayProcessorResolver {
                latency_frames: 2,
                realtime_capable: true,
                ..Default::default()
            }
            .prepare(request),
        }
    }
}
struct WeightedAuxFactory(AudioChannelLayout);
impl AudioProcessorFactory for WeightedAuxFactory {
    fn execution_contract(&self) -> AudioProcessorExecutionContract {
        AudioProcessorExecutionContract::stateless()
    }
    fn auxiliary_input_contract(&self) -> AudioProcessorAuxiliaryInputContract {
        TestSidechainFactory { layout: self.0 }.auxiliary_input_contract()
    }
    fn create(
        &self,
        _native_child_settlement: Option<&mondrian_core::NativeChildSettlementRegistrar>,
    ) -> Result<Box<dyn AudioProcessor>, AudioProcessorHostError> {
        Ok(Box::new(WeightedAux))
    }
}
struct WeightedAux;
impl AudioProcessor for WeightedAux {
    fn enter_state(&mut self, _: i64) -> Result<(), AudioProcessorHostError> {
        Ok(())
    }
    fn process(
        &mut self,
        _: AudioProcessorProcessContext,
        audio: &mut dyn AudioProcessorAudioIo,
        _: AudioParameterEventBatch<'_>,
    ) -> Result<(), AudioProcessorHostError> {
        let buses = audio.main_and_auxiliary_input("detector").expect("admitted auxiliary bus");
        for (main, detector) in buses.main_interleaved.iter_mut().zip(buses.auxiliary.interleaved) {
            *main += 2.0 * detector;
        }
        Ok(())
    }
}

#[test]
fn late_sidechain_pdc_aligns_main_and_detector_across_modes_partitions_and_seek() {
    assert_late_sidechain_pdc(None, 0, false);
}

#[test]
fn late_sidechain_scope_pdc_preserves_partial_activation_and_seek() {
    for start in [0, 3] {
        for main_delay_count in [0, 1, 2] {
            assert_late_sidechain_pdc(Some(start), main_delay_count, false);
        }
    }
}

#[test]
fn late_sidechain_pdc_aligns_multiple_detector_routes_at_the_same_input() {
    assert_late_sidechain_pdc(None, 0, true);
    for main_delay_count in [0, 1, 2] {
        assert_late_sidechain_pdc(Some(3), main_delay_count, true);
    }
}

fn assert_late_sidechain_pdc(
    scope_start: Option<i64>,
    main_delay_count: usize,
    early_detector: bool,
) {
    struct VaryingSource(std::collections::BTreeMap<AudioComponentEditId, f32>);
    impl AudioPcmSource for VaryingSource {
        fn read_indexed_interleaved(
            &mut self,
            edit: AudioComponentEditId,
            frames: &[i64],
            layout: AudioChannelLayout,
            destination: &mut [f32],
        ) -> Result<(), AudioExecutionError> {
            for (frame, position) in frames.iter().copied().enumerate() {
                destination[frame * layout.channel_count()..(frame + 1) * layout.channel_count()]
                    .fill(if position < 0 {
                        0.0
                    } else {
                        self.0[&edit] * (position as f32 + 1.0)
                    });
            }
            Ok(())
        }
    }
    let mut sequence = Sequence::new("late detector PDC");
    sequence.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let main = sequence.audio_tracks[0].id;
    let detector = sequence.add_audio_track();
    let early = early_detector.then(|| sequence.add_audio_track());
    let mut values = std::collections::BTreeMap::new();
    let mut sources = vec![(main, 0.25), (detector, 0.125)];
    if let Some(track) = early {
        sources.push((track, 0.0625));
    }
    for (track, value) in sources {
        sequence
            .add_media_audio_clip(
                track,
                Clip::new(
                    AssetId::new(),
                    tt(
                        if track == main {
                            scope_start.unwrap_or(0)
                        } else {
                            0
                        },
                        2,
                    ),
                    tt(8, 1),
                )
                .expect("clip"),
                AudioSourceComponentId::primary(),
            )
            .expect("audio source");
        let edit = sequence
            .audio_tracks
            .iter()
            .find(|candidate| candidate.id == track)
            .expect("track")
            .clips[0]
            .audio_components[0]
            .id;
        values.insert(edit, value);
    }
    let bus = mondrian_core::MixBusId::new();
    let mut strip = mondrian_timeline::AudioChannelStrip::default();
    strip.pre_fader.processors.push(AudioProcessorInstance {
        id: mondrian_core::AudioProcessorInstanceId::new(),
        definition: mondrian_timeline::AudioProcessorDefinitionRef::Clap {
            plugin_id: "test.mondrian.delay".into(),
            schema_version: 1,
            audio_port_config: None,
            binary_sha256: None,
        },
        bypassed: false,
        parameters: Default::default(),
        opaque_state: None,
    });
    sequence.audio_program.buses.push(AudioMixBus {
        id: bus,
        name: "delayed detector".into(),
        strip,
    });
    let processor = AudioProcessorInstance {
        id: mondrian_core::AudioProcessorInstanceId::new(),
        definition: mondrian_timeline::AudioProcessorDefinitionRef::Clap {
            plugin_id: "test.mondrian.weighted_aux".into(),
            schema_version: 1,
            audio_port_config: None,
            binary_sha256: None,
        },
        bypassed: false,
        parameters: Default::default(),
        opaque_state: None,
    };
    let processor_id = processor.id;
    if scope_start.is_some() {
        let scope_id =
            sequence.audio_tracks.iter().find(|track| track.id == main).expect("main").clips[0]
                .audio_components[0]
                .processing
                .scope_id;
        let rack = &mut sequence
            .audio_program
            .processing_scopes
            .iter_mut()
            .find(|scope| scope.id == scope_id)
            .expect("Scope")
            .processors
            .processors;
        for _ in 0..main_delay_count {
            let mut delay = sequence.audio_program.buses[0].strip.pre_fader.processors[0].clone();
            delay.id = mondrian_core::AudioProcessorInstanceId::new();
            rack.push(delay);
        }
        rack.push(processor);
    } else {
        sequence
            .audio_program
            .track_channels
            .get_mut(&main)
            .expect("main strip")
            .strip
            .post_fader
            .processors
            .push(processor);
    }
    sequence.audio_program.routes.clear();
    sequence.audio_program.routes.extend([
        AudioRoute::new(
            AudioRouteSource::Track {
                track_id: main,
                port: AudioChannelStripOutputPort::PostMute,
            },
            AudioRouteDestination::Output(sequence.audio_program.outputs[0].id),
        ),
        AudioRoute::new(
            AudioRouteSource::Track {
                track_id: detector,
                port: AudioChannelStripOutputPort::PostMute,
            },
            AudioRouteDestination::Bus(bus),
        ),
    ]);
    sequence.audio_program.sidechain_routes.push(AudioProcessorSidechainRoute::new(
        AudioRouteSource::Bus {
            bus_id: bus,
            port: AudioChannelStripOutputPort::PostMute,
        },
        processor_id,
        "detector",
    ));
    if let Some(track_id) = early {
        sequence.audio_program.sidechain_routes.push(AudioProcessorSidechainRoute::new(
            AudioRouteSource::Track {
                track_id,
                port: AudioChannelStripOutputPort::PostMute,
            },
            processor_id,
            "detector",
        ));
    }
    for mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        for backend in [
            AudioKernelBackend::ScalarReference,
            AudioKernelBackend::RuntimeVectorized,
        ] {
            let compiled = Arc::new(
                compile_audio_program(
                    &sequence,
                    AudioCompileRequest::program(sequence.audio_program.outputs[0].id),
                )
                .expect("causal detector graph"),
            );
            let contract = AudioRenderContract {
                sample_rate: 2,
                channel_layout: AudioChannelLayout::Mono,
                max_block_frames: 8,
                processing_mode: mode,
                processor_session_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
                public_output_lookahead_budget_frames:
                    AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
                compensation_delay_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
            };
            let plan = Arc::new(
                PreparedAudioPlan::prepare_with_processor_resolver(
                    Arc::clone(&compiled),
                    contract,
                    backend,
                    &LateSidechainResolver,
                )
                .expect("align late detector with the processor main input"),
            );
            let compensation_samples = if main_delay_count == 1 { 0 } else { 2 }
                + if early_detector {
                    (2 * main_delay_count).max(2)
                } else {
                    0
                };
            assert_eq!(
                plan.schedule_summary().compensation_delay_samples,
                compensation_samples
            );
            if compensation_samples > 0 {
                let error = PreparedAudioPlan::prepare_with_processor_resolver(
                    Arc::clone(&compiled),
                    AudioRenderContract {
                        compensation_delay_scratch_budget_bytes: compensation_samples * 4 - 1,
                        ..contract
                    },
                    backend,
                    &LateSidechainResolver,
                )
                .expect_err("main or auxiliary compensation must obey the same storage budget");
                assert_eq!(
                    error,
                    AudioCompileError::CompensationScratchBudgetExceeded {
                        required_bytes: compensation_samples * 4,
                        budget_bytes: compensation_samples * 4 - 1,
                    }
                );
            }
            let exact = PreparedAudioPlan::prepare_with_processor_resolver(
                compiled,
                AudioRenderContract {
                    compensation_delay_scratch_budget_bytes: compensation_samples * 4,
                    public_output_lookahead_budget_frames: (2 * main_delay_count).max(2),
                    ..contract
                },
                backend,
                &LateSidechainResolver,
            )
            .expect("exact compensation and lookahead budgets admit the plan");
            AudioRenderSession::new(Arc::new(exact)).expect("realized storage matches preparation");
            assert_eq!(
                plan.public_output_lookahead_frames(),
                (2 * main_delay_count).max(2)
            );
            let mut session = AudioRenderSession::new(plan).expect("bounded compensated session");
            for (epoch, start, partitions) in [
                (1, 0, vec![8]),
                (2, 0, vec![1, 2, 5]),
                (3, 3, vec![3, 1, 4]),
            ] {
                session
                    .enter_state(AudioStateEntry {
                        epoch: AudioContinuityEpoch::new(epoch),
                        start_sample: start,
                    })
                    .expect("fresh seek state");
                let mut source = VaryingSource(values.clone());
                let mut actual = Vec::new();
                let mut position = start;
                for frames in partitions {
                    let mut block = vec![0.0; frames];
                    session
                        .render_into(
                            &mut source,
                            AudioRenderRequest {
                                transport_activity: None,
                                start_sample: position,
                                frames,
                            },
                            &mut block,
                        )
                        .expect("compensated block");
                    actual.extend(block);
                    position += frames as i64;
                }
                let expected = (start..start + 8)
                    .map(|frame| {
                        let clip_start = scope_start.unwrap_or(0);
                        if frame < clip_start {
                            0.0
                        } else {
                            0.25 * ((frame - clip_start) as f32 + 1.0)
                                + (0.25 + if early_detector { 0.125 } else { 0.0 })
                                    * (frame as f32 + 1.0)
                        }
                    })
                    .collect::<Vec<_>>();
                assert_eq!(actual, expected, "{mode:?} {backend:?} epoch{epoch}");
            }
        }
    }
}

#[path = "tests/native_owner.rs"]
mod native_owner_tests;

#[path = "tests/native_pending_ticket.rs"]
mod native_pending_ticket_tests;

#[path = "tests/native_author_handoff.rs"]
mod native_author_handoff_tests;

#[path = "tests/session_storage.rs"]
mod session_storage_tests;

struct NativeReferenceResolver;
struct NativeReferenceFactory;
struct NativeReferenceProcessor {
    value: f64,
}
impl AudioProcessorResolver for NativeReferenceResolver {
    fn prepare(
        &self,
        request: AudioProcessorPrepareRequest<'_>,
    ) -> Result<Arc<dyn AudioProcessorFactory>, AudioProcessorHostError> {
        assert!(
            matches!(request.definition(), mondrian_timeline::AudioProcessorDefinitionRef::Clap { plugin_id, .. } if plugin_id == "test.native.references")
        );
        assert_eq!(request.parameters().len(), 1);
        Ok(Arc::new(NativeReferenceFactory))
    }
}
impl AudioProcessorFactory for NativeReferenceFactory {
    fn execution_contract(&self) -> AudioProcessorExecutionContract {
        AudioProcessorExecutionContract::stateless()
    }
    fn create(
        &self,
        _native_child_settlement: Option<&mondrian_core::NativeChildSettlementRegistrar>,
    ) -> Result<Box<dyn AudioProcessor>, AudioProcessorHostError> {
        Ok(Box::new(NativeReferenceProcessor { value: 0.75 }))
    }
}
impl AudioProcessor for NativeReferenceProcessor {
    fn enter_state(&mut self, _start: i64) -> Result<(), AudioProcessorHostError> {
        Ok(())
    }
    fn process(
        &mut self,
        _context: AudioProcessorProcessContext,
        audio: &mut dyn AudioProcessorAudioIo,
        parameters: AudioParameterEventBatch<'_>,
    ) -> Result<(), AudioProcessorHostError> {
        assert_eq!(
            parameters.parameter_id(0).map(ParameterId::as_str),
            Some("clap.param.1")
        );
        let events = parameters.events(0).expect("stable metadata lane");
        let channels = audio.main_layout().channel_count();
        for (frame, samples) in audio.main_interleaved().chunks_exact_mut(channels).enumerate() {
            for event in events.iter().filter(|event| event.sample_offset as usize == frame) {
                self.value = event.value;
            }
            for sample in samples {
                *sample *= self.value as f32;
            }
        }
        Ok(())
    }
}

fn native_reference_sequence() -> (Sequence, ParameterId) {
    let mut sequence = sequence_with_audio_clip();
    let id = ParameterId::new("clap.param.1").expect("native ID");
    let schema =
        mondrian_core::ParameterSchema::v1(id.clone(), mondrian_core::PropertyValue::Double(0.25));
    let mut parameter = mondrian_timeline::audio::AudioProcessorParameter::from_schema(schema)
        .expect("captured definition");
    parameter.automation = None;
    let mut processor = AudioProcessorInstance {
        id: mondrian_core::AudioProcessorInstanceId::new(),
        definition: mondrian_timeline::AudioProcessorDefinitionRef::Clap {
            plugin_id: "test.native.references".into(),
            schema_version: 1,
            audio_port_config: None,
            binary_sha256: Some([3; 32]),
        },
        bypassed: false,
        parameters: Default::default(),
        opaque_state: None,
    };
    processor.parameters.insert(id.clone(), parameter);
    sequence.audio_program.processing_scopes[0]
        .processors
        .processors
        .push(processor);
    (sequence, id)
}

fn native_reference_plan(sequence: &Sequence, block: usize) -> Arc<PreparedAudioPlan> {
    let compiled = Arc::new(
        compile_audio_program(
            sequence,
            AudioCompileRequest::program(sequence.audio_program.outputs[0].id),
        )
        .expect("sole compiler"),
    );
    Arc::new(
        PreparedAudioPlan::prepare_with_processor_resolver(
            compiled,
            AudioRenderContract {
                sample_rate: 2,
                channel_layout: AudioChannelLayout::Mono,
                max_block_frames: block,
                processing_mode: AudioProcessingMode::Realtime,
                processor_session_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
                public_output_lookahead_budget_frames:
                    AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
                compensation_delay_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
            },
            AudioKernelBackend::ScalarReference,
            &NativeReferenceResolver,
        )
        .expect("actual native-definition preparation"),
    )
}

#[test]
fn native_parameter_references_no_host_events_preserve_native_pcm_across_partitions() {
    let (sequence, id) = native_reference_sequence();
    let plan = native_reference_plan(&sequence, 4);
    assert_eq!(plan.schedule_summary().processor_parameter_lane_count, 1);
    assert_eq!(
        plan.schedule_summary().maximum_parameter_events_per_block,
        0
    );
    let mut session = AudioRenderSession::new(Arc::clone(&plan)).expect("Session");
    let batch = session
        .processor_parameter_events_for_test(
            0,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4,
            },
        )
        .expect("real compiled batch");
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].0, id);
    assert!(batch[0].1.is_empty());
    let mut whole = [0.0; 4];
    session
        .render_into(
            &mut RampSource::default(),
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 4,
            },
            &mut whole,
        )
        .expect("whole PCM");
    assert_eq!(
        whole,
        [0.75, 1.5, 2.25, 3.0],
        "schema default 0.25 must never replace native 0.75"
    );
    let mut session = AudioRenderSession::new(plan).expect("partitioned Session");
    let mut split = [0.0; 4];
    let mut source = RampSource::default();
    for (start, frames) in [(0, 1), (1, 2), (3, 1)] {
        session
            .render_into(
                &mut source,
                AudioRenderRequest {
                    transport_activity: None,
                    start_sample: start,
                    frames,
                },
                &mut split[start as usize..start as usize + frames],
            )
            .expect("partitioned PCM");
    }
    assert_eq!(split, whole);
}

#[test]
fn native_parameter_references_same_contract_none_to_curve_uses_original_owner_time() {
    let (mut sequence, id) = native_reference_sequence();
    sequence.audio_tracks[0].clips[0].audio_components[0].processing.scope_in = tt(5, 1);
    let plan = native_reference_plan(&sequence, 3);
    let component = &sequence.audio_tracks[0].clips[0].audio_components[0];
    let locator = mondrian_core::NativeAudioEditorLocator {
        sequence: sequence.id,
        instance: sequence.audio_program.processing_scopes[0].processors.processors[0].id,
        owner: mondrian_core::NativeAudioEditorOccurrenceOwner::Contribution {
            edit_id: component.id,
            scope_id: component.processing.scope_id,
        },
        insertion: mondrian_core::NativeAudioEditorInsertion::Scope,
    };
    let mut curve = ExactAutomationCurve::new(id, 0.1).expect("host deliberately rebinds");
    curve
        .set_keyframe(ExactAutomationKeyframe::linear(tt(5, 1), 0.1))
        .expect("first key");
    curve
        .set_keyframe(ExactAutomationKeyframe::linear(tt(6, 1), 0.9))
        .expect("last key");
    sequence.audio_program.processing_scopes[0].processors.processors[0]
        .set_parameter_automation(curve)
        .expect("canonical rebind");
    let compiled = Arc::new(
        compile_audio_program(
            &sequence,
            AudioCompileRequest::program(sequence.audio_program.outputs[0].id),
        )
        .expect("same canonical compiler"),
    );
    let next = Arc::new(
        plan.prepare_native_author_parameters(compiled, locator)
            .expect("same-contract immutable handoff"),
    );
    let mut session = AudioRenderSession::new(next).expect("prepared Session");
    let lanes = session
        .processor_parameter_events_for_test(
            0,
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: 3,
            },
        )
        .expect("original Scope clock");
    assert_eq!(
        lanes[0].1.iter().map(|event| event.value).collect::<Vec<_>>(),
        vec![0.1, 0.5, 0.9]
    );
}

#[test]
fn compiled_music_reference_changes_semantic_identity_without_author_revision_change() {
    let mut sequence = sequence_with_audio_clip();
    let request = AudioCompileRequest::program(sequence.audio_program.outputs[0].id);
    let before = compile_audio_program(&sequence, request.clone()).unwrap();
    let closure = compile_full_audio_dependency_closure(&sequence, &[], request.clone()).unwrap();
    let identity = (sequence.id, sequence.revision);
    let mut previous = before.clone();
    let mut previous_closure = closure.clone();
    for zero in [-19, 23] {
        sequence.audio_program.set_constant_musical_time_reference(Some(
            mondrian_core::MusicalTimeReference::new(tt(zero, 7), tt(3, 4)).unwrap(),
        ));
        let next = compile_audio_program(&sequence, request.clone()).unwrap();
        assert_eq!((sequence.id, sequence.revision), identity);
        assert_ne!(next, before);
        assert_ne!(next, previous);
        assert_eq!(
            next.musical_time_reference(),
            sequence.audio_program.musical_time_reference()
        );
        let next_closure =
            compile_full_audio_dependency_closure(&sequence, &[], request.clone()).unwrap();
        assert_ne!(next_closure, closure);
        assert_ne!(next_closure, previous_closure);
        previous = next;
        previous_closure = next_closure;
    }
}

#[test]
fn off_range_nested_music_does_not_enter_selected_dependency_closure() {
    let mut root = sequence_with_audio_clip();
    let mut child = sequence_with_audio_clip();
    child.audio_program.set_constant_musical_time_reference(Some(
        mondrian_core::MusicalTimeReference::new(tt(-1, 1), tt(3, 4)).unwrap(),
    ));
    root.add_nested_audio_clip(
        root.audio_tracks[0].id,
        Clip::new_nested_sequence(child.id, tt(8, 1), tt(2, 1), None).unwrap(),
        child.audio_program.outputs[0].id,
    )
    .unwrap();
    let range = TimelineTimeRange::new(tt(0, 1), tt(1, 1)).unwrap();
    let closure =
        compile_audio_dependency_closure(&root, std::slice::from_ref(&child), None, range).unwrap();
    assert!(closure.sequence_ids().contains(&root.id));
    assert!(!closure.sequence_ids().contains(&child.id));
    assert_eq!(closure.root_program().musical_time_reference(), None);
}

#[test]
fn prepared_closure_rejects_stale_root_and_descendant_music_before_media_binding() {
    let music =
        |zero| Some(mondrian_core::MusicalTimeReference::new(tt(zero, 7), tt(3, 4)).unwrap());
    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 4,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes: 1024 * 1024,
        public_output_lookahead_budget_frames: 1024,
        compensation_delay_scratch_budget_bytes: 1024 * 1024,
    };
    for descendant in [false, true] {
        for (old, next) in [(None, music(-2)), (music(-2), None), (music(-2), music(3))] {
            let mut root = sequence_with_audio_clip();
            let mut child = sequence_with_audio_clip();
            root.add_nested_audio_clip(
                root.audio_tracks[0].id,
                Clip::new_nested_sequence(child.id, tt(0, 1), tt(2, 1), None).unwrap(),
                child.audio_program.outputs[0].id,
            )
            .unwrap();
            if descendant {
                child.audio_program.set_constant_musical_time_reference(old);
            } else {
                root.audio_program.set_constant_musical_time_reference(old);
            }
            let range = TimelineTimeRange::new(tt(0, 1), tt(2, 1)).unwrap();
            let closure =
                compile_audio_dependency_closure(&root, &[child.clone()], None, range).unwrap();
            if descendant {
                child.audio_program.set_constant_musical_time_reference(next);
            } else {
                root.audio_program.set_constant_musical_time_reference(next);
            }
            let media = RecordingResolver::default();
            let expected = if descendant { child.id } else { root.id };
            let error =
                AudioProgramRuntime::build_from_precompiled_closure_for_range_with_resource_grant(
                    &root,
                    &[child],
                    &media,
                    contract,
                    None,
                    range,
                    &closure,
                    AudioRuntimeResourceGrant::new(usize::MAX, usize::MAX, usize::MAX),
                );
            assert!(
                matches!(error, Err(AudioRuntimeBuildError::Dependency(AudioDependencyError::MusicalReferenceChanged(id))) if id==expected)
            );
            assert!(media.resolved_assets.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn selected_vst3_music_reaches_sole_prepare_with_exact_reference_and_no_note() {
    use mondrian_core::{AudioNoteId, AudioNoteLaneId, AuthoringList, MusicalTimeReference};
    use mondrian_timeline::audio::{AudioNote, AudioNoteLane, AudioNoteTarget};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ObservingResolver {
        calls: AtomicUsize,
        occurrence: AudioProcessorOccurrence,
        definition: mondrian_timeline::AudioProcessorDefinitionRef,
        reference: Option<MusicalTimeReference>,
        render: AudioRenderContract,
    }
    impl AudioProcessorResolver for ObservingResolver {
        fn prepare(
            &self,
            request: AudioProcessorPrepareRequest<'_>,
        ) -> Result<Arc<dyn AudioProcessorFactory>, AudioProcessorHostError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(request.occurrence(), self.occurrence);
            assert_eq!(request.definition(), &self.definition);
            assert_eq!(request.musical_time_reference(), self.reference);
            assert_eq!(request.render_contract(), self.render);
            assert!(request.parameters().is_empty());
            assert_eq!(request.opaque_state(), None);
            assert!(
                !request.note_input_requested(),
                "an empty author lane does not request Note admission"
            );
            // This existing pure test owner verifies preparation forwarding.
            // Actual VST3 DSP/music consumption has separate Product gates.
            Ok(Arc::new(TestDelayProcessorFactory {
                contract: AudioProcessorExecutionContract::stateless(),
                delay_samples: 0,
                fail_first_state_entry: false,
                panic_on_state_entry: false,
                panic_on_process: false,
            }))
        }
    }
    let contract = AudioRenderContract {
        sample_rate: 2,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: 4,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes: 1024 * 1024,
        public_output_lookahead_budget_frames: 1024,
        compensation_delay_scratch_budget_bytes: 1024 * 1024,
    };
    for reference in [
        None,
        Some(MusicalTimeReference::new(tt(-9, 7), tt(3, 4)).unwrap()),
    ] {
        let mut sequence = sequence_with_audio_clip();
        sequence.audio_program.set_constant_musical_time_reference(reference);
        let track_id = sequence.audio_tracks[0].id;
        let processor = AudioProcessorInstance {
            id: mondrian_core::AudioProcessorInstanceId::new(),
            definition: mondrian_timeline::AudioProcessorDefinitionRef::Vst3 {
                class_id: "test-musical-effect-forwarding".into(),
                vendor: None,
                schema_version: 1,
                binary_sha256: Some([7; 32]),
            },
            bypassed: false,
            parameters: Default::default(),
            opaque_state: None,
        };
        let occurrence = AudioProcessorOccurrence {
            instance_id: processor.id,
            owner: AudioProcessorOccurrenceOwner::Track(track_id),
            insertion: AudioProcessorInsertionPoint::PreFader,
        };
        let definition = processor.definition.clone();
        sequence
            .audio_program
            .track_channels
            .get_mut(&track_id)
            .unwrap()
            .strip
            .pre_fader
            .processors
            .push(processor);
        sequence.audio_program.note_lanes.push(AudioNoteLane {
            schema_version: 1,
            id: AudioNoteLaneId::new(),
            target: AudioNoteTarget {
                track_id,
                processor_id: occurrence.instance_id,
                input_port_key: "test.empty-note-input".into(),
            },
            notes: AuthoringList::default(),
        });
        let resolver = || ObservingResolver {
            calls: AtomicUsize::new(0),
            occurrence,
            definition: definition.clone(),
            reference,
            render: contract,
        };
        let compiled = Arc::new(
            compile_audio_program(
                &sequence,
                AudioCompileRequest::program(sequence.audio_program.outputs[0].id),
            )
            .unwrap(),
        );
        assert_eq!(sequence.audio_program.note_lanes.len(), 1);
        assert!(sequence.audio_program.note_lanes[0].notes.is_empty());
        // The sole compiler materializes only nonempty selected Note lanes.
        assert!(compiled.note_lanes.is_empty());
        let range = TimelineTimeRange::new(tt(0, 1), tt(1, 1)).unwrap();
        let closure = compile_audio_dependency_closure(&sequence, &[], None, range).unwrap();
        // Each public preparation entry has a fresh observer, so exactly one
        // complete request must be forwarded independently for None and Some.
        for entry in 0..3 {
            let factory = resolver();
            let media = RecordingResolver::default();
            match entry {
                0 => assert!(PreparedAudioPlan::prepare_with_processor_resolver(
                    Arc::clone(&compiled), contract, AudioKernelBackend::ScalarReference, &factory,
                ).is_ok()),
                1 => assert!(AudioProgramRuntime::build_with_processor_resolver(
                    &sequence, &[], &media, &factory, contract, None,
                ).is_ok()),
                2 => assert!(AudioProgramRuntime::build_from_precompiled_closure_for_range_with_processor_resolver_and_resource_grant(
                    &sequence, &[], &media, &factory, contract, None, range, &closure,
                    AudioRuntimeResourceGrant::new(usize::MAX, usize::MAX, usize::MAX),
                ).is_ok()),
                _ => unreachable!(),
            }
            assert_eq!(factory.calls.load(Ordering::SeqCst), 1);
            assert_eq!(
                media.resolved_assets.lock().unwrap().len(),
                usize::from(entry != 0)
            );
        }

        sequence.audio_program.note_lanes[0].notes.push(AudioNote {
            id: AudioNoteId::new(),
            start: tt(0, 1),
            end: tt(1, 1),
            channel: 0,
            key: 60,
            on_velocity: 0.5,
            off_velocity: 0.5,
            initial_pressure: None,
            pressure_points: None,
            initial_tuning: None,
            parameter_modulations: None,
            tuning_points: None,
        });
        let nonempty = Arc::new(
            compile_audio_program(
                &sequence,
                AudioCompileRequest::program(sequence.audio_program.outputs[0].id),
            )
            .unwrap(),
        );
        let factory = resolver();
        assert_eq!(
            PreparedAudioPlan::prepare_with_processor_resolver(
                nonempty,
                contract,
                AudioKernelBackend::ScalarReference,
                &factory,
            )
            .unwrap_err(),
            AudioCompileError::NoteExecutionNotSupported {
                lane_id: sequence.audio_program.note_lanes[0].id,
                processor_id: occurrence.instance_id,
            }
        );
        assert_eq!(factory.calls.load(Ordering::SeqCst), 0);
        sequence.audio_program.note_lanes[0].notes.clear();

        sequence
            .audio_program
            .track_channels
            .get_mut(&track_id)
            .unwrap()
            .strip
            .pre_fader
            .processors[0]
            .bypassed = true;
        let factory = resolver();
        let media = RecordingResolver::default();
        assert!(
            AudioProgramRuntime::build_with_processor_resolver(
                &sequence,
                &[],
                &media,
                &factory,
                contract,
                None,
            )
            .is_ok(),
            "bypassed VST is not a selected processor"
        );
        assert_eq!(factory.calls.load(Ordering::SeqCst), 0);
        assert_eq!(media.resolved_assets.lock().unwrap().len(), 1);

        let other_track = sequence.add_audio_track();
        let mut unselected =
            sequence.audio_program.track_channels[&track_id].strip.pre_fader.processors[0].clone();
        unselected.id = mondrian_core::AudioProcessorInstanceId::new();
        unselected.bypassed = false;
        sequence
            .audio_program
            .track_channels
            .get_mut(&other_track)
            .unwrap()
            .strip
            .pre_fader
            .processors
            .push(unselected);
        sequence.audio_program.routes.retain(|route| {
            !matches!(route.source, AudioRouteSource::Track { track_id, .. } if track_id == other_track)
        });
        let factory = resolver();
        let media = RecordingResolver::default();
        assert!(
            AudioProgramRuntime::build_with_processor_resolver(
                &sequence,
                &[],
                &media,
                &factory,
                contract,
                None,
            )
            .is_ok(),
            "unrouted VST is not a selected processor"
        );
        assert_eq!(factory.calls.load(Ordering::SeqCst), 0);
        assert_eq!(media.resolved_assets.lock().unwrap().len(), 1);
    }
}

// Owned shared-host controls. These exercise the canonical Runtime and Source;
// their native-object observation is a test model, not an SDK/IPC qualification.
mod vst3_note_entry_controls {
    use super::*;
    use mondrian_core::{
        AudioNoteId, AudioNoteLaneId, AudioProcessorInstanceId, AuthoringList, MusicalTimeReference,
    };
    use mondrian_timeline::audio::{
        AudioNote, AudioNoteLane, AudioNoteTarget, AudioProcessorDefinitionRef,
    };
    use std::num::{NonZeroU32, NonZeroU64};

    const KEY: &str = "vst3.note-input.0";

    #[derive(Debug, Clone, PartialEq)]
    enum Call {
        Enter(i64),
        Bind,
        Poll,
        Process(i64),
    }
    #[derive(Debug, Clone, Default, PartialEq)]
    struct Probe {
        prepares: usize,
        creates: usize,
        requests: Vec<bool>,
        calls: Vec<Call>,
        events: Vec<AudioNoteEvent>,
    }
    struct Resolver {
        probe: Arc<Mutex<Probe>>,
        fail_entry: bool,
        fail_entry_at: Option<AudioProcessorInstanceId>,
        upstream_latency: usize,
        note_records: usize,
    }
    struct Factory {
        probe: Arc<Mutex<Probe>>,
        serial: u64,
        notes: bool,
        parameters: usize,
        fail_entry: bool,
        latency: usize,
        note_records: usize,
    }
    struct Processor {
        probe: Arc<Mutex<Probe>>,
        serial: u64,
        parameters: usize,
        fail_entry: bool,
    }
    fn object(serial: u64) -> NativeAudioObjectObservation {
        NativeAudioObjectObservation::new(
            NonZeroU32::new(std::process::id()).unwrap(),
            NonZeroU64::new(serial).unwrap(),
        )
    }
    fn note_contract(note_records: usize) -> AudioProcessorNoteInputContract {
        AudioProcessorNoteInputContract {
            ports: vec![AudioProcessorNoteInputPort {
                completion: AudioNoteCompletionPolicy::SuccessfulOffBlock,
                supports_pressure: false,
                supports_choke: false,
                channel_input: crate::AudioChannelInput::Unsupported,
                tuning_channels: 0,
                channel_count: 16,
                port_key: KEY.to_owned(),
                native_id: 0,
                native_index: 0,
            }],
            limits: AudioNoteExecutionLimits {
                input_events: 2,
                output_ends: 0,
                retained_records: note_records,
                live_voices: 0,
            },
        }
    }
    impl AudioProcessorResolver for Resolver {
        fn prepare(
            &self,
            request: AudioProcessorPrepareRequest<'_>,
        ) -> Result<Arc<dyn AudioProcessorFactory>, AudioProcessorHostError> {
            let serial = {
                let mut probe = self.probe.lock().unwrap();
                probe.prepares += 1;
                probe.requests.push(request.note_input_requested());
                probe.prepares as u64
            };
            Ok(Arc::new(Factory {
                probe: Arc::clone(&self.probe),
                serial,
                notes: request.note_input_requested(),
                latency: if request.note_input_requested() {
                    0
                } else {
                    self.upstream_latency
                },
                parameters: request.parameters().len(),
                note_records: self.note_records,
                fail_entry: self.fail_entry
                    || self.fail_entry_at == Some(request.occurrence().instance_id),
            }))
        }
    }
    impl AudioProcessorFactory for Factory {
        fn execution_contract(&self) -> AudioProcessorExecutionContract {
            AudioProcessorExecutionContract::new(
                self.latency,
                AudioProcessorTail::None,
                true,
                false,
                true,
                0,
            )
            .unwrap()
        }
        fn note_input_contract(&self) -> AudioProcessorNoteInputContract {
            if self.notes {
                note_contract(self.note_records)
            } else {
                Default::default()
            }
        }
        fn visit_host_owned_storage<'a>(
            &'a self,
            visitor: &mut dyn FnMut(
                AudioProcessorFactoryStorageBorrow<'a>,
            ) -> Result<(), AudioProcessorFactoryStorageError>,
        ) -> Result<(), AudioProcessorFactoryStorageError> {
            visitor(AudioProcessorFactoryStorageBorrow::arc_payload(&self.probe))
        }
        fn create(
            &self,
            _native_child_settlement: Option<&mondrian_core::NativeChildSettlementRegistrar>,
        ) -> Result<Box<dyn AudioProcessor>, AudioProcessorHostError> {
            self.probe.lock().unwrap().creates += 1;
            Ok(Box::new(Processor {
                probe: Arc::clone(&self.probe),
                serial: self.serial,
                parameters: self.parameters,
                fail_entry: self.fail_entry,
            }))
        }
    }
    impl AudioProcessor for Processor {
        fn native_observations_supported(&self) -> bool {
            true
        }
        fn native_audio_object_observation(
            &mut self,
        ) -> Result<Option<NativeAudioObjectObservation>, AudioProcessorHostError> {
            Ok(Some(object(self.serial)))
        }
        fn poll_native_observations(
            &mut self,
            _: NativeAudioObservationConsumption,
        ) -> Result<NativeAudioObservations, AudioProcessorHostError> {
            self.probe.lock().unwrap().calls.push(Call::Poll);
            Ok(NativeAudioObservations {
                object: Some(object(self.serial)),
                ..Default::default()
            })
        }
        fn bind_native_audio_object(
            &mut self,
            request: NativeAudioObjectBindRequest,
        ) -> Result<NativeAudioObjectBindOutcome, AudioProcessorHostError> {
            self.probe.lock().unwrap().calls.push(Call::Bind);
            Ok(NativeAudioObjectBindOutcome::Bound(
                NativeAudioObjectBindReceipt::acknowledge(request, object(self.serial)).unwrap(),
            ))
        }
        fn prepare_native_author_state_entry(
            &mut self,
            _: NativeAudioAuthorStateEntryRequest<'_>,
        ) -> Result<NativeAudioAuthorStateEntryOutcome, AudioProcessorHostError> {
            panic!("initial canonical entry must not request native state replacement")
        }
        fn enter_state(&mut self, sample: i64) -> Result<(), AudioProcessorHostError> {
            self.probe.lock().unwrap().calls.push(Call::Enter(sample));
            if self.fail_entry {
                return Err(AudioProcessorHostError::StateEntry(
                    "owned initial entry failure".into(),
                ));
            }
            Ok(())
        }
        fn process(
            &mut self,
            context: AudioProcessorProcessContext,
            audio: &mut dyn AudioProcessorAudioIo,
            parameters: AudioParameterEventBatch<'_>,
        ) -> Result<(), AudioProcessorHostError> {
            assert_eq!(parameters.lane_count(), self.parameters);
            let mut probe = self.probe.lock().unwrap();
            probe.calls.push(Call::Process(context.request().start_sample));
            probe
                .events
                .extend(audio.performance_events().iter().map(|event| event.note().unwrap()));
            for (frame, sample) in audio.main_interleaved().iter_mut().enumerate() {
                *sample = (context.request().start_sample + frame as i64 + 1) as f32;
            }
            Ok(())
        }
    }
    fn contract() -> AudioRenderContract {
        AudioRenderContract {
            sample_rate: 8,
            channel_layout: AudioChannelLayout::Mono,
            max_block_frames: 1,
            processing_mode: AudioProcessingMode::Offline,
            processor_session_scratch_budget_bytes: 1024 * 1024,
            public_output_lookahead_budget_frames: 1024,
            compensation_delay_scratch_budget_bytes: 1024 * 1024,
        }
    }
    fn append_target(sequence: &mut Sequence, vst: bool) -> AudioProcessorInstanceId {
        let track = sequence.audio_tracks[0].id;
        let id = AudioProcessorInstanceId::new();
        let definition = if vst {
            AudioProcessorDefinitionRef::Vst3 {
                class_id: "owned.vst3.note-entry".into(),
                vendor: None,
                schema_version: 1,
                binary_sha256: Some([7; 32]),
            }
        } else {
            AudioProcessorDefinitionRef::Clap {
                plugin_id: "owned.clap.note-entry".into(),
                schema_version: 1,
                audio_port_config: None,
                binary_sha256: Some([8; 32]),
            }
        };
        sequence
            .audio_program
            .track_channels
            .get_mut(&track)
            .unwrap()
            .strip
            .pre_fader
            .processors
            .push(AudioProcessorInstance {
                id,
                definition,
                bypassed: false,
                parameters: Default::default(),
                opaque_state: None,
            });
        sequence.audio_program.note_lanes.push(AudioNoteLane {
            schema_version: 1,
            id: AudioNoteLaneId::new(),
            target: AudioNoteTarget {
                track_id: track,
                processor_id: id,
                input_port_key: KEY.into(),
            },
            notes: AuthoringList::from(
                vec![(0, 2), (3, 4)]
                    .into_iter()
                    .map(|(start, end)| AudioNote {
                        id: AudioNoteId::new(),
                        start: tt(start, 8),
                        end: tt(end, 8),
                        channel: 15,
                        key: 60,
                        on_velocity: 0.5,
                        off_velocity: 0.25,
                        initial_pressure: None,
                        pressure_points: None,
                        initial_tuning: None,
                        parameter_modulations: None,
                        tuning_points: None,
                    })
                    .collect::<Vec<_>>(),
            ),
        });
        id
    }
    fn sequence() -> Sequence {
        let mut sequence = Sequence::new("owned VST3 canonical entry");
        sequence.settings.audio_channel_layout = AudioChannelLayout::Mono;
        sequence.audio_program.set_constant_musical_time_reference(Some(
            MusicalTimeReference::new(tt(-3, 8), tt(1, 2)).unwrap(),
        ));
        append_target(&mut sequence, true);
        sequence
    }
    fn build(
        sequence: &Sequence,
        probe: &Arc<Mutex<Probe>>,
        fail_entry: bool,
    ) -> Result<AudioProgramRuntime, AudioRuntimeBuildError> {
        AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
            sequence,
            &[],
            &RecordingResolver::default(),
            &Resolver {
                probe: Arc::clone(probe),
                fail_entry,
                fail_entry_at: None,
                upstream_latency: 0,
                note_records: 1,
            },
            contract(),
            None,
            AudioRuntimeResourceGrant::new(1, 64 * 1024 * 1024, 64 * 1024 * 1024),
        )
    }
    fn entry(epoch: u64, start_sample: i64) -> AudioStateEntry {
        AudioStateEntry {
            epoch: AudioContinuityEpoch::new(epoch),
            start_sample,
        }
    }
    #[derive(Debug, Default, PartialEq, Eq)]
    struct Cursors {
        sessions: Vec<AudioSessionCursorEvidence>,
        processors: Vec<AudioProcessorCursorEvidence>,
    }
    impl AudioContinuityEvidenceVisitor for Cursors {
        fn session(
            &mut self,
            evidence: AudioSessionCursorEvidence,
        ) -> Result<(), AudioExecutionError> {
            self.sessions.push(evidence);
            Ok(())
        }
        fn processor(
            &mut self,
            evidence: AudioProcessorCursorEvidence,
        ) -> Result<(), AudioExecutionError> {
            self.processors.push(evidence);
            Ok(())
        }
    }
    fn cursors(runtime: &AudioProgramRuntime) -> Cursors {
        let mut result = Cursors::default();
        runtime.visit_continuity_evidence(&mut result).unwrap();
        result
    }
    fn install(
        runtime: &mut AudioProgramRuntime,
    ) -> (
        mondrian_core::AudioOwnerInstallationSource,
        mondrian_core::AudioOwnerInstallationClaim,
    ) {
        let source = mondrian_core::AudioOwnerInstallationSource::new();
        let (registration, verifier) = source.register().unwrap();
        runtime.bind_native_owner_installation(verifier).unwrap();
        let claim = source
            .begin_commit(source.reserve_install(&registration, None).unwrap())
            .unwrap()
            .commit()
            .unwrap();
        runtime
            .install_native_owner_bindings(&claim, &ExecutionCancellationToken::new())
            .unwrap();
        (source, claim)
    }

    #[test]
    fn vst3_note_none_and_mixed_targets_refuse_before_media_or_factory() {
        for mixed in [false, true] {
            let mut sequence = sequence_with_audio_clip();
            let id = append_target(&mut sequence, true);
            let lane = sequence.audio_program.note_lanes[0].id;
            if mixed {
                append_target(&mut sequence, false);
            }
            let probe = Arc::new(Mutex::new(Probe::default()));
            let resolver = Resolver {
                probe: Arc::clone(&probe),
                fail_entry: false,
                fail_entry_at: None,
                upstream_latency: 0,
                note_records: 1,
            };
            let media = RecordingResolver::default();
            let result = AudioProgramRuntime::build_with_processor_resolver(
                &sequence,
                &[],
                &media,
                &resolver,
                contract(),
                None,
            );
            assert!(matches!(result,
                Err(AudioRuntimeBuildError::Compile(AudioCompileError::NoteExecutionNotSupported {
                    lane_id, processor_id,
                })) if lane_id == lane && processor_id == id));
            assert!(media.resolved_assets.lock().unwrap().is_empty());
            assert_eq!(*probe.lock().unwrap(), Probe::default());
        }
    }

    #[test]
    fn vst3_note_scope_keeps_empty_untargeted_clap_none_and_direct_plan_boundaries() {
        // Some enables Runtime preparation only; direct plans still reject all
        // selected nonempty Notes before resolving any factory.
        let sequence = sequence();
        let compiled = Arc::new(
            compile_audio_program(
                &sequence,
                AudioCompileRequest::program(sequence.audio_program.outputs[0].id),
            )
            .unwrap(),
        );
        let probe = Arc::new(Mutex::new(Probe::default()));
        let error = PreparedAudioPlan::prepare_with_processor_resolver(
            compiled,
            contract(),
            AudioKernelBackend::ScalarReference,
            &Resolver {
                probe: Arc::clone(&probe),
                fail_entry: false,
                fail_entry_at: None,
                upstream_latency: 0,
                note_records: 1,
            },
        )
        .err()
        .unwrap();
        assert_eq!(
            error,
            AudioCompileError::NoteExecutionNotSupported {
                lane_id: sequence.audio_program.note_lanes[0].id,
                processor_id: sequence.audio_program.note_lanes[0].target.processor_id,
            }
        );
        assert_eq!(*probe.lock().unwrap(), Probe::default());

        for control in 0..4 {
            let mut sequence = sequence_with_audio_clip();
            append_target(&mut sequence, control < 2);
            if control == 0 {
                sequence.audio_program.note_lanes[0].notes.clear();
            } else if control == 1 {
                sequence
                    .audio_program
                    .track_channels
                    .get_mut(&sequence.audio_tracks[0].id)
                    .unwrap()
                    .strip
                    .pre_fader
                    .processors[0]
                    .bypassed = true;
            }
            if control == 3 {
                // A VST in the same selected rack is not a Note owner merely
                // because another processor is targeted by a nonempty lane.
                append_target(&mut sequence, true);
                sequence.audio_program.note_lanes.pop().unwrap();
            }
            let probe = Arc::new(Mutex::new(Probe::default()));
            let runtime = build(&sequence, &probe, false).unwrap();
            {
                let calls = probe.lock().unwrap();
                let expected = if control == 3 {
                    2
                } else {
                    usize::from(control != 1)
                };
                assert_eq!((calls.prepares, calls.creates), (expected, expected));
                assert_eq!(
                    calls.requests.iter().filter(|&&requested| requested).count(),
                    usize::from(control >= 2)
                );
                if control == 3 {
                    assert_eq!(
                        calls.requests.iter().filter(|&&requested| !requested).count(),
                        1
                    );
                }
            }
            drop(runtime);
        }
    }

    #[test]
    fn frozen_root_note_windows_match_direct_events_pcm_and_completed_accounting() {
        for vst3 in [false, true] {
            let mut sequence = Sequence::new("frozen root Note entry");
            sequence.settings.audio_channel_layout = contract().channel_layout;
            sequence.audio_program.set_constant_musical_time_reference(Some(
                MusicalTimeReference::new(tt(-3, 8), tt(1, 2)).unwrap(),
            ));
            append_target(&mut sequence, vst3);
            for start in [-1, 1] {
                let range = TimelineTimeRange::new(tt(start, 8), tt(5, 8)).unwrap();
                let closure =
                    compile_audio_dependency_closure(&sequence, &[], None, range).unwrap();
                let original = Arc::clone(closure.root_program());
                let direct_probe = Arc::new(Mutex::new(Probe::default()));
                let cached_probe = Arc::new(Mutex::new(Probe::default()));
                let direct = build(&sequence, &direct_probe, false).unwrap();
                let footprint = direct.resource_footprint();
                let (cached, requests, owners) = crate::compiler::observe_note_materialization(
                    || {
                        AudioProgramRuntime::build_from_precompiled_closure_for_range_with_processor_resolver_and_resource_grant(
                        &sequence, &[], &RecordingResolver::default(), &Resolver {
                            probe: Arc::clone(&cached_probe), fail_entry: false,
                            fail_entry_at: None, upstream_latency: 0,
                            note_records: 1,
                        }, contract(), None, range, &closure,
                        AudioRuntimeResourceGrant::new(1, 64 * 1024 * 1024, 64 * 1024 * 1024),
                    ).unwrap()
                    },
                );
                assert_eq!(
                    (requests, owners),
                    (0, 0),
                    "frozen Notes must not be recompiled"
                );
                assert!(Arc::ptr_eq(closure.root_program(), &original));
                assert_eq!(
                    cached.resource_footprint(),
                    footprint,
                    "one completed Session charge must replace the prospective charge"
                );
                assert_eq!(footprint.runtime_occurrences, 1);
                let render = |mut runtime: AudioProgramRuntime| {
                    let (_source, _claim) = install(&mut runtime);
                    runtime.enter_state(entry(1, start)).unwrap();
                    let mut result = Vec::new();
                    for sample in start..5 {
                        let mut pcm = [f32::NAN];
                        runtime
                            .render_into(
                                AudioRenderRequest {
                                    transport_activity: None,
                                    start_sample: sample,
                                    frames: 1,
                                },
                                &mut pcm,
                            )
                            .unwrap();
                        assert!(pcm[0].is_finite());
                        result.push(pcm[0]);
                    }
                    result
                };
                let reference = render(direct);
                let actual = render(cached);
                assert_eq!(actual, reference);
                assert!(actual.iter().any(|sample| *sample != 0.0));
                let direct = direct_probe.lock().unwrap();
                let cached = cached_probe.lock().unwrap();
                assert_eq!(cached.events, direct.events);
                assert_eq!(cached.events.len(), 4);
                assert_eq!((cached.prepares, cached.creates), (1, 1));
                assert_eq!(cached.calls, direct.calls);
                assert_eq!(
                    cached.events[0].payload.edge_kind().unwrap(),
                    AudioNoteEventKind::On
                );
                assert_eq!(
                    cached.events[1].payload.edge_kind().unwrap(),
                    AudioNoteEventKind::Off
                );
                assert_eq!(
                    cached.events[0].native_note_id,
                    cached.events[1].native_note_id
                );
                assert_ne!(
                    cached.events[0].native_note_id,
                    cached.events[2].native_note_id
                );
                assert_eq!(cached.events[0].sample_offset, 0);
            }
        }
    }

    #[test]
    fn vst3_note_first_nonzero_entry_chases_only_the_known_cold_batch() {
        let sequence = sequence();
        let probe = Arc::new(Mutex::new(Probe::default()));
        let mut runtime = build(&sequence, &probe, false).unwrap();
        let (source, claim) = install(&mut runtime);
        // Capacity is one retained record. Held0..2 fits; the later On3 is
        // not prematurely charged to an entry with no render window yet.
        runtime.enter_state(entry(1, 1)).unwrap();
        assert!(
            probe.lock().unwrap().events.is_empty(),
            "no ID/delivery at entry"
        );
        for start in 1..5 {
            let mut pcm = [91.0];
            runtime
                .render_into(
                    AudioRenderRequest {
                        transport_activity: None,
                        start_sample: start,
                        frames: 1,
                    },
                    &mut pcm,
                )
                .unwrap();
            assert_eq!(pcm, [(start + 1) as f32]);
        }
        let events = probe.lock().unwrap().events.clone();
        assert_eq!(events.len(), 4);
        for (event, (kind, id, velocity)) in events.iter().zip([
            (AudioNoteEventKind::On, 0, 0.5_f64),
            (AudioNoteEventKind::Off, 0, 0.25),
            (AudioNoteEventKind::On, 1, 0.5),
            (AudioNoteEventKind::Off, 1, 0.25),
        ]) {
            assert_eq!(
                (
                    event.sample_offset,
                    event.payload.edge_kind().unwrap(),
                    event.native_note_id
                ),
                (0, kind, id)
            );
            assert_eq!((event.channel, event.key, event.port_index), (15, 60, 0));
            assert_eq!(event.payload.value().to_bits(), velocity.to_bits());
        }
        assert_eq!(
            source.current_claim().unwrap().unwrap().generation(),
            claim.generation()
        );
    }

    #[test]
    fn compensated_note_seam_is_preflighted_before_processing_the_first_sample() {
        use mondrian_core::{AudioSampleLoop, AudioSampleRate};

        let mut sequence = sequence();
        let lane = &mut sequence.audio_program.note_lanes[0];
        lane.notes = AuthoringList::from(vec![AudioNote {
            id: AudioNoteId::new(),
            start: tt(0, 8),
            end: tt(6, 8),
            channel: 15,
            key: 60,
            on_velocity: 0.5,
            off_velocity: 0.25,
            initial_pressure: None,
            pressure_points: None,
            initial_tuning: None,
            parameter_modulations: None,
            tuning_points: None,
        }]);
        let track = lane.target.track_id;
        let rack = &mut sequence
            .audio_program
            .track_channels
            .get_mut(&track)
            .unwrap()
            .strip
            .pre_fader
            .processors;
        let mut upstream = rack[0].clone();
        upstream.id = AudioProcessorInstanceId::new();
        rack.insert(0, upstream);
        let contract = AudioRenderContract { max_block_frames: 6, ..contract() };
        let range = AudioSampleLoop::from_timeline(
            TimelineTimeRange::new(tt(1, 8), tt(3, 8)).unwrap(),
            AudioSampleRate::new(contract.sample_rate).unwrap(),
        )
        .unwrap();

        for note_records in [1, 2] {
            let probe = Arc::new(Mutex::new(Probe::default()));
            let mut runtime =
                AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
                    &sequence,
                    &[],
                    &RecordingResolver::default(),
                    &Resolver {
                        probe: Arc::clone(&probe),
                        fail_entry: false,
                        fail_entry_at: None,
                        upstream_latency: 2,
                        note_records,
                    },
                    contract,
                    None,
                    AudioRuntimeResourceGrant::new(1, 64 * 1024 * 1024, 64 * 1024 * 1024),
                )
                .unwrap();
            let (_source, _claim) = install(&mut runtime);
            runtime.enter_state(entry(1, 0)).unwrap();
            let before = probe.lock().unwrap().clone();
            let before_cursors = cursors(&runtime);
            let mut pcm = [91.0; 6];
            let cancellation = ExecutionCancellationToken::new();
            let result = runtime.render_into_admitted_cancellable(
                AudioRenderRequest {
                    start_sample: 0,
                    frames: pcm.len(),
                    transport_activity: None,
                },
                &mut pcm,
                &cancellation,
                Some(range),
            );
            if note_records == 1 {
                assert!(
                    matches!(
                        result,
                        Err(AudioExecutionError::ProcessorHost(
                            AudioProcessorHostError::NoteExecutionRefused(
                                "retained Note record capacity"
                            )
                        ))
                    ),
                    "{result:?}"
                );
                assert_eq!(pcm, [91.0; 6]);
                assert_eq!(*probe.lock().unwrap(), before);
                assert_eq!(cursors(&runtime), before_cursors);
                assert_eq!(runtime.latest_meter_frame().block_serial, 0);
            } else {
                result.unwrap();
                assert_eq!(pcm, [1.0, 2.0, 3.0, 4.0, 2.0, 3.0]);
                let mut next = [0.0; 4];
                runtime
                    .render_into_admitted_cancellable(
                        AudioRenderRequest {
                            start_sample: 6,
                            frames: next.len(),
                            transport_activity: None,
                        },
                        &mut next,
                        &cancellation,
                        Some(range),
                    )
                    .unwrap();
                assert_eq!(next, [4.0, 2.0, 3.0, 4.0]);
                let after = probe.lock().unwrap();
                let delivered = after
                    .events
                    .iter()
                    .map(|event| {
                        (
                            event.payload.edge_kind().unwrap(),
                            event.native_note_id,
                            event.sample_offset,
                        )
                    })
                    .collect::<Vec<_>>();
                assert_eq!(
                    delivered,
                    [
                        (AudioNoteEventKind::On, 0, 0),
                        (AudioNoteEventKind::Off, 0, 0),
                        (AudioNoteEventKind::On, 1, 0),
                        (AudioNoteEventKind::Off, 1, 0),
                        (AudioNoteEventKind::On, 2, 0),
                    ]
                );
                assert!(!after.calls[before.calls.len()..]
                    .iter()
                    .any(|call| matches!(call, Call::Enter(_))));
                assert_eq!(runtime.latest_meter_frame().block_serial, 2);
            }
        }
    }

    #[test]
    fn note_signed_cold_entry_and_signal_underflow_are_admitted_before_native_mutation() {
        let mut sequence = sequence();
        let track = sequence.audio_tracks[0].id;
        let rack = &mut sequence
            .audio_program
            .track_channels
            .get_mut(&track)
            .unwrap()
            .strip
            .pre_fader
            .processors;
        let mut upstream = rack[0].clone();
        upstream.id = AudioProcessorInstanceId::new();
        rack.insert(0, upstream);
        let probe = Arc::new(Mutex::new(Probe::default()));
        let mut runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
            &sequence,
            &[],
            &RecordingResolver::default(),
            &Resolver {
                probe: Arc::clone(&probe),
                fail_entry: false,
                fail_entry_at: None,
                upstream_latency: 3,
                note_records: 1,
            },
            contract(),
            None,
            AudioRuntimeResourceGrant::new(1, 64 * 1024 * 1024, 64 * 1024 * 1024),
        )
        .unwrap();
        let (source, claim) = install(&mut runtime);
        let before = probe.lock().unwrap().clone();
        let before_cursors = cursors(&runtime);
        assert_eq!(
            runtime.enter_state(entry(1, i64::MIN)),
            Err(AudioExecutionError::BufferTooLarge)
        );
        assert_eq!(
            *probe.lock().unwrap(),
            before,
            "no Poll, revoke, Bind or native entry on S-D underflow"
        );
        assert_eq!(cursors(&runtime), before_cursors);
        runtime.native_owner_installation_verifier().unwrap().validate(&claim).unwrap();
        runtime.enter_state(entry(2, -2)).unwrap();
        let state = probe.lock().unwrap();
        assert!(state.calls.contains(&Call::Enter(-2)));
        assert!(state.calls.contains(&Call::Enter(-5)));
        assert!(state.events.is_empty(), "entry assigns no native Note IDs");
        drop(state);
        assert_eq!(
            source.current_claim().unwrap().unwrap().generation(),
            claim.generation()
        );
    }

    #[test]
    fn vst3_note_first_entry_binds_without_replacement_and_repeat_keeps_owner_and_ids() {
        for with_parameter in [false, true] {
            let mut sequence = sequence();
            if with_parameter {
                use mondrian_core::automation::{ParameterSchema, PropertyValue};
                let parameter = ParameterId::new_static("owned.value");
                sequence
                    .audio_program
                    .track_channels
                    .get_mut(&sequence.audio_tracks[0].id)
                    .unwrap()
                    .strip
                    .pre_fader
                    .processors[0]
                    .parameters
                    .insert(
                        parameter.clone(),
                        mondrian_timeline::audio::AudioProcessorParameter::from_schema(
                            ParameterSchema::v1(parameter, PropertyValue::Double(0.5)),
                        )
                        .unwrap(),
                    );
            }
            let probe = Arc::new(Mutex::new(Probe::default()));
            let mut runtime = build(&sequence, &probe, false).unwrap();
            let (source, claim) = install(&mut runtime);
            let before = probe.lock().unwrap().clone();
            let before_cursors = cursors(&runtime);
            let cancelled = ExecutionCancellationToken::new();
            cancelled.cancel();
            assert_eq!(
                runtime.enter_state_cancellable(entry(6, 3), &cancelled),
                Err(crate::AudioNativeOwnerError::Cancelled.into())
            );
            assert_eq!(*probe.lock().unwrap(), before);
            assert_eq!(cursors(&runtime), before_cursors);
            runtime.enter_state(entry(7, 0)).unwrap();
            let identity = runtime.resource_root_identity();
            let address = AudioNativeProcessorAddress {
                root: identity,
                local: identity,
                epoch: Some(entry(7, 0).epoch),
                occurrence: AudioProcessorOccurrence {
                    instance_id: sequence.audio_program.note_lanes[0].target.processor_id,
                    owner: AudioProcessorOccurrenceOwner::Track(sequence.audio_tracks[0].id),
                    insertion: AudioProcessorInsertionPoint::PreFader,
                },
            };
            let lease = runtime.native_owner_lease(address).unwrap();
            {
                let state = probe.lock().unwrap();
                let entered = state.calls.iter().position(|c| *c == Call::Enter(0)).unwrap();
                assert_eq!(
                    state.calls.iter().filter(|c| matches!(c, Call::Enter(_))).count(),
                    1
                );
                assert!(state.calls[entered + 1..].contains(&Call::Bind));
            }
            let mut pcm = [91.0];
            for frame in 0..5 {
                // Before any DSP and again after On delivery, same-origin and
                // seek requests must leave the old continuation untouched.
                if frame <= 1 {
                    for start in [0, 3] {
                        let before = probe.lock().unwrap().clone();
                        let before_cursors = cursors(&runtime);
                        let error = runtime.enter_state(entry(8, start)).unwrap_err();
                        // This synthetic adapter supplies no normative author
                        // source; neither zero nor nonzero may mint fresh proof.
                        assert!(
                            matches!(error, AudioExecutionError::NativeAuthorPending(ref hold)
                            if hold.target == lease.editor_target()
                                && hold.reason == NativeAudioAuthorHoldReason::UnsupportedSource)
                        );
                        let mut expected = before.clone();
                        expected.calls.push(Call::Poll);
                        assert_eq!(*probe.lock().unwrap(), expected);
                        assert_eq!(cursors(&runtime), before_cursors);
                        assert_eq!(runtime.native_owner_lease(address).unwrap(), lease);
                        assert_eq!(runtime.resource_root_identity(), identity);
                        assert_eq!(
                            source.current_claim().unwrap().unwrap().generation(),
                            claim.generation()
                        );
                        runtime
                            .native_owner_installation_verifier()
                            .unwrap()
                            .validate(&claim)
                            .unwrap();
                    }
                }
                runtime
                    .render_into(
                        AudioRenderRequest {
                            transport_activity: None,
                            start_sample: frame,
                            frames: 1,
                        },
                        &mut pcm,
                    )
                    .unwrap();
                assert_eq!(pcm, [frame as f32 + 1.0]);
            }
            let events = &probe.lock().unwrap().events;
            assert_eq!(events.len(), 4);
            assert_eq!(
                events
                    .iter()
                    .map(|e| (e.payload.edge_kind().unwrap(), e.native_note_id))
                    .collect::<Vec<_>>(),
                vec![
                    (AudioNoteEventKind::On, 0),
                    (AudioNoteEventKind::Off, 0),
                    (AudioNoteEventKind::On, 1),
                    (AudioNoteEventKind::Off, 1)
                ]
            );
            for pair in events.chunks_exact(2) {
                assert_eq!(
                    (pair[0].port_index, pair[0].channel, pair[0].key),
                    (pair[1].port_index, pair[1].channel, pair[1].key)
                );
            }
        }
    }

    #[test]
    fn vst3_note_failed_first_entry_with_no_origin_stays_poisoned_before_poll() {
        let sequence = sequence();
        let probe = Arc::new(Mutex::new(Probe::default()));
        let mut runtime = build(&sequence, &probe, true).unwrap();
        let (source, claim) = install(&mut runtime);
        assert!(matches!(runtime.enter_state(entry(1, 0)),
            Err(AudioExecutionError::ProcessorHost(AudioProcessorHostError::StateEntry(ref detail)))
                if detail == "owned initial entry failure"));
        let before = probe.lock().unwrap().clone();
        let before_cursors = cursors(&runtime);
        assert!(matches!(
            runtime.enter_state(entry(2, 0)),
            Err(AudioExecutionError::ProcessorHost(
                AudioProcessorHostError::PoisonedInstance
            ))
        ));
        assert_eq!(*probe.lock().unwrap(), before);
        assert_eq!(cursors(&runtime), before_cursors);
        assert_eq!(
            source.current_claim().unwrap().unwrap().generation(),
            claim.generation()
        );
        assert!(
            before.events.is_empty(),
            "failed Enter never bound a ledger origin or sent Notes"
        );
        assert_eq!(
            before.calls.iter().filter(|c| matches!(c, Call::Enter(_))).count(),
            1
        );
    }

    #[test]
    fn vst3_note_later_failed_target_dominates_earlier_entered_origin_before_poll() {
        let mut sequence = sequence();
        let first = sequence.audio_program.note_lanes[0].target.processor_id;
        let second = append_target(&mut sequence, true);
        let probe = Arc::new(Mutex::new(Probe::default()));
        let mut runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
            &sequence,
            &[],
            &RecordingResolver::default(),
            &Resolver {
                probe: Arc::clone(&probe),
                fail_entry: false,
                fail_entry_at: Some(second),
                upstream_latency: 0,
                note_records: 1,
            },
            contract(),
            None,
            AudioRuntimeResourceGrant::new(1, 64 * 1024 * 1024, 64 * 1024 * 1024),
        )
        .unwrap();
        let (source, claim) = install(&mut runtime);
        assert!(matches!(runtime.enter_state(entry(1, 0)),
            Err(AudioExecutionError::ProcessorHost(AudioProcessorHostError::StateEntry(ref detail)))
                if detail == "owned initial entry failure"));
        let before = probe.lock().unwrap().clone();
        let before_cursors = cursors(&runtime);
        assert!(matches!(
            before_cursors
                .processors
                .iter()
                .find(|p| p.occurrence.instance_id == first)
                .unwrap()
                .state,
            AudioProcessorCursorState::Active { .. }
        ));
        assert_eq!(
            before_cursors
                .processors
                .iter()
                .find(|p| p.occurrence.instance_id == second)
                .unwrap()
                .state,
            AudioProcessorCursorState::Failed
        );
        let first_enter = before.calls.iter().position(|c| *c == Call::Enter(0)).unwrap();
        let failed_enter = before.calls.iter().rposition(|c| *c == Call::Enter(0)).unwrap();
        assert!(first_enter < failed_enter);
        assert!(
            before.calls[first_enter + 1..failed_enter].contains(&Call::Bind),
            "the first target bound its original ledger before the second Enter failed"
        );
        assert!(before.events.is_empty());
        let identity = runtime.resource_root_identity();
        let addresses = [first, second].map(|instance_id| AudioNativeProcessorAddress {
            root: identity,
            local: identity,
            epoch: Some(entry(1, 0).epoch),
            occurrence: AudioProcessorOccurrence {
                instance_id,
                owner: AudioProcessorOccurrenceOwner::Track(sequence.audio_tracks[0].id),
                insertion: AudioProcessorInsertionPoint::PreFader,
            },
        });
        let old_leases = addresses.map(|address| runtime.native_owner_lease(address).ok());
        for start in [0, 3] {
            assert!(matches!(
                runtime.enter_state(entry(2, start)),
                Err(AudioExecutionError::ProcessorHost(
                    AudioProcessorHostError::PoisonedInstance
                ))
            ));
            assert_eq!(
                *probe.lock().unwrap(),
                before,
                "no native poll, Enter or Bind"
            );
            assert_eq!(cursors(&runtime), before_cursors);
            assert_eq!(runtime.resource_root_identity(), identity);
            assert_eq!(
                addresses.map(|address| runtime.native_owner_lease(address).ok()),
                old_leases
            );
            assert_eq!(
                source.current_claim().unwrap().unwrap().generation(),
                claim.generation()
            );
            runtime.native_owner_installation_verifier().unwrap().validate(&claim).unwrap();
        }
    }
}
