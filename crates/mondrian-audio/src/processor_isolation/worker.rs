use super::control_stream::ControlStream;
use super::protocol::{
    auxiliary_from_wire, auxiliary_to_wire, read_prepare_frame, write_json_frame, CommandKind,
    ReadyResultWire, ReadyWire, SharedBlockLayout, SharedNoteEnd, SharedNoteEvent,
    SharedParameterEvent, WorkerCommand, WorkerResponse, PROTOCOL_VERSION,
};
use super::{
    IsolatedAudioProcessorWorker, IsolatedAudioProcessorWorkerBlock,
    IsolatedAudioProcessorWorkerFactory, IsolatedAudioProcessorWorkerPrepareRequest,
    ISOLATED_AUDIO_PROCESSOR_ENDPOINT_ENV, ISOLATED_AUDIO_PROCESSOR_NONCE_ENV,
};
use crate::{AudioProcessingMode, AudioProcessorHostError, AudioRenderContract};
use memmap2::MmapOptions;
use std::fs::OpenOptions;
use std::io::Write;
#[cfg(test)]
use std::net::TcpStream;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// Drain control-call temporaries while the caller still retains the native module.
/// Do not wrap an owner replacement or unload: its module could drop before the
/// pool drains. This scope does not establish Cocoa main-thread affinity.
pub(super) fn with_native_control_pool<T>(action: impl FnOnce() -> T) -> T {
    #[cfg(target_os = "macos")]
    {
        objc2::rc::autoreleasepool(|_| action())
    }
    #[cfg(not(target_os = "macos"))]
    {
        action()
    }
}

pub(super) fn run_worker(
    factory: &dyn IsolatedAudioProcessorWorkerFactory,
) -> Result<(), AudioProcessorHostError> {
    let endpoint = std::env::var(ISOLATED_AUDIO_PROCESSOR_ENDPOINT_ENV)
        .map_err(|error| worker_failed("startup", error))?;
    let nonce = std::env::var(ISOLATED_AUDIO_PROCESSOR_NONCE_ENV)
        .map_err(|error| worker_failed("startup", error))?;
    let mut control =
        ControlStream::connect(&endpoint).map_err(|error| worker_failed("startup", error))?;
    let (prepare, payload) = read_prepare_frame(&mut control, &nonce)
        .map_err(|error| worker_failed("startup", error))?;
    let native_lane = prepare.native_lane.clone().realize()?;
    let max_block_frames = usize::try_from(prepare.max_block_frames)
        .map_err(|_| invalid_contract("maximum block extent exceeds Worker address space"))?;
    let parameter_event_capacity = usize::try_from(prepare.parameter_event_capacity)
        .map_err(|_| invalid_contract("parameter-event capacity exceeds Worker address space"))?;
    if prepare.parameter_ids.len() > 4096
        || max_block_frames
            .checked_mul(prepare.parameter_ids.len())
            .is_none_or(|dense| parameter_event_capacity > dense)
    {
        return Err(invalid_contract(
            "Worker parameter-event capacity is invalid",
        ));
    }
    let auxiliary_inputs = auxiliary_from_wire(prepare.auxiliary_buses.clone());
    auxiliary_inputs.validate_keys()?;
    let auxiliary_outputs = super::protocol::outputs_from_wire(prepare.auxiliary_outputs.clone());
    super::protocol::validate_auxiliary_outputs(&auxiliary_outputs)?;
    prepare.note_input_contract.validate()?;
    let plugin_execution_contract = prepare.execution_contract.realize()?;
    let render_contract = AudioRenderContract {
        sample_rate: prepare.sample_rate,
        channel_layout: prepare.channel_layout,
        max_block_frames,
        processing_mode: if prepare.realtime {
            AudioProcessingMode::Realtime
        } else {
            AudioProcessingMode::Offline
        },
        processor_session_scratch_budget_bytes: usize::MAX,
        public_output_lookahead_budget_frames: usize::MAX,
        compensation_delay_scratch_budget_bytes: usize::MAX,
    };
    if prepare
        .prepared_musical_timeline
        .as_ref()
        .is_some_and(|timeline| timeline.sample_rate().hz() != render_contract.sample_rate)
    {
        write_ready_rejected(&mut control, "invalid prepared Worker tempo map".to_owned())?;
        return Ok(());
    }
    let layout = SharedBlockLayout::with_parameter_event_capacity(
        max_block_frames,
        prepare.channel_layout.channel_count(),
        &auxiliary_inputs,
        parameter_event_capacity,
    )?
    .with_auxiliary_outputs(max_block_frames, auxiliary_outputs.channel_count())?
    .with_notes(
        prepare.note_input_contract.limits.input_events,
        prepare.note_input_contract.limits.output_ends,
    )?
    .with_generated_notes(prepare.generated_note_capacity as usize)?;
    if u64::try_from(layout.total_bytes).ok() != Some(prepare.shared_bytes) {
        return Err(invalid_contract(
            "parent and Worker computed different shared-storage extents",
        ));
    }
    let request = IsolatedAudioProcessorWorkerPrepareRequest {
        generated_note_capacity: layout.generated_note_capacity,
        prepared_musical_timeline: prepare.prepared_musical_timeline.clone(),
        native_lane,
        payload,
        plugin_execution_contract,
        auxiliary_inputs: auxiliary_inputs.clone(),
        auxiliary_outputs: auxiliary_outputs.clone(),
        note_input_contract: prepare.note_input_contract.clone(),
        parameter_ids: prepare.parameter_ids.clone(),
        parameter_event_capacity,
        render_contract,
    };
    let mut processor = match prepare_worker(factory, request) {
        Ok(processor) => processor,
        Err(detail) => {
            write_ready_rejected(&mut control, detail)?;
            return Ok(());
        }
    };
    if processor.native_worker_lane_resources() != native_lane
        || processor.uses_native_processing_split() != native_lane.is_some()
        || processor.execution_contract() != plugin_execution_contract
        || processor.auxiliary_input_contract() != auxiliary_inputs
        || processor.auxiliary_output_contract() != auxiliary_outputs
        || processor.note_input_contract() != prepare.note_input_contract
    {
        write_ready_rejected(
            &mut control,
            "Worker factory returned a contract different from its admitted request".to_owned(),
        )?;
        return Ok(());
    }

    let input_names = processor.take_startup_input_names();
    if let Err(error) = crate::validate_auxiliary_input_names(&input_names, &auxiliary_inputs) {
        write_ready_rejected(&mut control, error.to_string())?;
        return Ok(());
    }
    let shared_path = std::path::PathBuf::from(prepare.shared_path);
    let shared_file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&shared_path)
        .map_err(|error| worker_failed("startup", error))?;
    let metadata_len =
        shared_file.metadata().map_err(|error| worker_failed("startup", error))?.len();
    if metadata_len != prepare.shared_bytes {
        return Err(invalid_contract(
            "shared-storage file extent changed before Worker mapping",
        ));
    }
    // SAFETY: the parent created and retains this exact fixed-size file. The
    // Worker validates the independently computed layout and file extent before
    // creating any typed view, and never resizes the mapping.
    let shared = unsafe { MmapOptions::new().len(layout.total_bytes).map_mut(&shared_file) }
        .map_err(|error| worker_failed("startup", error))?;
    let ready = ReadyWire {
        schema_version: PROTOCOL_VERSION,
        result: ReadyResultWire::Ready {
            prepared_musical_timeline: prepare.prepared_musical_timeline.clone().map(Box::new),
            execution_contract: prepare.execution_contract,
            auxiliary_buses: auxiliary_to_wire(&auxiliary_inputs),
            auxiliary_outputs: super::protocol::outputs_to_wire(&auxiliary_outputs),
            note_input_contract: prepare.note_input_contract.clone(),
            input_names,
        },
    };
    let mut io = WorkerAudioIo {
        shared,
        _shared_file: shared_file,
        shared_path,
        staged_mapping: None,
        staged_notes: None,
        prepared_musical_timeline: prepare.prepared_musical_timeline,
        layout,
        auxiliary_inputs,
        auxiliary_outputs,
        note_input_contract: prepare.note_input_contract,
        parameter_ids: prepare.parameter_ids,
        render_contract,
    };
    let start = catch_unwind(AssertUnwindSafe(|| processor.prepare_for_ready())).unwrap_or(Err(
        AudioProcessorHostError::AdapterPanicked("native owner startup"),
    ));
    if let Err(error) = start {
        // Resolve native custody before the reply lets the parent terminate
        // this child. A refused transition must never reach native Drop.
        let detail = error.to_string();
        if retire_worker(processor.as_mut()).is_err() {
            let _ = write_ready_rejected(&mut control, detail);
            std::process::exit(1);
        }
        drop(processor);
        return write_ready_rejected(&mut control, detail);
    }

    let result = if processor.uses_native_processing_split() {
        run_native_command_service(processor.as_mut(), &mut control, &mut io, &ready)
    } else {
        (|| {
            write_json_frame(&mut control, &ready)
                .map_err(|error| worker_failed("startup", error))?;
            loop {
                let command =
                    super::native_worker_command::decode(&mut control, io.parameter_ids.len())?;
                if !dispatch_native_owner_with_io(
                    processor.as_mut(),
                    command,
                    &mut control,
                    &mut io,
                )? {
                    break Ok(());
                }
            }
        })()
    };
    // The isolated process must settle before an unresolved native owner
    // releases its view, processor or module through Rust destructors.
    if let Err(error) = retire_worker(processor.as_mut()) {
        let _ = WorkerResponse::Failed(error.to_string()).write_to(&mut control);
        std::process::exit(1);
    }
    result
}

/// The single admitted shared-frame interpretation, reused by inline and
/// a future native scoped consumer. It carries borrowed schedule facts, no native
/// object or alternate author/runtime owner.
#[derive(Clone, Copy)]
pub(super) struct WorkerProcessContext<'a> {
    pub(super) prepared_musical_timeline: Option<&'a mondrian_core::PreparedMusicalTimeline>,
    pub(super) layout: SharedBlockLayout,
    pub(super) auxiliary_inputs: &'a crate::AudioProcessorAuxiliaryInputContract,
    pub(super) auxiliary_outputs: &'a crate::AudioProcessorAuxiliaryOutputContract,
    pub(super) note_input_contract: &'a crate::AudioProcessorNoteInputContract,
    pub(super) parameter_ids: &'a [mondrian_core::ParameterId],
    pub(super) render_contract: AudioRenderContract,
}

// Sole ownership of the current mapping and its matching interpretation. A DSP
// scope borrows both together; owner commands run only after that scope joins.
struct WorkerAudioIo {
    shared: memmap2::MmapMut,
    _shared_file: std::fs::File,
    shared_path: std::path::PathBuf,
    staged_mapping: Option<Box<super::native_audio_port_mapping::StagedNativePortMapping>>,
    staged_notes: Option<(
        super::NativeRequestCohort,
        std::num::NonZeroU64,
        crate::AudioProcessorNoteInputContract,
    )>,
    prepared_musical_timeline: Option<mondrian_core::PreparedMusicalTimeline>,
    layout: SharedBlockLayout,
    auxiliary_inputs: crate::AudioProcessorAuxiliaryInputContract,
    auxiliary_outputs: crate::AudioProcessorAuxiliaryOutputContract,
    note_input_contract: crate::AudioProcessorNoteInputContract,
    parameter_ids: Vec<mondrian_core::ParameterId>,
    render_contract: AudioRenderContract,
}

impl WorkerAudioIo {
    fn parts(&mut self) -> (&mut [u8], WorkerProcessContext<'_>) {
        (
            &mut self.shared,
            WorkerProcessContext {
                prepared_musical_timeline: self.prepared_musical_timeline.as_ref(),
                layout: self.layout,
                auxiliary_inputs: &self.auxiliary_inputs,
                auxiliary_outputs: &self.auxiliary_outputs,
                note_input_contract: &self.note_input_contract,
                parameter_ids: &self.parameter_ids,
                render_contract: self.render_contract,
            },
        )
    }
}

fn dispatch_native_owner_with_io(
    processor: &mut dyn IsolatedAudioProcessorWorker,
    command: super::native_worker_command::NativeCommand,
    control: &mut impl Write,
    io: &mut WorkerAudioIo,
) -> Result<bool, AudioProcessorHostError> {
    if let super::native_worker_command::NativeCommand::StageClapNoteInputs(proposal, grant) =
        command
    {
        use super::NativeConfigurationRefusal as Refusal;
        let result = catch_unwind(AssertUnwindSafe(|| {
            if io.staged_notes.is_some() || io.staged_mapping.is_some() {
                return Ok(Err(Refusal::AwaitingInstallation));
            }
            let bound = proposal.contract_storage_bound()?;
            let Some(adapter_grant) = grant.checked_sub(bound) else {
                return Ok(Err(Refusal::BufferGrantExceeded));
            };
            let notes = proposal.realize_contract(io.note_input_contract.limits)?;
            if notes.limits.input_events != io.layout.note_event_capacity {
                return Ok(Err(Refusal::UnsupportedRequest));
            }
            let io_bytes = notes.allocated_bytes()?;
            if io_bytes > bound {
                return Ok(Err(Refusal::BufferGrantExceeded));
            }
            match processor.stage_clap_note_inputs(proposal, adapter_grant)? {
                Ok(adapter_bytes) => {
                    io.staged_notes =
                        Some((proposal.observed_cohort, proposal.control_token, notes));
                    Ok(Ok(adapter_bytes + io_bytes))
                }
                Err(refusal) => Ok(Err(refusal)),
            }
        }));
        let result = match result {
            Ok(result) => result,
            Err(_) => Err(worker_failed("CLAP Note stage", "native adapter panicked")),
        };
        super::native_configuration_wire::write_note_stage_reply(control, &result)
            .map_err(|error| worker_failed("CLAP Note stage reply", error))?;
        return result.map(|_| true);
    }
    if let super::native_worker_command::NativeCommand::StageSeed(
        super::native_configuration_seed_wire::DecodedStage::Owned(seed),
    ) = &command
        && let Some(mapping) = &io.staged_mapping
        && matches!(
            mapping.request.basis,
            super::NativeAudioPortMappingBasis::Pcm(_)
        )
    {
        let armed = catch_unwind(AssertUnwindSafe(|| {
            processor.arm_native_audio_port_installation(mapping.request, seed.ticket)
        }));
        match armed {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                return write_seed_operation_result(
                    control,
                    Ok(Ok(super::NativeConfigurationSeedOutcome::Refused(
                        super::NativeConfigurationSeedRefusal::StaleTicket,
                    ))),
                )
            }
            Ok(Err(error)) => return write_seed_operation_result(control, Ok(Err(error))),
            Err(panic) => return write_seed_operation_result(control, Err(panic)),
        }
    }
    if let super::native_worker_command::NativeCommand::CommitSeed(ticket) = &command
        && (io.staged_mapping.is_some()
            || io.staged_notes.is_some()
            || ticket.vst3_tuning_channels.is_some())
    {
        let ticket = *ticket;
        let matches_ticket =
            |cohort, token| ticket.serviced_cohort == cohort && ticket.control_token == token;
        if io.staged_mapping.as_ref().is_some_and(|mapping| {
            let (cohort, token) = mapping.request.basis.identity();
            !matches_ticket(cohort, token)
        }) || io.staged_notes.as_ref().is_some_and(|(cohort, token, notes)| {
            let layout = io.staged_mapping.as_ref().map_or(io.layout, |stage| stage.layout);
            !matches_ticket(*cohort, *token)
                || layout.note_event_capacity != notes.limits.input_events
                || layout.note_end_capacity != notes.limits.output_ends
        }) {
            return write_seed_operation_result(
                control,
                Ok(Ok(super::NativeConfigurationSeedOutcome::Refused(
                    super::NativeConfigurationSeedRefusal::StaleTicket,
                ))),
            );
        }
        let result = catch_unwind(AssertUnwindSafe(|| {
            if let Some(masks) = ticket.vst3_tuning_channels {
                // This seed changes capabilities in place. The port roster
                // and prepared shared-memory capacity remain fixed.
                if io.staged_notes.is_some() {
                    return Ok(super::NativeConfigurationSeedOutcome::Refused(
                        super::NativeConfigurationSeedRefusal::StaleTicket,
                    ));
                }
                super::vst3_tuning::validate_port_masks(&io.note_input_contract, &masks)?;
            }
            let outcome = processor.commit_native_configuration_seed(ticket)?;
            if matches!(outcome, super::NativeConfigurationSeedOutcome::Accepted(_)) {
                if let Some(mapping) = io.staged_mapping.take() {
                    let (shared, file, layout, contracts) = mapping.into_child();
                    io.shared = shared;
                    io._shared_file = file;
                    io.layout = layout;
                    if let Some(contracts) = contracts {
                        if let Some(outputs) = contracts.outputs {
                            io.auxiliary_outputs = outputs;
                        }
                        io.auxiliary_inputs = contracts.inputs;
                    }
                }
                if let Some((_, _, notes)) = io.staged_notes.take() {
                    io.note_input_contract = notes;
                }
                if let Some(masks) = ticket.vst3_tuning_channels {
                    super::vst3_tuning::install_validated_port_masks(
                        &mut io.note_input_contract,
                        &masks,
                    );
                }
            }
            Ok(outcome)
        }));
        return write_seed_operation_result(control, result);
    }
    if matches!(
        &command,
        super::native_worker_command::NativeCommand::Configuration(_)
    ) {
        let input_layout = command.owned_input_layout()?;
        admit_native_control_storage(
            processor,
            input_layout,
            crate::NativeHostBufferLayout { bytes: 0, alignment: 1 },
        )?;
        let mapping = if let Some(staged) = &io.staged_mapping {
            std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
            if staged.shared[..4] != [0; 4] {
                use super::native_configuration_wire::{self as wire, ControlReply};
                wire::write_reply(
                    control,
                    ControlReply::Failed("parent has not acknowledged shared backing".into()),
                )
                .map_err(|e| worker_failed("configuration mapping acknowledgement", e))?;
                return Ok(false);
            }
            Some(&staged.request)
        } else {
            None
        };
        let super::native_worker_command::NativeCommand::Configuration(request) = command else {
            unreachable!()
        };
        let needs_mapping = mapping.is_none()
            && io.staged_notes.as_ref().is_some_and(|(_, _, notes)| {
                notes.limits.output_ends != io.layout.note_end_capacity
            });
        return dispatch_configuration_command(
            processor,
            request,
            control,
            input_layout,
            mapping,
            needs_mapping,
        );
    }
    if let super::native_worker_command::NativeCommand::StageNativeAudioPortMapping(request) =
        command
    {
        use super::native_audio_port_mapping::wire;
        admit_native_control_storage(
            processor,
            crate::NativeHostBufferLayout { bytes: request.path.capacity(), alignment: 1 },
            crate::NativeHostBufferLayout { bytes: 0, alignment: 1 },
        )?;
        let result = catch_unwind(AssertUnwindSafe(|| io.stage_mapping(processor, request)));
        return match result {
            Ok(Ok(outcome)) => {
                wire::write_reply(control, outcome)
                    .map_err(|e| worker_failed("input mapping reply", e))?;
                Ok(true)
            }
            Ok(Err(error)) => {
                wire::write_failed(control, &error.to_string())
                    .map_err(|e| worker_failed("input mapping failure reply", e))?;
                Err(error)
            }
            Err(_) => {
                wire::write_failed(control, "port mapping stage panicked")
                    .map_err(|e| worker_failed("input mapping panic reply", e))?;
                Err(worker_failed("port mapping stage", "owner panicked"))
            }
        };
    }
    let (shared, context) = io.parts();
    dispatch_native_owner_command(processor, command, control, shared, context)
}

impl WorkerAudioIo {
    fn stage_mapping(
        &mut self,
        processor: &mut dyn IsolatedAudioProcessorWorker,
        owned: super::native_audio_port_mapping::wire::OwnedRequest,
    ) -> Result<super::NativeAudioPortMappingOutcome, AudioProcessorHostError> {
        use super::{
            NativeAudioPortMappingOutcome as Outcome, NativeConfigurationRefusal as Refusal,
        };
        let request = owned.request;
        if self.staged_mapping.is_some() {
            return Ok(Outcome::Refused(Refusal::AwaitingInstallation));
        }
        let (cohort, token) = request.basis.identity();
        let matching_owner = match request.basis {
            super::NativeAudioPortMappingBasis::Pcm(buffers) => {
                processor.staged_native_audio_port_buffers() == Some(buffers)
            }
            super::NativeAudioPortMappingBasis::Notes { .. } => {
                self.staged_notes.as_ref().is_some_and(|(staged_cohort, staged_token, _)| {
                    (*staged_cohort, *staged_token) == (cohort, token)
                }) && processor.staged_native_audio_port_buffers().is_none()
            }
        };
        if !matching_owner
            || processor.native_configuration_cohort() != Some(cohort)
            || !super::native_audio_port_mapping::matches_installed_transport(
                request,
                self.render_contract,
                self.parameter_ids.len(),
                self.layout,
                self.staged_notes.as_ref().map(|(_, _, notes)| notes.limits),
            )
        {
            return Ok(Outcome::Refused(Refusal::MetadataChanged));
        }
        let directory = self
            .shared_path
            .parent()
            .ok_or_else(|| invalid_contract("original shared directory unavailable"))?;
        let staged = super::native_audio_port_mapping::StagedNativePortMapping::open_child(
            request,
            std::path::Path::new(&owned.path),
            directory,
        )?;
        let shared_bytes = staged.layout.total_bytes;
        let child_owner_bytes = staged
            .known_bytes()
            .ok_or_else(|| invalid_contract("port mapping owner extent overflow"))?;
        // Retain before callback postcheck. Neither the old DSP view nor its
        // metadata is replaced, and failed/unconfirmed work cannot gain credit.
        self.staged_mapping = Some(staged);
        if processor.native_configuration_cohort() != Some(cohort) {
            return Ok(Outcome::Refused(Refusal::MetadataChanged));
        }
        Ok(Outcome::Staged(super::NativeAudioPortMappingReceipt {
            request,
            shared_bytes,
            parent_owner_bytes: owned.parent_bytes,
            child_owner_bytes,
        }))
    }
}

/// Successful actual Process completion carried through the existing DSP slot.
/// None retains parameter-only response semantics; Some includes zero Ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WorkerProcessCompletion {
    pub(super) note_end_count: Option<u32>,
    pub(super) tail: Option<crate::AudioProcessorTail>,
}

impl WorkerProcessContext<'_> {
    pub(super) fn process(
        &self,
        mut process: impl FnMut(
            IsolatedAudioProcessorWorkerBlock<'_>,
        ) -> Result<(), AudioProcessorHostError>,
        shared: &mut [u8],
        command: WorkerCommand,
    ) -> Result<WorkerProcessCompletion, AudioProcessorHostError> {
        if !command.kind.is_process() {
            return Err(invalid_contract("non-Process command reached shared PCM"));
        }
        let frames = usize::try_from(command.frames)
            .map_err(|_| invalid_contract("block frame extent exceeds Worker address space"))?;
        let event_count = usize::try_from(command.event_count)
            .map_err(|_| invalid_contract("event count exceeds Worker address space"))?;
        let note_count = usize::try_from(command.note_count)
            .map_err(|_| invalid_contract("Note count exceeds Worker address space"))?;
        if frames > self.render_contract.max_block_frames
            || event_count > self.layout.event_capacity
            || note_count > self.layout.note_event_capacity
            || note_count > crate::AUDIO_NOTE_EVENTS_PER_BLOCK
            || self.layout.note_event_capacity != self.note_input_contract.limits.input_events
            || self.layout.note_end_capacity != self.note_input_contract.limits.output_ends
        {
            return Err(invalid_contract(
                "Worker command exceeds prepared shared capacity",
            ));
        }
        if self.layout.total_bytes != shared.len() {
            return Err(invalid_contract(
                "Worker mapped extent differs from its prepared layout",
            ));
        }
        let start = command.start_sample;
        let span = i64::from(command.frames);
        let end = start
            .checked_add(span)
            .ok_or_else(|| invalid_contract("Worker project sample extent overflowed"))?;
        command
            .execution_start_sample()
            .checked_add(span)
            .ok_or_else(|| invalid_contract("Worker execution sample extent overflowed"))?;
        let (musical_time_reference, tempo_changes) =
            if let Some(timeline) = self.prepared_musical_timeline {
                (
                    Some(timeline.reference_at(start)),
                    timeline.changes_inside(start..end),
                )
            } else {
                (None, &[][..])
            };
        let playback_cycle = match command.kind {
            CommandKind::ProcessLoop { loop_samples: [start, end], .. } => {
                if start < 0 || end <= start {
                    return Err(invalid_contract(
                        "Worker playback loop has invalid sample bounds",
                    ));
                }
                Some(super::WorkerPlaybackCycle {
                    samples: [start, end],
                    musical_references: self
                        .prepared_musical_timeline
                        .map(|timeline| [timeline.reference_at(start), timeline.reference_at(end)]),
                })
            }
            _ => None,
        };
        let samples = frames
            .checked_mul(self.render_contract.channel_count())
            .ok_or_else(|| invalid_contract("Worker block sample extent overflowed"))?;
        let auxiliary_samples =
            super::protocol::auxiliary_input_samples(self.auxiliary_inputs, frames)?;
        let main_bytes = samples
            .checked_mul(size_of::<f32>())
            .ok_or_else(|| invalid_contract("Worker main-bus bytes overflowed"))?;
        let auxiliary_bytes = auxiliary_samples
            .checked_mul(size_of::<f32>())
            .ok_or_else(|| invalid_contract("Worker auxiliary bytes overflowed"))?;
        let event_bytes = event_count
            .checked_mul(size_of::<SharedParameterEvent>())
            .ok_or_else(|| invalid_contract("Worker event bytes overflowed"))?;
        let main_end = self
            .layout
            .main_offset
            .checked_add(main_bytes)
            .ok_or_else(|| invalid_contract("Worker main range overflowed"))?;
        let auxiliary_end = self
            .layout
            .auxiliary_offset
            .checked_add(auxiliary_bytes)
            .ok_or_else(|| invalid_contract("Worker auxiliary range overflowed"))?;
        let event_end = self
            .layout
            .events_offset
            .checked_add(event_bytes)
            .ok_or_else(|| invalid_contract("Worker event range overflowed"))?;
        if main_end > shared.len() || auxiliary_end > shared.len() || event_end > shared.len() {
            return Err(invalid_contract(
                "Worker shared ranges exceed the mapped extent",
            ));
        }
        let note_bytes = note_count
            .checked_mul(size_of::<SharedNoteEvent>())
            .ok_or_else(|| invalid_contract("Worker Note input bytes overflowed"))?;
        let end_bytes = self
            .layout
            .note_end_capacity
            .checked_mul(size_of::<SharedNoteEnd>())
            .ok_or_else(|| invalid_contract("Worker Note End bytes overflowed"))?;
        let note_end = self
            .layout
            .note_events_offset
            .checked_add(note_bytes)
            .ok_or_else(|| invalid_contract("Worker Note input range overflowed"))?;
        let end_end = self
            .layout
            .note_ends_offset
            .checked_add(end_bytes)
            .ok_or_else(|| invalid_contract("Worker Note End range overflowed"))?;
        if note_end > self.layout.note_ends_offset
            || end_end > self.layout.generated_notes_offset
            || self.layout.generated_notes_offset > shared.len()
            || self.layout.note_events_offset < event_end
            || self.layout.note_ends_offset < self.layout.note_events_offset
        {
            return Err(invalid_contract(
                "Worker Note ranges exceed the mapped extent",
            ));
        }
        let (before_generated, generated) = shared.split_at_mut(self.layout.generated_notes_offset);
        let (generated_header, generated_notes) = if self.layout.generated_note_capacity != 0 {
            let (header, slots) = generated
                .split_at_mut_checked(super::generated_note_wire::HEADER_BYTES)
                .ok_or_else(|| invalid_contract("Worker generated Note header is unavailable"))?;
            let slots: &mut [super::generated_note_wire::SharedGeneratedNote] =
                bytemuck::try_cast_slice_mut(slots).map_err(|_| {
                    invalid_contract("Worker generated Note storage is not aligned")
                })?;
            (header, slots)
        } else {
            (&mut [][..], &mut [][..])
        };
        if generated_notes.len() != self.layout.generated_note_capacity {
            return Err(invalid_contract("Worker generated Note capacity drifted"));
        }
        let (before_ends, ends_and_after) =
            before_generated.split_at_mut(self.layout.note_ends_offset);
        let ends: &mut [SharedNoteEnd] = bytemuck::try_cast_slice_mut(
            ends_and_after
                .get_mut(..end_bytes)
                .ok_or_else(|| invalid_contract("Worker Note End range is unavailable"))?,
        )
        .map_err(|_| invalid_contract("Worker Note End storage is not aligned"))?;
        let (before_notes, notes_and_gap) =
            before_ends.split_at_mut(self.layout.note_events_offset);
        let notes: &[SharedNoteEvent] = bytemuck::try_cast_slice(
            notes_and_gap
                .get(..note_bytes)
                .ok_or_else(|| invalid_contract("Worker Note input range is unavailable"))?,
        )
        .map_err(|_| invalid_contract("Worker Note input storage is not aligned"))?;
        let mut previous_note = None;
        for note in notes {
            let event = note.realize_event(frames, self.note_input_contract.ports.len())?;
            if !self.note_input_contract.accepts_processor_event(event, frames) {
                return Err(invalid_contract(
                    "Worker Note event is outside the admitted port contract",
                ));
            }
            let order = event.sample_offset();
            if previous_note.is_some_and(|previous| previous > order) {
                return Err(invalid_contract("Worker observed unordered input Notes"));
            }
            previous_note = Some(order);
        }
        let (before_events, events_and_after) =
            before_notes.split_at_mut(self.layout.events_offset);
        let event_storage = events_and_after
            .get_mut(..event_bytes)
            .ok_or_else(|| invalid_contract("Worker event range is unavailable"))?;
        let events: &[SharedParameterEvent] = bytemuck::try_cast_slice(event_storage)
            .map_err(|_| invalid_contract("Worker event storage is not aligned"))?;
        if events.iter().any(|event| {
            usize::try_from(event.lane).map_or(true, |lane| lane >= self.parameter_ids.len())
                || usize::try_from(event.sample_offset).map_or(true, |offset| offset >= frames)
                || !event.value.is_finite()
        }) {
            return Err(invalid_contract(
                "Worker observed an invalid parameter event",
            ));
        }
        let (inputs_and_gap, outputs_and_gap) =
            before_events.split_at_mut(self.layout.auxiliary_outputs_offset);
        let output_bytes = super::protocol::auxiliary_output_samples(
            frames,
            self.auxiliary_outputs.channel_count(),
        )?
        .checked_mul(size_of::<f32>())
        .ok_or_else(|| invalid_contract("Worker output byte extent overflowed"))?;
        let output_storage = outputs_and_gap
            .get_mut(..output_bytes)
            .ok_or_else(|| invalid_contract("Worker output range is unavailable"))?;
        let output: &mut [f32] = bytemuck::try_cast_slice_mut(output_storage)
            .map_err(|_| invalid_contract("Worker output storage is not aligned"))?;
        output.fill(0.0);
        let (main_and_gap, auxiliary_and_gap) =
            inputs_and_gap.split_at_mut(self.layout.auxiliary_offset);
        let main_storage = main_and_gap
            .get_mut(self.layout.main_offset..main_end)
            .ok_or_else(|| invalid_contract("Worker main range is unavailable"))?;
        let auxiliary_storage = auxiliary_and_gap
            .get_mut(..auxiliary_bytes)
            .ok_or_else(|| invalid_contract("Worker auxiliary range is unavailable"))?;
        let main: &mut [f32] = bytemuck::try_cast_slice_mut(main_storage)
            .map_err(|_| invalid_contract("Worker main storage is not aligned"))?;
        let auxiliary: &[f32] = bytemuck::try_cast_slice(auxiliary_storage)
            .map_err(|_| invalid_contract("Worker auxiliary storage is not aligned"))?;
        let note_end_count = std::cell::Cell::new(0_usize);
        let generated_note_count = std::cell::Cell::new(0_usize);
        let note_output_refused = std::cell::Cell::new(false);
        let tail = std::cell::Cell::new(None);
        let block = IsolatedAudioProcessorWorkerBlock::new(
            command.start_sample,
            frames,
            self.render_contract,
            main,
            self.auxiliary_inputs,
            auxiliary,
            self.parameter_ids,
            events,
        )
        .with_execution_start_sample(command.execution_start_sample())
        .with_musical_time_reference(musical_time_reference)
        .with_tempo_changes(tempo_changes)
        .with_playback_cycle(playback_cycle)
        .with_transport_activity(command.transport_activity)
        .with_auxiliary_outputs(self.auxiliary_outputs, output)
        .with_tail_observation(&tail)
        .with_note_regions(
            self.note_input_contract,
            notes,
            ends,
            &note_end_count,
            &note_output_refused,
        )
        .with_generated_note_region(
            generated_notes,
            &generated_note_count,
            &note_output_refused,
        );
        let result = catch_unwind(AssertUnwindSafe(|| process(block)));
        // A native adapter cannot hide output refusal by ignoring false or by
        // returning Ok/ReprepareRequired later in the same actual operation.
        if note_output_refused.get() {
            return Err(invalid_contract(
                "Worker Note End or generated Note output was refused during native processing",
            ));
        }
        match result {
            Ok(result) => result?,
            Err(_) => {
                return Err(AudioProcessorHostError::AdapterPanicked(
                    "isolated Worker block processing",
                ))
            }
        }
        if !generated_header.is_empty() {
            generated_header.copy_from_slice(&(generated_note_count.get() as u64).to_le_bytes());
        }
        let count = u32::try_from(note_end_count.get())
            .map_err(|_| invalid_contract("Worker Note End count is not protocol-representable"))?;
        Ok(WorkerProcessCompletion {
            tail: tail.get(),
            note_end_count: if self.note_input_contract.ports.is_empty() {
                None
            } else {
                Some(count)
            },
        })
    }
}

fn write_process_operation_result(
    control: &mut impl Write,
    result: Result<WorkerProcessCompletion, AudioProcessorHostError>,
    pending: Option<crate::NativeObservedRequest>,
) -> Result<bool, AudioProcessorHostError> {
    let response = match result {
        Ok(WorkerProcessCompletion { note_end_count, tail: Some(tail) }) => {
            WorkerResponse::TailChanged { tail, note_end_count, pending }
        }
        Ok(WorkerProcessCompletion { note_end_count: Some(note_end_count), tail: None }) => {
            WorkerResponse::NotesCompleted { note_end_count, pending }
        }
        Ok(WorkerProcessCompletion { note_end_count: None, tail: None }) => pending.map_or(
            WorkerResponse::Completed,
            WorkerResponse::CompletedWithPending,
        ),
        Err(AudioProcessorHostError::ReprepareRequired(request)) => {
            WorkerResponse::DeferredForConfiguration(request)
        }
        Err(error) => WorkerResponse::Failed(error.to_string()),
    };
    let success = !matches!(response, WorkerResponse::Failed(_));
    response.write_to(control).map_err(|error| worker_failed("response", error))?;
    Ok(success)
}

fn write_operation_result(
    control: &mut impl Write,
    result: Result<Result<(), AudioProcessorHostError>, Box<dyn std::any::Any + Send>>,
    pending: Option<crate::NativeObservedRequest>,
) -> Result<bool, AudioProcessorHostError> {
    let response = match result {
        Ok(Ok(())) => pending.map_or(
            WorkerResponse::Completed,
            WorkerResponse::CompletedWithPending,
        ),
        Ok(Err(AudioProcessorHostError::ReprepareRequired(request))) => {
            WorkerResponse::DeferredForConfiguration(request)
        }
        Ok(Err(error)) => WorkerResponse::Failed(error.to_string()),
        Err(_) => WorkerResponse::Failed("isolated Worker processor panicked".to_owned()),
    };
    let success = !matches!(response, WorkerResponse::Failed(_));
    response.write_to(control).map_err(|error| worker_failed("response", error))?;
    Ok(success)
}

fn prepare_worker(
    factory: &dyn IsolatedAudioProcessorWorkerFactory,
    request: IsolatedAudioProcessorWorkerPrepareRequest,
) -> Result<Box<dyn IsolatedAudioProcessorWorker>, String> {
    let native_lane = request.native_worker_lane_resources();
    let requested_lane = factory
        .native_worker_lane_resources_for_preparation(&request)
        .map_err(|error| error.to_string())?;
    if native_lane != requested_lane {
        return Err(
            "parent and child preparation-specific native storage requests differ".to_owned(),
        );
    }
    let processor = catch_unwind(AssertUnwindSafe(|| factory.prepare(request)))
        .map_err(|_| "Worker factory panicked".to_owned())?
        .map_err(|error| error.to_string())?;
    if let Some(profile) = native_lane {
        let layout = std::alloc::Layout::for_value(processor.as_ref());
        profile
            .admit_adapter_resident(crate::NativeHostBufferLayout {
                bytes: layout.size(),
                alignment: layout.align(),
            })
            .map_err(|error| error.to_string())?;
    }
    Ok(processor)
}

fn retire_worker(
    processor: &mut dyn IsolatedAudioProcessorWorker,
) -> Result<(), AudioProcessorHostError> {
    catch_unwind(AssertUnwindSafe(|| processor.retire_native_owner())).unwrap_or(Err(
        AudioProcessorHostError::AdapterPanicked("native owner retirement"),
    ))
}

fn write_ready_rejected(
    control: &mut impl Write,
    detail: String,
) -> Result<(), AudioProcessorHostError> {
    write_json_frame(
        control,
        &ReadyWire {
            schema_version: PROTOCOL_VERSION,
            result: ReadyResultWire::Rejected { detail },
        },
    )
    .map_err(|error| worker_failed("startup", error))
}

fn invalid_contract(detail: &str) -> AudioProcessorHostError {
    AudioProcessorHostError::InvalidContract(detail.to_owned())
}

fn worker_failed(
    operation: &'static str,
    error: impl std::fmt::Display,
) -> AudioProcessorHostError {
    worker_failed_detail(operation, &error.to_string())
}

fn worker_failed_detail(operation: &'static str, detail: &str) -> AudioProcessorHostError {
    AudioProcessorHostError::WorkerFailed { operation, detail: detail.to_owned() }
}

fn write_native_object_observation_result(
    control: &mut impl Write,
    result: Result<
        Result<crate::NativeAudioObservations, AudioProcessorHostError>,
        Box<dyn std::any::Any + Send>,
    >,
) -> Result<bool, AudioProcessorHostError> {
    use super::native_audio_object_wire::{write_reply, ObjectReply};
    let success = matches!(&result, Ok(Ok(_)));
    match result {
        Ok(Ok(mut observations)) => {
            observations.owner_process_id = std::process::id();
            write_reply(control, ObjectReply::Observation(&observations))
        }
        Ok(Err(error)) => write_reply(control, ObjectReply::Failed(error.to_string())),
        Err(_) => write_reply(
            control,
            ObjectReply::Failed("native observation panicked".into()),
        ),
    }
    .map_err(|error| worker_failed("native observation reply", error))?;
    Ok(success)
}

/// The sole lifecycle/control dispatcher of this authenticated native owner.
/// Inline workers run it directly. A future scoped lane must end and join its
/// borrowed DSP role before using this same dispatcher for native mutation.
fn dispatch_native_owner_command(
    processor: &mut dyn IsolatedAudioProcessorWorker,
    command: super::native_worker_command::NativeCommand,
    control: &mut impl Write,
    shared: &mut [u8],
    context: WorkerProcessContext<'_>,
) -> Result<bool, AudioProcessorHostError> {
    use super::native_worker_command::NativeCommand;
    let input_layout = command.owned_input_layout()?;
    admit_native_control_storage(
        processor,
        input_layout,
        crate::NativeHostBufferLayout { bytes: 0, alignment: 1 },
    )?;
    match command {
        NativeCommand::Plain(command) => match command.kind {
            CommandKind::PollConfigurationCohort => {
                write_cohort_reply(control, processor.native_configuration_cohort())?;
                Ok(true)
            }
            CommandKind::PollPending => {
                write_pending_reply(control, processor.pending_reprepare())?;
                Ok(true)
            }
            CommandKind::Shutdown => {
                WorkerResponse::Completed
                    .write_to(control)
                    .map_err(|error| worker_failed("shutdown", error))?;
                Ok(false)
            }
            CommandKind::EnterState => {
                let result = catch_unwind(AssertUnwindSafe(|| {
                    processor.enter_state(command.start_sample)
                }));
                write_operation_result(control, result, processor.pending_reprepare())
            }
            CommandKind::Process
            | CommandKind::ProcessAt { .. }
            | CommandKind::ProcessLoop { .. } => {
                let result = context
                    .process(|block| processor.process(block), shared, command)
                    .and_then(|completion| {
                        if processor.requires_joined_process_observation() {
                            processor.observe_joined_process()?;
                        }
                        Ok(completion)
                    });
                write_process_operation_result(control, result, processor.pending_reprepare())
            }
            CommandKind::ServiceConfiguration
            | CommandKind::StageClapNoteInputs
            | CommandKind::StageNativeAudioPortBuffers
            | CommandKind::StageNativeAudioPortMapping
            | CommandKind::StageConfigurationSeed
            | CommandKind::CommitConfigurationSeed
            | CommandKind::PollNativeObservations
            | CommandKind::BindNativeObject
            | CommandKind::EditorOpen
            | CommandKind::EditorOpenWithStaticParameters
            | CommandKind::BeginEditorOpen
            | CommandKind::BeginEditorOpenWithStaticParameters
            | CommandKind::PollEditorOpen
            | CommandKind::EditorClose
            | CommandKind::QueryParameter
            | CommandKind::QueryPortNames
            | CommandKind::PrepareAuthorStateEntry => Err(invalid_contract(
                "decoded control kind does not match its sole payload variant",
            )),
        },
        NativeCommand::PollObservations(consumption) => {
            let result = catch_unwind(AssertUnwindSafe(|| {
                let mut observations = processor.poll_native_observations(consumption)?;
                let capacity = observations.logs.records.capacity();
                if capacity != 0 {
                    let layout = std::alloc::Layout::array::<crate::NativeAudioLogRecord>(capacity)
                        .map_err(|_| invalid_contract("native diagnostic storage overflow"))?;
                    admit_native_control_storage(
                        processor,
                        input_layout,
                        crate::NativeHostBufferLayout {
                            bytes: layout.size(),
                            alignment: layout.align(),
                        },
                    )?;
                }
                observations.pending_reprepare = processor.pending_reprepare();
                Ok(observations)
            }));
            write_native_object_observation_result(control, result)
        }
        NativeCommand::BindObject(request) => {
            let result = catch_unwind(AssertUnwindSafe(|| {
                processor.bind_native_audio_object(request)
            }));
            let reply = match result {
                Ok(Ok(outcome)) => super::native_audio_object_wire::ObjectReply::Binding(outcome),
                Ok(Err(error)) => {
                    super::native_audio_object_wire::ObjectReply::Failed(error.to_string())
                }
                Err(_) => super::native_audio_object_wire::ObjectReply::Failed(
                    "native object binding panicked".into(),
                ),
            };
            let success = !matches!(
                reply,
                super::native_audio_object_wire::ObjectReply::Failed(_)
            );
            super::native_audio_object_wire::write_reply(control, reply)
                .map_err(|error| worker_failed("native bind reply", error))?;
            Ok(success)
        }
        NativeCommand::QueryPortNames(binding, after) => {
            use super::native_audio_port_names::query_wire;
            let result = catch_unwind(AssertUnwindSafe(|| {
                with_native_control_pool(|| processor.query_native_port_names(binding, after))
            }));
            let reply = match &result {
                Ok(Ok(update)) => Ok(update.as_ref()),
                _ => Err(()),
            };
            // The native main-inline profile holds the reply's bounded name tables.
            // This query needs no additional decoded input or heap-backed reply storage.
            admit_native_control_storage(
                processor,
                input_layout,
                crate::NativeHostBufferLayout { bytes: 0, alignment: 1 },
            )?;
            query_wire::write_reply(control, binding, reply)
                .map_err(|error| worker_failed("native port names reply", error))?;
            Ok(reply.is_ok())
        }
        NativeCommand::QueryParameter(binding, id) => {
            use super::native_audio_parameter_query_wire::{self as wire, QueryReply};
            let reply = match catch_unwind(AssertUnwindSafe(|| {
                processor.query_native_parameter(binding, id)
            })) {
                Ok(Ok(outcome)) => QueryReply::Outcome(outcome),
                Ok(Err(_)) | Err(_) => QueryReply::Failed,
            };
            let reply_storage = match &reply {
                QueryReply::Outcome(Ok((_, facts))) => crate::NativeHostBufferLayout {
                    bytes: mondrian_core::NativeAudioParameterObservation::validate_facts(facts)
                        .map_err(|error| worker_failed("native parameter query storage", error))?,
                    alignment: align_of::<mondrian_core::NativeAudioParameterFact>(),
                },
                QueryReply::Failed | QueryReply::Outcome(Err(_)) => {
                    crate::NativeHostBufferLayout { bytes: 0, alignment: 1 }
                }
            };
            admit_native_control_storage(processor, input_layout, reply_storage)?;
            let success = !matches!(reply, QueryReply::Failed);
            wire::write_reply(control, reply, binding.expected_object)
                .map_err(|error| worker_failed("native parameter query reply", error))?;
            Ok(success)
        }
        NativeCommand::EditorOpen(request) => write_editor_operation_result(
            control,
            catch_unwind(AssertUnwindSafe(|| {
                processor.open_native_audio_editor(request)
            })),
        ),
        NativeCommand::BeginEditorOpen(_) | NativeCommand::PollEditorOpen(_) => {
            write_editor_operation_result(
                control,
                Ok(Ok(crate::NativeAudioEditorOutcome::Refused(
                    crate::NativeAudioEditorRefusal::UnsupportedAdapter,
                ))),
            )
        }
        NativeCommand::EditorClose(binding) => write_editor_operation_result(
            control,
            catch_unwind(AssertUnwindSafe(|| {
                processor.close_native_audio_editor(binding)
            })),
        ),
        NativeCommand::AuthorStateEntry(request) => {
            let outcome = match catch_unwind(AssertUnwindSafe(|| {
                processor.prepare_native_author_state_entry(request.borrow())
            })) {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(error)) => {
                    super::native_audio_author_state_entry_wire::write_failed_reply(control)
                        .map_err(|error| worker_failed("native state-entry failed reply", error))?;
                    return Err(error);
                }
                Err(_) => {
                    super::native_audio_author_state_entry_wire::write_failed_reply(control)
                        .map_err(|error| worker_failed("native state-entry failed reply", error))?;
                    return Err(worker_failed(
                        "native state-entry preparation",
                        "native adapter panicked",
                    ));
                }
            };
            super::native_audio_author_state_entry_wire::write_reply(control, outcome)
                .map_err(|error| worker_failed("native state-entry reply", error))?;
            Ok(true)
        }
        NativeCommand::Configuration(request) => {
            dispatch_configuration_command(processor, request, control, input_layout, None, false)
        }
        NativeCommand::StageNativeAudioPortMapping(_) => Err(invalid_contract(
            "input mapping command requires the actual transport owner",
        )),
        NativeCommand::StageClapNoteInputs(_, _) => Err(invalid_contract(
            "CLAP Note stage requires the actual transport owner",
        )),
        NativeCommand::StageNativeAudioPortBuffers(request) => {
            use super::clap_audio_port_buffers::wire;
            match catch_unwind(AssertUnwindSafe(|| {
                processor.stage_native_audio_port_buffers(request)
            })) {
                Ok(Ok(outcome)) => {
                    wire::write_reply(control, outcome)
                        .map_err(|error| worker_failed("native port buffer stage reply", error))?;
                    Ok(true)
                }
                Ok(Err(error)) => {
                    wire::write_failed(control, &error.to_string()).map_err(|error| {
                        worker_failed("native port buffer failure reply", error)
                    })?;
                    Err(error)
                }
                Err(_) => {
                    wire::write_failed(control, "native port buffer stage panicked")
                        .map_err(|error| worker_failed("native port buffer panic reply", error))?;
                    Err(worker_failed(
                        "native port buffer stage",
                        "native adapter panicked",
                    ))
                }
            }
        }
        NativeCommand::StageSeed(stage) => {
            use super::native_configuration_seed_wire::DecodedStage;
            let result = match stage {
                DecodedStage::Owned(seed) => catch_unwind(AssertUnwindSafe(|| {
                    processor.stage_native_configuration_seed(seed)
                })),
                DecodedStage::Refused(refusal) => {
                    Ok(Ok(super::NativeConfigurationSeedOutcome::Refused(refusal)))
                }
            };
            admit_native_control_storage(
                processor,
                crate::NativeHostBufferLayout { bytes: 0, alignment: 1 },
                crate::NativeHostBufferLayout { bytes: 0, alignment: 1 },
            )?;
            write_seed_operation_result(control, result)
        }
        NativeCommand::CommitSeed(ticket) => {
            let result = catch_unwind(AssertUnwindSafe(|| {
                processor.commit_native_configuration_seed(ticket)
            }));
            write_seed_operation_result(control, result)
        }
    }
}

fn dispatch_configuration_command(
    processor: &mut dyn IsolatedAudioProcessorWorker,
    request: super::native_configuration_wire::OwnedControlRequest,
    control: &mut impl Write,
    input_layout: crate::NativeHostBufferLayout,
    mapping: Option<&super::NativeAudioPortMappingRequest>,
    needs_mapping: bool,
) -> Result<bool, AudioProcessorHostError> {
    use super::native_configuration_wire::{self as wire, ControlReply};
    let value_bytes = request
        .value_bytes()
        .map_err(|error| worker_failed("configuration request capacity", error))?;
    let result = catch_unwind(AssertUnwindSafe(|| {
        let request = request
            .borrow()
            .map_err(|error| worker_failed("configuration request grant", error))?;
        match mapping {
            None if needs_mapping => {
                Ok(super::NativeConfigurationControlOutcome::CapabilityRefused(
                    super::NativeConfigurationRefusal::AwaitingInstallation,
                ))
            }
            Some(mapping)
                if mapping.basis.identity() != (request.expected_cohort, request.control_token) =>
            {
                Ok(super::NativeConfigurationControlOutcome::CapabilityRefused(
                    super::NativeConfigurationRefusal::MetadataChanged,
                ))
            }
            Some(mapping)
                if matches!(mapping.basis, super::NativeAudioPortMappingBasis::Pcm(_)) =>
            {
                processor.capture_native_audio_port_configuration(*mapping, request)
            }
            _ => processor.service_native_configuration(request),
        }
    }));
    let reply = match result {
        Ok(Ok(mut outcome)) => {
            if let super::NativeConfigurationControlOutcome::ReadyForInstall(candidate) =
                &mut outcome
            {
                candidate.buffers.request_value_capacity_bytes = value_bytes;
                admit_native_control_storage(
                    processor,
                    input_layout,
                    crate::NativeHostBufferLayout {
                        bytes: candidate.configuration.capacity(),
                        alignment: align_of::<u8>(),
                    },
                )?;
            }
            ControlReply::Outcome(outcome)
        }
        Ok(Err(error)) => ControlReply::Failed(error.to_string()),
        Err(_) => ControlReply::Failed("native configuration control panicked".into()),
    };
    let success = !matches!(reply, ControlReply::Failed(_));
    wire::write_reply(control, reply)
        .map_err(|error| worker_failed("configuration reply", error))?;
    Ok(success)
}

/// Admit actual simultaneous host-owned payloads against the one known lane request.
/// Native/private plugin memory and error Strings remain separate declared frontiers.
fn admit_native_control_storage(
    processor: &mut dyn IsolatedAudioProcessorWorker,
    decoded_input: crate::NativeHostBufferLayout,
    reply_storage: crate::NativeHostBufferLayout,
) -> Result<(), AudioProcessorHostError> {
    let Some(profile) = processor.native_worker_lane_resources() else {
        return Ok(());
    };
    profile
        .admit_control_overlap(crate::NativeWorkerControlOverlapLayout {
            decoded_input,
            reply_storage,
            staged_seed: processor.native_staged_seed_layout(),
        })
        .map_err(AudioProcessorHostError::from)
}

/// Pure observations use the same reply encoder in inline and scoped lanes.
/// Pending data never installs configuration or truncates an admitted root
/// audio window; the sole parent Runtime chooses its next pre-DSP boundary.
fn write_cohort_reply(
    control: &mut impl Write,
    cohort: Option<super::NativeRequestCohort>,
) -> Result<(), AudioProcessorHostError> {
    super::native_configuration_wire::write_cohort_reply(control, cohort)
        .map_err(|error| worker_failed("configuration cohort query", error))
}

fn write_pending_reply(
    control: &mut impl Write,
    pending: Option<crate::NativeObservedRequest>,
) -> Result<(), AudioProcessorHostError> {
    pending
        .map_or(
            WorkerResponse::Completed,
            WorkerResponse::CompletedWithPending,
        )
        .write_to(control)
        .map_err(|error| worker_failed("pending query", error))
}

fn write_editor_operation_result(
    control: &mut impl Write,
    result: Result<
        Result<crate::NativeAudioEditorOutcome, AudioProcessorHostError>,
        Box<dyn std::any::Any + Send>,
    >,
) -> Result<bool, AudioProcessorHostError> {
    use super::native_audio_editor_wire::{self as wire, EditorReply};
    let reply = match result {
        Ok(Ok(outcome)) => EditorReply::Outcome(outcome),
        Ok(Err(error)) => EditorReply::Failed(error.to_string()),
        Err(_) => EditorReply::Failed("native editor control panicked".into()),
    };
    let success = !matches!(reply, EditorReply::Failed(_));
    wire::write_reply(control, reply)
        .map_err(|error| worker_failed("native editor reply", error))?;
    Ok(success)
}

fn write_seed_operation_result(
    control: &mut impl Write,
    result: Result<
        Result<super::NativeConfigurationSeedOutcome, AudioProcessorHostError>,
        Box<dyn std::any::Any + Send>,
    >,
) -> Result<bool, AudioProcessorHostError> {
    use super::native_configuration_seed_wire::{self as wire, SeedReply};
    let reply = match result {
        Ok(Ok(outcome)) => SeedReply::Outcome(outcome),
        Ok(Err(error)) => SeedReply::Failed(error.to_string()),
        Err(_) => SeedReply::Failed("native configuration seed control panicked".into()),
    };
    let success = !matches!(reply, SeedReply::Failed(_));
    wire::write_reply(control, reply)
        .map_err(|error| worker_failed("seed control reply", error))?;
    Ok(success)
}

/// Keep the one admitted DSP scope alive while main services the same native
/// owner and this existing connection. A lifecycle command is returned intact;
/// the caller joins the scope before dispatching it, then acknowledges only
/// after its correlated control response has actually been written.
#[expect(
    clippy::large_enum_variant,
    reason = "Return the already admitted command intact across DSP join without allocating another envelope."
)]
enum NativeScopeExit {
    OwnerCommand(super::native_worker_command::NativeCommand),
    ObserveCompletedProcess {
        block: WorkerProcessCompletion,
        pending: Option<crate::NativeObservedRequest>,
    },
    UserCloseRequested,
    RecheckOwner,
    Completed,
}

/// Temporarily loan the existing decoded ingress and sole reply writer to a
/// scoped PCM caller while the native main action owns external window code.
/// Joined-owner commands remain in the ingress slot for the ordinary owner.
fn with_native_pcm_relay<T>(
    control: &mut (impl Write + Send),
    ingress: &super::native_worker_ingress::NativeCommandIngress<'_>,
    dsp: &super::native_worker_processing::NativeDspDispatch<'_>,
    object: crate::NativeAudioObjectObservation,
    delivery: &crate::NativeAudioAuthorDeliveryState,
    opening: Option<crate::NativeAudioObjectBindRequest>,
    main_action: impl FnOnce() -> T,
) -> Result<T, AudioProcessorHostError> {
    use std::sync::atomic::{AtomicBool, Ordering};

    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let relay = std::thread::Builder::new()
            .name("native-audio-window-pcm-relay".to_owned())
            .stack_size(crate::native_worker_lane_resources::NATIVE_EDITOR_RELAY_STACK_BYTES)
            .spawn_scoped(scope, || {
                let result = catch_unwind(AssertUnwindSafe(|| {
                    relay_native_pcm(control, ingress, dsp, object, delivery, opening, &stop)
                }));
                if !matches!(result, Ok(Ok(()))) {
                    // Also wake an idle main owner waiting on this ingress.
                    ingress.abort_editor_relay();
                }
                result
            })
            .map_err(|error| worker_failed("native editor PCM relay spawn", error))?;
        let result = catch_unwind(AssertUnwindSafe(main_action));
        stop.store(true, Ordering::Release);
        let relay_panicked =
            |_| AudioProcessorHostError::AdapterPanicked("native editor PCM relay");
        relay.join().map_err(relay_panicked)?.map_err(relay_panicked)??;
        result.map_err(|_| AudioProcessorHostError::AdapterPanicked("native editor main action"))
    })
}

fn relay_native_pcm(
    control: &mut impl Write,
    ingress: &super::native_worker_ingress::NativeCommandIngress<'_>,
    dsp: &super::native_worker_processing::NativeDspDispatch<'_>,
    object: crate::NativeAudioObjectObservation,
    delivery: &crate::NativeAudioAuthorDeliveryState,
    opening: Option<crate::NativeAudioObjectBindRequest>,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<(), AudioProcessorHostError> {
    use super::native_worker_command::NativeCommand;
    use std::sync::atomic::Ordering;
    while !stop.load(Ordering::Acquire) {
        let Some(command) =
            ingress.receive_editor_relay(opening.is_some(), || !stop.load(Ordering::Acquire))?
        else {
            continue;
        };
        let header = match command {
            NativeCommand::PollEditorOpen(actual) => {
                use super::native_audio_editor_wire::{self, EditorReply};
                let reply = if Some(actual) == opening {
                    EditorReply::Pending(actual)
                } else {
                    EditorReply::Outcome(crate::NativeAudioEditorOutcome::Refused(
                        crate::NativeAudioEditorRefusal::OwnerChanged,
                    ))
                };
                native_audio_editor_wire::write_reply(control, reply)
                    .map_err(|error| worker_failed("native editor pending poll", error))?;
                ingress.acknowledge()?;
                continue;
            }
            NativeCommand::PollObservations(crate::NativeAudioObservationConsumption::Preserve) => {
                let result = catch_unwind(AssertUnwindSafe(|| {
                    dsp.observe_editor_source(object, delivery)
                }));
                let success = write_native_object_observation_result(control, result)?;
                ingress.acknowledge()?;
                if !success {
                    return Err(invalid_contract("editor relay preflight failed"));
                }
                continue;
            }
            NativeCommand::Plain(header) if header.kind == CommandKind::PollPending => {
                // Direct processor calls preflight before every PCM block. Read
                // the same pending facts as Process without stopping the relay.
                write_pending_reply(control, dsp.observe_pending()?)?;
                ingress.acknowledge()?;
                continue;
            }
            NativeCommand::Plain(header) if header.kind.is_process() => header,
            _ => {
                return Err(invalid_contract(
                    "unexpected command admitted to editor relay",
                ))
            }
        };
        let (result, pending) = match dsp.process(header, None) {
            Ok((block, pending)) => (Ok(block), pending),
            Err(error) => (Err(error), None),
        };
        let success = write_process_operation_result(control, result, pending)?;
        ingress.acknowledge()?;
        if !success {
            return Err(invalid_contract(
                "PCM relay failed during native editor work",
            ));
        }
    }
    Ok(())
}

struct EditorOpenRelay<'a> {
    profile: &'a crate::NativeWorkerLaneResourceProfile,
    receipt: Box<crate::native_audio_editor::NativeEditorOpenReceipt>,
    projected_view: Option<crate::NativeAudioEditorOpenRequest>,
}

impl<'a> EditorOpenRelay<'a> {
    fn admitted(profile: &'a crate::NativeWorkerLaneResourceProfile) -> Option<Self> {
        profile.editor_open_relay().then(|| Self {
            profile,
            receipt: Box::new(None),
            projected_view: None,
        })
    }
}

fn poll_deferred_editor_open(
    relay: Option<&mut EditorOpenRelay<'_>>,
    binding: crate::NativeAudioObjectBindRequest,
    control: &mut impl Write,
) -> Result<(), AudioProcessorHostError> {
    use crate::{NativeAudioEditorOutcome as Outcome, NativeAudioEditorRefusal as Refusal};
    let outcome = match relay {
        Some(relay)
            if relay.receipt.as_ref().as_ref().is_some_and(|(actual, _)| *actual == binding) =>
        {
            relay.receipt.take().expect("matching editor receipt").1
        }
        Some(_) => Outcome::Refused(Refusal::OwnerChanged),
        None => Outcome::Refused(Refusal::UnsupportedAdapter),
    };
    write_editor_operation_result(control, Ok(Ok(outcome)))?;
    Ok(())
}

fn service_native_main_scope(
    main: &mut dyn super::IsolatedAudioProcessorMainRole,
    dsp: Option<&super::native_worker_processing::NativeDspDispatch<'_>>,
    ingress: &super::native_worker_ingress::NativeCommandIngress<'_>,
    control: &mut (impl Write + Send),
    mut editor: Option<&mut EditorOpenRelay<'_>>,
    observe_after_join: bool,
) -> Result<NativeScopeExit, AudioProcessorHostError> {
    use super::native_worker_command::NativeCommand;
    use super::native_worker_ingress::NATIVE_MAIN_SERVICE_INTERVAL;
    use crate::{NativeAudioEditorOutcome as Outcome, NativeAudioEditorRefusal as Refusal};
    loop {
        let mut service_due = None;
        let prepared = editor.as_deref_mut().and_then(|relay| relay.projected_view.take());
        let projected = prepared.is_some();
        let has_receipt = editor.as_ref().is_some_and(|relay| relay.receipt.is_some());
        let command = if let Some(request) = prepared {
            NativeCommand::BeginEditorOpen(request)
        } else if !observe_after_join
            && !has_receipt
            && editor.is_some()
            && let Some(dsp) = dsp
            && let Some((object, delivery)) = main.attached_editor_source()?
        {
            // The main thread retains the view throughout. A joined-owner
            // command stops this borrow before it can mutate the same object.
            let command =
                with_native_pcm_relay(control, ingress, dsp, object, &delivery, None, || {
                    loop {
                        // Continuous joined-owner polling can keep the ingress
                        // ready. Give the attached view one bounded native turn
                        // before taking the next command from its single slot.
                        main.service_native_main_thread()?;
                        if main.native_editor_close_requested()? {
                            return Ok::<_, AudioProcessorHostError>(None);
                        }
                        if let Some(command) = ingress.receive_attached_editor_owner_command()? {
                            return Ok(Some(command));
                        }
                    }
                })??;
            let Some(command) = command else {
                return Ok(NativeScopeExit::UserCloseRequested);
            };
            command
        } else {
            if !has_receipt {
                main.service_native_main_thread()?;
                if main.native_editor_close_requested()? {
                    return Ok(NativeScopeExit::UserCloseRequested);
                }
            }
            // Share this turn's service budget with DSP. A terminal editor
            // receipt still excludes foreign callbacks until collection.
            let due = std::time::Instant::now() + NATIVE_MAIN_SERVICE_INTERVAL;
            let Some(command) = ingress.receive_until(due)? else {
                continue;
            };
            service_due = (!has_receipt).then_some(due);
            command
        };
        if let NativeCommand::Plain(header) = &command {
            // A normal Process carries its own DSP observation. Only an
            // explicit poll should query the main role for that reply.
            if header.kind == CommandKind::PollConfigurationCohort {
                write_cohort_reply(control, main.native_configuration_cohort()?)?;
                ingress.acknowledge()?;
                continue;
            }
            if header.kind == CommandKind::PollPending {
                write_pending_reply(control, main.pending_reprepare()?)?;
                ingress.acknowledge()?;
                continue;
            }
            if header.kind.is_process() {
                let result = if let Some(dsp) = dsp {
                    match service_due {
                        Some(due) => dsp.process(*header, Some((&mut *main, due))),
                        None => dsp.process(*header, None),
                    }
                } else {
                    Err(main.pending_reprepare()?.map_or_else(
                        || {
                            AudioProcessorHostError::StateEntry(
                                "stopped native owner requires explicit state entry".into(),
                            )
                        },
                        AudioProcessorHostError::ReprepareRequired,
                    ))
                };
                let (result, pending) = match result {
                    Ok((block, pending)) if observe_after_join => {
                        // The decoded slot and shared PCM remain unpublished
                        // until the full owner validates this block after join.
                        return Ok(NativeScopeExit::ObserveCompletedProcess { block, pending });
                    }
                    Ok((block, pending)) => (Ok(block), pending),
                    Err(error) => (Err(error), None),
                };
                if !write_process_operation_result(control, result, pending)? {
                    // No further native mutation or command is admitted after a
                    // failed DSP response. Scope teardown still explicitly joins.
                    ingress.acknowledge()?;
                    return Ok(NativeScopeExit::Completed);
                }
                ingress.acknowledge()?;
                continue;
            }
        }
        if let NativeCommand::PollEditorOpen(binding) = command {
            poll_deferred_editor_open(editor.as_deref_mut(), binding, control)?;
            ingress.acknowledge()?;
            continue;
        }
        if let NativeCommand::BeginEditorOpen(request) = &command {
            if let (Some(relay), Some(dsp)) = (editor.as_deref_mut(), dsp)
                && !has_receipt
            {
                if !request.static_parameter_values().is_empty() {
                    return Ok(NativeScopeExit::OwnerCommand(command));
                }
                if !relay.profile.permits_editor_open_overlap(request.owned_layout()?) {
                    return Err(invalid_contract(
                        "native editor relay title or stack is unreserved",
                    ));
                }
                let binding = request.binding();
                let Some(delivery) = main.native_editor_open_delivery(binding)? else {
                    if projected {
                        return Err(invalid_contract(
                            "native editor owner changed after projection",
                        ));
                    }
                    write_editor_operation_result(
                        control,
                        Ok(Ok(Outcome::Refused(Refusal::OwnerChanged))),
                    )?;
                    ingress.acknowledge()?;
                    continue;
                };
                if !matches!(
                    delivery,
                    crate::NativeAudioAuthorDeliveryState::Preserved
                        | crate::NativeAudioAuthorDeliveryState::Refused(_)
                        | crate::NativeAudioAuthorDeliveryState::AwaitingAcknowledgement { .. }
                ) {
                    return Err(invalid_contract(
                        "editor open requires a non-consuming delivery boundary",
                    ));
                }
                use super::native_audio_editor_wire::{self, EditorReply};
                native_audio_editor_wire::write_reply(control, EditorReply::Pending(binding))
                    .map_err(|error| worker_failed("native editor Begin reply", error))?;
                ingress.acknowledge()?;

                let mut open = || {
                    let outcome =
                        main.open_native_editor_view(request, projected).ok_or_else(|| {
                            invalid_contract("admitted editor relay lacks a view-only main role")
                        })??;
                    if matches!(outcome, Outcome::Opened { .. }) {
                        // The first service of a newly attached native view can
                        // enter foreign GUI work just like the attachment itself.
                        main.service_native_main_thread()?;
                    }
                    Ok::<_, AudioProcessorHostError>(outcome)
                };
                let outcome = if observe_after_join {
                    open()?
                } else {
                    with_native_pcm_relay(
                        control,
                        ingress,
                        dsp,
                        binding.expected_object,
                        &delivery,
                        Some(binding),
                        open,
                    )??
                };
                let cleanup_pending = matches!(outcome, Outcome::ClosePending { .. });
                *relay.receipt = Some((binding, outcome));
                if cleanup_pending {
                    return Ok(NativeScopeExit::RecheckOwner);
                }
            } else {
                if projected {
                    return Err(invalid_contract(
                        "native editor lost its DSP scope after projection",
                    ));
                }
                let refusal = if has_receipt {
                    Refusal::ConfigurationPending
                } else {
                    Refusal::UnsupportedAdapter
                };
                write_editor_operation_result(control, Ok(Ok(Outcome::Refused(refusal))))?;
                ingress.acknowledge()?;
            }
            continue;
        }
        if has_receipt
            && !matches!(
                &command,
                NativeCommand::PollObservations(crate::NativeAudioObservationConsumption::Preserve)
            )
        {
            return Err(invalid_contract(
                "joined-owner command preceded deferred editor receipt",
            ));
        }
        if let NativeCommand::EditorOpen(request) = &command
            && dsp.is_some()
            && request.static_parameter_values().is_empty()
        {
            let result = match catch_unwind(AssertUnwindSafe(|| {
                main.open_native_editor_view(request, false)
            })) {
                Ok(None) => return Ok(NativeScopeExit::OwnerCommand(command)),
                Ok(Some(result)) => Ok(result),
                Err(payload) => Err(payload),
            };
            let cleanup_pending = matches!(
                &result,
                Ok(Ok(crate::NativeAudioEditorOutcome::ClosePending { .. }))
            );
            let success = write_editor_operation_result(control, result)?;
            ingress.acknowledge()?;
            if !success {
                return Ok(NativeScopeExit::Completed);
            }
            if cleanup_pending {
                return Ok(NativeScopeExit::RecheckOwner);
            }
            continue;
        }
        if matches!(
            &command,
            NativeCommand::PollObservations(crate::NativeAudioObservationConsumption::Preserve)
        ) {
            let result = catch_unwind(AssertUnwindSafe(|| {
                // The main role serviced prior serial control writes before
                // this command. No DSP join, flag retirement or log drain occurs.
                let mut observations = main.preserve_native_observations()?;
                observations.pending_reprepare = main.pending_reprepare()?;
                Ok(observations)
            }));
            let success = write_native_object_observation_result(control, result)?;
            ingress.acknowledge()?;
            if !success {
                return Ok(NativeScopeExit::Completed);
            }
            continue;
        }
        if let NativeCommand::PollObservations(
            crate::NativeAudioObservationConsumption::DrainAuthor(binding),
        ) = &command
            && main.native_author_binding_matches(*binding)?
            && let Some(dsp) = dsp
        {
            // The sole slot settles this exact object's control DSP operation
            // before its borrowed processor joins and main captures state.
            // Source refusal stays in the actual source and full-owner reply;
            // it never fabricates PCM or a successful author delivery.
            // A joined command can overtake the next idle pump. Service UI
            // messages before asking DSP to consume the observed input.
            main.service_native_main_thread()?;
            let _source_outcome = dsp.flush_author(main)?;
        }
        return Ok(NativeScopeExit::OwnerCommand(command));
    }
}

fn admit_native_main_role(
    profile: crate::NativeWorkerLaneResourceProfile,
    main: &dyn super::IsolatedAudioProcessorMainRole,
) -> Result<(), AudioProcessorHostError> {
    let [runtime, sdk] = main.allocation_layouts().ok_or_else(|| {
        invalid_contract("native control role cannot report its complete Box layouts")
    })?;
    let prepared = profile.owning_layouts();
    if runtime != prepared.runtime_main_role || sdk != prepared.sdk_main_role {
        return Err(invalid_contract(
            "native control main-role allocation layout changed",
        ));
    }
    // The original lane grant retains its conservative DSP/slot reservation.
    // Only these two main allocations exist in this borrow; no DSP/slot owner
    // or thread is manufactured to satisfy an allocation observation.
    Ok(())
}

fn run_native_command_service(
    processor: &mut dyn IsolatedAudioProcessorWorker,
    control: &mut ControlStream,
    io: &mut WorkerAudioIo,
    ready: &ReadyWire,
) -> Result<(), AudioProcessorHostError> {
    use super::native_worker_ingress::with_native_ingress;
    use super::native_worker_processing::with_processing_scope;
    let profile = processor.native_worker_lane_resources().ok_or_else(|| {
        invalid_contract("scoped native adapter lacks its admitted owning-layout request")
    })?;
    with_native_ingress(
        control,
        io.parameter_ids.len(),
        Some(profile),
        |control, ingress| {
            use super::native_worker_command::NativeCommand;
            let mut ready_sent = false;
            let mut editor = EditorOpenRelay::admitted(&profile);
            loop {
                if processor.native_editor_detach_stage().is_some() {
                    // Canonical attachment failure admits control-only recovery.
                    // Do not dispatch its still-live HWND or start a DSP borrow.
                    // A typed state-entry retry performs the same exact Close
                    // before any restore. Keep its named reply codec and peer
                    // cohort intact while frame-clear cleanup is still pending.
                    let Some(command) = ingress.receive()? else {
                        continue;
                    };
                    if let NativeCommand::PollEditorOpen(binding) = command {
                        poll_deferred_editor_open(editor.as_mut(), binding, control)?;
                        ingress.acknowledge()?;
                        continue;
                    }
                    if editor.as_ref().is_some_and(|relay| relay.receipt.is_some())
                        && !matches!(
                            &command,
                            NativeCommand::PollObservations(
                                crate::NativeAudioObservationConsumption::Preserve
                            )
                        )
                    {
                        return Err(invalid_contract(
                            "cleanup command preceded deferred editor receipt",
                        ));
                    }
                    let cleanup_control = matches!(
                        &command,
                        super::native_worker_command::NativeCommand::EditorClose(_)
                            | super::native_worker_command::NativeCommand::QueryParameter(_, _)
                            | super::native_worker_command::NativeCommand::QueryPortNames(_, _)
                            | super::native_worker_command::NativeCommand::AuthorStateEntry(_)
                            | super::native_worker_command::NativeCommand::PollObservations(_)
                            | super::native_worker_command::NativeCommand::Plain(WorkerCommand {
                                kind: CommandKind::Shutdown,
                                ..
                            })
                    );
                    if !cleanup_control {
                        WorkerResponse::Failed("native attachment cleanup admits only source observation, Close, state-entry retry or Shutdown".to_owned())
                        .write_to(control).map_err(|error| worker_failed("native cleanup Process refusal", error))?;
                        ingress.acknowledge()?;
                        return Ok(());
                    }
                    let success = dispatch_native_owner_with_io(processor, command, control, io)?;
                    ingress.acknowledge()?;
                    if !success {
                        return Ok(());
                    }
                    continue;
                }
                let control_exit = {
                    let role = processor.native_control_only_role()?;
                    if let Some(mut main) = role {
                        if !ready_sent {
                            write_ready_rejected(
                                control,
                                "native owner is control-only before initial DSP readiness".into(),
                            )?;
                            return Ok(());
                        }
                        admit_native_main_role(profile, &*main)?;
                        Some(service_native_main_scope(
                            &mut *main,
                            None,
                            ingress,
                            control,
                            editor.as_mut(),
                            false,
                        )?)
                    } else {
                        None
                    }
                };
                let exit = if let Some(exit) = control_exit {
                    exit
                } else {
                    let observe_after_join = processor.requires_joined_process_observation();
                    let split = processor.split_native_processing()?;
                    let (shared, context) = io.parts();
                    let outcome = with_processing_scope(
                        split,
                        profile,
                        shared,
                        context,
                        |main, dsp| {
                            match (context.render_contract.processing_mode, dsp.scheduling_entry()) {
                    (AudioProcessingMode::Offline, None) => {}
                    (AudioProcessingMode::Realtime, Some(evidence))
                        if evidence.role() == mondrian_audio_scheduling::RealtimeAudioThreadRole::NativeDsp => {}
                    _ => return Err(invalid_contract("native DSP scope readiness does not match its actual processing role")),
                }
                            if !ready_sent {
                                // The parent may not observe Ready until this actual DSP
                                // thread acquired its required scheduling role. No caller
                                // manufactures native entry from the main thread's mode.
                                write_json_frame(control, ready).map_err(|error| {
                                    worker_failed("native scope startup", error)
                                })?;
                                ready_sent = true;
                            }
                            service_native_main_scope(
                                main,
                                Some(dsp),
                                ingress,
                                control,
                                editor.as_mut(),
                                observe_after_join,
                            )
                        },
                    )?;
                    // Actual explicit scheduling restoration is retained in `outcome`.
                    // A later readiness/exit wire contract must carry these facts to
                    // the parent before claiming its native RT qualification.
                    let _scheduling_exit = outcome.scheduling_exit;
                    outcome.value
                };
                match exit {
                    NativeScopeExit::Completed => return Ok(()),
                    NativeScopeExit::ObserveCompletedProcess { block, pending } => {
                        let result = processor.observe_joined_process().map(|()| block);
                        let pending = processor.pending_reprepare().or(pending);
                        let success = write_process_operation_result(control, result, pending)?;
                        ingress.acknowledge()?;
                        if !success {
                            return Ok(());
                        }
                    }
                    NativeScopeExit::RecheckOwner => continue,
                    NativeScopeExit::UserCloseRequested => {
                        // This is an observed native window event, not a second
                        // command queue or a synthetic author End gesture. The
                        // same actual view/parent are removed only after DSP join.
                        match processor.service_native_editor_close_request()? {
                            crate::NativeAudioEditorOutcome::Closed { .. }
                            | crate::NativeAudioEditorOutcome::ClosePending {
                                stage: crate::NativeAudioEditorCloseStage::ClearHostFrame,
                                ..
                            } => {}
                            _ => return Err(invalid_contract(
                                "native Close source intent did not settle this actual attachment",
                            )),
                        }
                    }
                    NativeScopeExit::OwnerCommand(NativeCommand::BeginEditorOpen(request)) => {
                        let relay = editor
                            .as_mut()
                            .ok_or_else(|| invalid_contract("missing editor relay"))?;
                        let prepared = catch_unwind(AssertUnwindSafe(|| {
                            processor.prepare_native_editor_projection(&request)
                        }));
                        match prepared {
                            Ok(Ok(None)) => {
                                // Reborrow the same DSP/main object before acknowledging.
                                // The reader still owns this command slot. Only the title
                                // is retained when the following command can be decoded.
                                relay.projected_view = Some(request.into_view_only());
                            }
                            other => {
                                let outcome = other.map(|result| {
                                    result.and_then(|value| {
                                        value.ok_or_else(|| {
                                            invalid_contract("missing editor projection outcome")
                                        })
                                    })
                                });
                                let success = write_editor_operation_result(control, outcome)?;
                                ingress.acknowledge()?;
                                if !success {
                                    return Ok(());
                                }
                            }
                        }
                    }
                    NativeScopeExit::OwnerCommand(command) => {
                        let success =
                            dispatch_native_owner_with_io(processor, command, control, io)?;
                        ingress.acknowledge()?;
                        if !success {
                            return Ok(());
                        }
                    }
                }
            }
        },
    )
}

#[cfg(test)]
mod native_control_scope_tests;

#[cfg(test)]
mod native_resident_owner_tests;

#[cfg(test)]
mod inline_dispatch_contracts {
    use super::super::native_configuration_control::{
        NativeConfigurationControlRequest, NativeRequestCohort,
    };
    use super::super::native_configuration_seed::{
        NativeConfigurationSeedRequest, NativeConfigurationSeedTicket,
    };
    use super::super::{NativeConfigurationFormat, NativeConfigurationSeedRefusal};
    use super::*;
    use sha2::{Digest, Sha256};
    use std::net::TcpListener;
    use std::num::NonZeroU64;
    use std::time::Duration;

    #[derive(Default)]
    struct RecordingWorker {
        entered: Vec<i64>,
        processed: Vec<(i64, i64)>,
        staged: usize,
        committed: usize,
    }

    impl IsolatedAudioProcessorWorker for RecordingWorker {
        fn execution_contract(&self) -> crate::AudioProcessorExecutionContract {
            crate::AudioProcessorExecutionContract::new(
                0,
                crate::AudioProcessorTail::None,
                true,
                true,
                true,
                0,
            )
            .expect("contract")
        }
        fn auxiliary_input_contract(&self) -> crate::AudioProcessorAuxiliaryInputContract {
            crate::AudioProcessorAuxiliaryInputContract::default()
        }
        fn enter_state(&mut self, start_sample: i64) -> Result<(), AudioProcessorHostError> {
            self.entered.push(start_sample);
            Ok(())
        }
        fn process(
            &mut self,
            mut block: IsolatedAudioProcessorWorkerBlock<'_>,
        ) -> Result<(), AudioProcessorHostError> {
            self.processed.push((block.start_sample(), block.execution_start_sample()));
            block.main_interleaved().fill(0.375);
            Ok(())
        }
        fn stage_native_configuration_seed(
            &mut self,
            _: super::super::NativeConfigurationOwnedSeed,
        ) -> Result<super::super::NativeConfigurationSeedOutcome, AudioProcessorHostError> {
            self.staged += 1;
            Ok(super::super::NativeConfigurationSeedOutcome::Refused(
                NativeConfigurationSeedRefusal::UnsupportedAdapter,
            ))
        }
        fn commit_native_configuration_seed(
            &mut self,
            _: NativeConfigurationSeedTicket,
        ) -> Result<super::super::NativeConfigurationSeedOutcome, AudioProcessorHostError> {
            self.committed += 1;
            Ok(super::super::NativeConfigurationSeedOutcome::Refused(
                NativeConfigurationSeedRefusal::UnsupportedAdapter,
            ))
        }
    }

    #[test]
    fn native_inline_dispatch_correlates_real_socket_controls_and_preserves_same_processor() {
        use super::super::native_configuration_seed_wire::{read_reply, SeedReply};
        use super::super::native_worker_command::decode;
        let listener = TcpListener::bind("127.0.0.1:0").expect("test listener");
        let mut parent = TcpStream::connect(listener.local_addr().expect("bound address"))
            .expect("one control connection");
        let (mut child, _) = listener.accept().expect("accepted control connection");
        for socket in [&parent, &child] {
            socket.set_read_timeout(Some(Duration::from_secs(2))).expect("test deadline");
        }
        let contract = AudioRenderContract {
            sample_rate: 48_000,
            channel_layout: mondrian_core::AudioChannelLayout::Mono,
            max_block_frames: 2,
            processing_mode: AudioProcessingMode::Offline,
            processor_session_scratch_budget_bytes: 0,
            public_output_lookahead_budget_frames: 0,
            compensation_delay_scratch_budget_bytes: 0,
        };
        let auxiliary = crate::AudioProcessorAuxiliaryInputContract::default();
        let note_input_contract = crate::AudioProcessorNoteInputContract::default();
        let layout = SharedBlockLayout::uniform(2, 1, 0, 0).expect("exact shared extent");
        let context = WorkerProcessContext {
            prepared_musical_timeline: None,
            auxiliary_outputs: &crate::AudioProcessorAuxiliaryOutputContract::default(),
            layout,
            auxiliary_inputs: &auxiliary,
            note_input_contract: &note_input_contract,
            parameter_ids: &[],
            render_contract: contract,
        };
        let mut storage = vec![0_u64; layout.total_bytes.div_ceil(size_of::<u64>())];
        let shared: &mut [u8] = bytemuck::cast_slice_mut(&mut storage);
        let mut worker = RecordingWorker::default();
        for (kind, start_sample, frames) in [
            (CommandKind::EnterState, -11, 0),
            (CommandKind::Process, -11, 2),
            (
                CommandKind::ProcessAt { execution_start_sample: -9 },
                -11,
                2,
            ),
            (CommandKind::PollPending, 0, 0),
        ] {
            WorkerCommand {
                transport_activity: None,
                kind,
                start_sample,
                frames,
                event_count: 0,
                note_count: 0,
            }
            .write_to(&mut parent)
            .expect("real request");
            let command = decode(&mut child, 0).expect("single decoder");
            assert!(dispatch_native_owner_command(
                &mut worker,
                command,
                &mut child,
                shared,
                context
            )
            .expect("inline consumer"));
            assert_eq!(
                WorkerResponse::read_from(&mut parent).expect("exact correlated response"),
                WorkerResponse::Completed
            );
        }
        assert_eq!(worker.entered, [-11]);
        assert_eq!(worker.processed, [(-11, -11), (-11, -9)]);
        assert_eq!(
            bytemuck::cast_slice::<u8, f32>(&shared[..8]),
            &[0.375, 0.375]
        );
        WorkerCommand {
            transport_activity: None,
            kind: CommandKind::PollConfigurationCohort,
            start_sample: 0,
            frames: 0,
            event_count: 0,
            note_count: 0,
        }
        .write_to(&mut parent)
        .expect("pure query");
        let command = decode(&mut child, 0).expect("pure query decoder");
        assert!(
            dispatch_native_owner_command(&mut worker, command, &mut child, shared, context)
                .expect("pure query consumer")
        );
        assert_eq!(
            super::super::native_configuration_wire::read_cohort_reply(&mut parent)
                .expect("same query codec"),
            None
        );

        let bytes = [7, 3, 1];
        let ticket = NativeConfigurationSeedTicket {
            serviced_cohort: NativeRequestCohort::new(
                1,
                mondrian_core::NativeAudioReprepareRequest::ClapRestart,
            )
            .expect("cohort"),
            control_token: NonZeroU64::new(17).expect("token"),
            observed_contract: worker.execution_contract(),
            format: NativeConfigurationFormat::ClapState,
            configuration_bytes: bytes.len(),
            configuration_sha256: Sha256::digest(bytes).into(),
            vst3_tuning_channels: None,
        };
        let control = NativeConfigurationControlRequest {
            expected_cohort: ticket.serviced_cohort,
            control_token: ticket.control_token,
            canonical_constant_values: &[],
            configuration_limit_bytes: 32,
            control_buffer_grant_bytes: 64,
        };
        WorkerCommand {
            transport_activity: None,
            kind: CommandKind::ServiceConfiguration,
            start_sample: 0,
            frames: 0,
            event_count: 0,
            note_count: 0,
        }
        .write_to(&mut parent)
        .expect("control request header");
        super::super::native_configuration_wire::write_request(&mut parent, &control)
            .expect("control request body");
        let command = decode(&mut child, 0).expect("owned exact control");
        assert!(
            dispatch_native_owner_command(&mut worker, command, &mut child, shared, context)
                .expect("safe capability refusal keeps owner")
        );
        assert!(matches!(
            super::super::native_configuration_wire::read_reply(&mut parent, &control)
                .expect("control correlated reply"),
            super::super::native_configuration_wire::ControlReply::Outcome(
                super::super::NativeConfigurationControlOutcome::CapabilityRefused(
                    super::super::NativeConfigurationRefusal::UnsupportedAdapter
                )
            )
        ));
        WorkerCommand {
            transport_activity: None,
            kind: CommandKind::StageConfigurationSeed,
            start_sample: 0,
            frames: 0,
            event_count: 0,
            note_count: 0,
        }
        .write_to(&mut parent)
        .expect("stage header");
        super::super::native_configuration_seed_wire::write_stage(
            &mut parent,
            &NativeConfigurationSeedRequest {
                ticket,
                configuration: &bytes,
                seed_capacity_grant_bytes: 1,
            },
        )
        .expect("below-size grant remains a typed resource refusal");
        let command = decode(&mut child, 0).expect("consumed refused stage");
        assert!(
            dispatch_native_owner_command(&mut worker, command, &mut child, shared, context)
                .expect("refusal retains native worker")
        );
        assert!(matches!(
            read_reply(&mut parent, ticket, 1).expect("exact refusal reply"),
            SeedReply::Outcome(super::super::NativeConfigurationSeedOutcome::Refused(
                NativeConfigurationSeedRefusal::BufferGrantExceeded
            ))
        ));
        assert_eq!(
            worker.staged, 0,
            "decoder refusal cannot dispatch a phantom native stage"
        );
        WorkerCommand {
            transport_activity: None,
            kind: CommandKind::CommitConfigurationSeed,
            start_sample: 0,
            frames: 0,
            event_count: 0,
            note_count: 0,
        }
        .write_to(&mut parent)
        .expect("next exact commit header");
        super::super::native_configuration_seed_wire::write_commit(&mut parent, ticket)
            .expect("next exact commit body");
        let command = decode(&mut child, 0).expect("framing survives consumed refusal");
        assert!(
            dispatch_native_owner_command(&mut worker, command, &mut child, shared, context)
                .expect("safe unsupported commit")
        );
        assert!(matches!(
            read_reply(&mut parent, ticket, 32).expect("commit correlated reply"),
            SeedReply::Outcome(super::super::NativeConfigurationSeedOutcome::Refused(
                NativeConfigurationSeedRefusal::UnsupportedAdapter
            ))
        ));
        assert_eq!(worker.committed, 1);
        WorkerCommand {
            transport_activity: None,
            kind: CommandKind::Shutdown,
            start_sample: 0,
            frames: 0,
            event_count: 0,
            note_count: 0,
        }
        .write_to(&mut parent)
        .expect("shutdown request");
        let command = decode(&mut child, 0).expect("shutdown decoder");
        assert!(
            !dispatch_native_owner_command(&mut worker, command, &mut child, shared, context)
                .expect("matched shutdown closes sole loop")
        );
        assert_eq!(
            WorkerResponse::read_from(&mut parent)
                .expect("shutdown completed before owner release"),
            WorkerResponse::Completed
        );
        assert_eq!(worker.entered, [-11]);
        assert_eq!(worker.processed, [(-11, -11), (-11, -9)]);
    }
}

#[cfg(test)]
mod note_process_contracts {
    use super::*;
    use crate::{
        AudioNoteEndEvent, AudioNoteEvent, AudioNoteExecutionLimits, AudioNoteInputPayload,
        AudioProcessorNoteInputContract, AudioProcessorNoteInputPort,
    };

    fn render() -> AudioRenderContract {
        AudioRenderContract {
            sample_rate: 48_000,
            channel_layout: mondrian_core::AudioChannelLayout::Mono,
            max_block_frames: 2,
            processing_mode: AudioProcessingMode::Offline,
            processor_session_scratch_budget_bytes: 0,
            public_output_lookahead_budget_frames: 0,
            compensation_delay_scratch_budget_bytes: 0,
        }
    }

    fn notes(input: usize, output: usize) -> AudioProcessorNoteInputContract {
        let contract = AudioProcessorNoteInputContract {
            ports: vec![AudioProcessorNoteInputPort {
                completion: crate::AudioNoteCompletionPolicy::NativeEnd,
                supports_pressure: true,
                supports_choke: true,
                channel_input: crate::AudioChannelInput::Unsupported,
                tuning_channels: 0,
                channel_count: 16,
                port_key: "main-notes".to_owned(),
                native_id: 27,
                native_index: 0,
            }],
            limits: AudioNoteExecutionLimits {
                input_events: input,
                output_ends: output,
                retained_records: 2,
                live_voices: 2,
            },
        };
        contract.validate().unwrap();
        contract
    }

    fn command(count: u32) -> WorkerCommand {
        WorkerCommand {
            transport_activity: None,
            kind: CommandKind::Process,
            start_sample: -3,
            frames: 2,
            event_count: 0,
            note_count: count,
        }
    }

    fn packed() -> SharedNoteEvent {
        SharedNoteEvent::capture(
            AudioNoteEvent {
                ump_group: 0,
                sample_offset: 0,
                payload: crate::AudioNoteInputPayload::On(-0.0),
                port_index: 0,
                channel: 4,
                key: 60,
                native_note_id: 7,
            },
            2,
            1,
        )
        .unwrap()
    }

    fn put_notes(shared: &mut [u8], layout: SharedBlockLayout, events: &[SharedNoteEvent]) {
        let end = layout.note_events_offset + std::mem::size_of_val(events);
        let target: &mut [SharedNoteEvent] =
            bytemuck::cast_slice_mut(&mut shared[layout.note_events_offset..end]);
        target.copy_from_slice(events);
    }

    #[test]
    fn worker_notes_preserve_exact_input_bits_and_copy_end_after_actual_return() {
        let contract = notes(3, 2);
        let auxiliary = crate::AudioProcessorAuxiliaryInputContract::default();
        let layout = SharedBlockLayout::uniform(2, 1, 0, 0).unwrap().with_notes(3, 2).unwrap();
        let context = WorkerProcessContext {
            prepared_musical_timeline: None,
            auxiliary_outputs: &crate::AudioProcessorAuxiliaryOutputContract::default(),
            layout,
            auxiliary_inputs: &auxiliary,
            note_input_contract: &contract,
            parameter_ids: &[],
            render_contract: render(),
        };
        let mut storage = vec![0_u64; layout.total_bytes / 8];
        let shared = bytemuck::cast_slice_mut(&mut storage);
        let on = packed();
        let off = SharedNoteEvent {
            kind: 0,
            value: f64::from_bits(0x3fd3_3333_3333_3335),
            ..on
        };
        let pressure_value = f64::from_bits(0x3fd5_5555_5555_5556);
        let pressure = SharedNoteEvent::capture(
            AudioNoteEvent {
                payload: AudioNoteInputPayload::Pressure(pressure_value),
                ..on.decode().unwrap()
            },
            2,
            1,
        )
        .unwrap();
        put_notes(shared, layout, &[off, on, pressure]);
        let ended = AudioNoteEndEvent {
            native_note_id: 7,
            port_index: -1,
            channel: -1,
            key: -1,
            flags: 3,
        };
        let mut calls = 0;
        let result = context
            .process(
                |mut block| {
                    calls += 1;
                    assert_eq!(block.note_input_contract(), &contract);
                    let events: Vec<_> =
                        block.performance_events().map(|event| event.note().unwrap()).collect();
                    assert_eq!(events.len(), 3);
                    assert_eq!(events[0].payload, AudioNoteInputPayload::Off(off.value));
                    assert_eq!(events[0].payload.value().to_bits(), 0x3fd3_3333_3333_3335);
                    assert_eq!(events[1].payload, AudioNoteInputPayload::On(-0.0));
                    assert_eq!(events[1].payload.value().to_bits(), (-0.0_f64).to_bits());
                    assert_eq!(
                        events[2],
                        AudioNoteEvent {
                            payload: AudioNoteInputPayload::Pressure(pressure_value),
                            ..events[1]
                        }
                    );
                    assert_eq!(
                        (
                            events[1].port_index,
                            events[1].channel,
                            events[1].key,
                            events[1].native_note_id
                        ),
                        (0, 4, 60, 7)
                    );
                    assert!(block.try_push_note_end(ended));
                    block.main_interleaved().fill(0.75);
                    Ok(())
                },
                shared,
                command(3),
            )
            .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(
            result,
            WorkerProcessCompletion { note_end_count: Some(1), tail: None }
        );
        let copied: &[SharedNoteEnd] =
            bytemuck::cast_slice(&shared[layout.note_ends_offset..layout.note_ends_offset + 16]);
        assert_eq!(copied[0].reserved, 0);
        assert_eq!(copied[0].realize(1).unwrap(), ended);
        let main: &[f32] = bytemuck::cast_slice(&shared[..8]);
        assert_eq!(main, &[0.75, 0.75]);
    }

    #[test]
    fn admitted_channel_width_and_zero_end_contract_guard_the_actual_process_context() {
        let mut contract = notes(2, 1);
        contract.ports[0].completion = crate::AudioNoteCompletionPolicy::SuccessfulOffBlock;
        contract.ports[0].channel_count = 4;
        contract.limits.output_ends = 0;
        contract.limits.live_voices = 0;
        contract.validate().unwrap();
        let auxiliary = crate::AudioProcessorAuxiliaryInputContract::default();
        let outputs = crate::AudioProcessorAuxiliaryOutputContract::default();
        let layout = SharedBlockLayout::uniform(2, 1, 0, 0).unwrap().with_notes(2, 0).unwrap();
        let context = WorkerProcessContext {
            prepared_musical_timeline: None,
            auxiliary_outputs: &outputs,
            layout,
            auxiliary_inputs: &auxiliary,
            note_input_contract: &contract,
            parameter_ids: &[],
            render_contract: render(),
        };
        let mut storage = vec![0_u64; layout.total_bytes / 8];
        let shared: &mut [u8] = bytemuck::cast_slice_mut(&mut storage);
        bytemuck::cast_slice_mut::<u8, f32>(&mut shared[..8]).copy_from_slice(&[5.0, 6.0]);
        put_notes(shared, layout, &[packed()]); // channel 4 is scalar-valid but not admitted.
        let mut calls = 0;
        assert!(context
            .process(
                |_| {
                    calls += 1;
                    Ok(())
                },
                shared,
                command(1)
            )
            .is_err());
        assert_eq!(calls, 0);
        assert_eq!(bytemuck::cast_slice::<u8, f32>(&shared[..8]), &[5.0, 6.0]);
        put_notes(
            shared,
            layout,
            &[SharedNoteEvent { channel: 3, ..packed() }],
        );
        assert_eq!(
            context
                .process(
                    |block| {
                        calls += 1;
                        assert_eq!(
                            block.performance_events().next().unwrap().note().unwrap().channel,
                            3
                        );
                        Ok(())
                    },
                    shared,
                    command(1)
                )
                .unwrap(),
            WorkerProcessCompletion { note_end_count: Some(0), tail: None }
        );
        assert_eq!(calls, 1);
        assert!(context
            .process(
                |mut block| {
                    calls += 1;
                    assert!(!block.try_push_note_end(AudioNoteEndEvent {
                        native_note_id: 7,
                        port_index: 0,
                        channel: 3,
                        key: 60,
                        flags: 0,
                    }));
                    Ok(()) // Ignoring the false callback cannot produce success/Off credit.
                },
                shared,
                command(1)
            )
            .is_err());
        assert_eq!(calls, 2);
    }

    #[test]
    fn worker_preserves_expressions_and_generated_on_off_at_the_same_sample() {
        use super::super::clap_note_input_contract::{
            ClapNoteDialect, ClapNotePorts, ClapNoteRoute,
        };
        use super::super::clap_parameter_events::ClapInputEvents;
        use clack_host::events::event_types::{
            NoteExpressionEvent, NoteExpressionType, NoteOffEvent, NoteOnEvent,
        };

        let batch_size = 4;
        let base = packed().decode().unwrap();
        let mut contract = notes(batch_size, 1);
        contract.ports[0].tuning_channels = 1 << base.channel;
        contract.validate().unwrap();
        let auxiliary = crate::AudioProcessorAuxiliaryInputContract::default();
        let layout = SharedBlockLayout::uniform(2, 1, 0, 0)
            .unwrap()
            .with_notes(batch_size, 1)
            .unwrap();
        let context = WorkerProcessContext {
            prepared_musical_timeline: None,
            auxiliary_outputs: &crate::AudioProcessorAuxiliaryOutputContract::default(),
            layout,
            auxiliary_inputs: &auxiliary,
            note_input_contract: &contract,
            parameter_ids: &[],
            render_contract: render(),
        };
        let mut storage = vec![0_u64; layout.total_bytes / 8];
        let shared = bytemuck::cast_slice_mut(&mut storage);
        let generated_on = AudioNoteEvent { native_note_id: 8, ..base };
        let tuning_value = -7.125_f64;
        let expected = [
            AudioNoteEvent {
                payload: AudioNoteInputPayload::Pressure(0.5),
                ..base
            },
            generated_on,
            AudioNoteEvent {
                payload: AudioNoteInputPayload::Tuning(tuning_value),
                ..generated_on
            },
            AudioNoteEvent {
                payload: AudioNoteInputPayload::Off(0.25),
                ..generated_on
            },
        ];
        let packed = expected.map(|event| SharedNoteEvent::capture(event, 2, 1).unwrap());
        put_notes(shared, layout, &packed);
        let routes = [ClapNoteRoute { index: 0, dialect: ClapNoteDialect::Native }];
        let ports = ClapNotePorts { prepared: &contract.ports, routes: &routes };
        let mut input = ClapInputEvents::try_with_note_capacity(0, packed.len()).unwrap();
        context.process(
            |block| {
                assert!(block.performance_events().map(|event| event.note().unwrap()).eq(expected));
                crate::processor_isolation::clap_worker::parameter_allocation_tests::assert_no_host_allocations(|| {
                    for event in block.performance_events() {
                        assert!(input.try_push_note(event.note().unwrap(), 2, ports, &[]));
                    }
                    input.sort();
                });
                let events = input.as_input();
                let pressure = events.get(0).unwrap().as_event::<NoteExpressionEvent>().unwrap();
                let on = events.get(1).unwrap().as_event::<NoteOnEvent>().unwrap();
                let tuning = events.get(2).unwrap().as_event::<NoteExpressionEvent>().unwrap();
                let off = events.get(3).unwrap().as_event::<NoteOffEvent>().unwrap();
                assert_eq!(pressure.as_raw().note_id, base.native_note_id);
                assert_eq!(on.as_raw().note_id, generated_on.native_note_id);
                assert_eq!(tuning.as_raw().note_id, generated_on.native_note_id);
                assert_eq!(tuning.as_raw().header.time, generated_on.sample_offset);
                assert_eq!(tuning.as_raw().expression_id, NoteExpressionType::Tuning as i32);
                assert_eq!(tuning.as_raw().value.to_bits(), tuning_value.to_bits());
                assert_eq!(off.as_raw().note_id, generated_on.native_note_id);
                Ok(())
            },
            shared,
            command(batch_size as u32),
        ).unwrap();
    }

    #[test]
    fn invalid_input_notes_never_call_processor_or_change_pcm() {
        let contract = notes(2, 1);
        let auxiliary = crate::AudioProcessorAuxiliaryInputContract::default();
        let layout = SharedBlockLayout::uniform(2, 1, 0, 0).unwrap().with_notes(2, 1).unwrap();
        let context = WorkerProcessContext {
            prepared_musical_timeline: None,
            auxiliary_outputs: &crate::AudioProcessorAuxiliaryOutputContract::default(),
            layout,
            auxiliary_inputs: &auxiliary,
            note_input_contract: &contract,
            parameter_ids: &[],
            render_contract: render(),
        };
        let mut storage = vec![0_u64; layout.total_bytes / 8];
        let shared: &mut [u8] = bytemuck::cast_slice_mut(&mut storage);
        let canonical = packed();
        let invalid = [
            SharedNoteEvent { kind: u8::MAX, ..canonical },
            SharedNoteEvent { sample_offset: 2, ..canonical },
            SharedNoteEvent { native_id: -1, ..canonical },
            SharedNoteEvent { port_index: -1, ..canonical },
            SharedNoteEvent { channel: 16, ..canonical },
            SharedNoteEvent { ump_group: 16, ..canonical },
            SharedNoteEvent { key: 128, ..canonical },
            SharedNoteEvent { value: f64::NAN, ..canonical },
        ];
        for event in invalid {
            bytemuck::cast_slice_mut::<u8, f32>(&mut shared[..8]).copy_from_slice(&[5.0, 6.0]);
            put_notes(shared, layout, &[event]);
            let mut calls = 0;
            assert!(context
                .process(
                    |_| {
                        calls += 1;
                        Ok(())
                    },
                    shared,
                    command(1)
                )
                .is_err());
            assert_eq!(calls, 0);
            assert_eq!(bytemuck::cast_slice::<u8, f32>(&shared[..8]), &[5.0, 6.0]);
        }
        put_notes(
            shared,
            layout,
            &[SharedNoteEvent { sample_offset: 1, ..canonical }, canonical],
        );
        let mut calls = 0;
        assert!(context
            .process(
                |_| {
                    calls += 1;
                    Ok(())
                },
                shared,
                command(2)
            )
            .is_err());
        assert!(context
            .process(
                |_| {
                    calls += 1;
                    Ok(())
                },
                shared,
                command(3)
            )
            .is_err());
        assert_eq!(calls, 0);
        assert_eq!(bytemuck::cast_slice::<u8, f32>(&shared[..8]), &[5.0, 6.0]);
    }

    #[test]
    fn ignored_note_end_overflow_or_invalid_push_remains_hard_failure() {
        let contract = notes(1, 1);
        let auxiliary = crate::AudioProcessorAuxiliaryInputContract::default();
        let layout = SharedBlockLayout::uniform(2, 1, 0, 0).unwrap().with_notes(1, 1).unwrap();
        let context = WorkerProcessContext {
            prepared_musical_timeline: None,
            auxiliary_outputs: &crate::AudioProcessorAuxiliaryOutputContract::default(),
            layout,
            auxiliary_inputs: &auxiliary,
            note_input_contract: &contract,
            parameter_ids: &[],
            render_contract: render(),
        };
        let mut storage = vec![0_u64; layout.total_bytes / 8];
        let shared: &mut [u8] = bytemuck::cast_slice_mut(&mut storage);
        let end = AudioNoteEndEvent {
            native_note_id: 7,
            port_index: 0,
            channel: 4,
            key: 60,
            flags: 0,
        };
        let mut calls = 0;
        assert!(context
            .process(
                |mut block| {
                    calls += 1;
                    assert!(block.try_push_note_end(end));
                    assert!(!block.try_push_note_end(end));
                    assert!(!block.try_push_note_end(end)); // refusal cannot be cleared
                    Ok(()) // hostile/buggy adapter ignores the failed callback
                },
                shared,
                command(0)
            )
            .is_err());
        assert_eq!(calls, 1);
        assert!(context
            .process(
                |mut block| {
                    assert!(
                        !block.try_push_note_end(AudioNoteEndEvent { native_note_id: -1, ..end })
                    );
                    assert!(!block.try_push_note_end(end));
                    Err(AudioProcessorHostError::ReprepareRequired(
                        crate::NativeObservedRequest::RequestOnly(
                            mondrian_core::NativeAudioReprepareRequest::ClapRestart,
                        ),
                    ))
                },
                shared,
                command(0)
            )
            .is_err_and(|error| !matches!(error, AudioProcessorHostError::ReprepareRequired(_))));
        // A subsequent actual operation starts with its own zero count/latch;
        // this pure Context is not a running/poisoned parent processor instance.
        assert_eq!(
            context
                .process(
                    |mut block| {
                        assert!(block.try_push_note_end(end));
                        Ok(())
                    },
                    shared,
                    command(0)
                )
                .unwrap()
                .note_end_count,
            Some(1)
        );
    }

    #[test]
    fn note_region_extent_or_alignment_refuses_before_native_call() {
        let contract = notes(1, 1);
        let auxiliary = crate::AudioProcessorAuxiliaryInputContract::default();
        let layout = SharedBlockLayout::uniform(2, 1, 0, 0).unwrap().with_notes(1, 1).unwrap();
        let context = WorkerProcessContext {
            prepared_musical_timeline: None,
            auxiliary_outputs: &crate::AudioProcessorAuxiliaryOutputContract::default(),
            layout,
            auxiliary_inputs: &auxiliary,
            note_input_contract: &contract,
            parameter_ids: &[],
            render_contract: render(),
        };
        let mut storage = vec![0_u64; layout.total_bytes / 8 + 1];
        let bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut storage);
        let mut calls = 0;
        assert!(context
            .process(
                |_| {
                    calls += 1;
                    Ok(())
                },
                &mut bytes[..layout.total_bytes - 1],
                command(0)
            )
            .is_err());
        let misaligned = &mut bytes[1..layout.total_bytes + 1];
        let before = misaligned.to_vec();
        assert!(context
            .process(
                |_| {
                    calls += 1;
                    Ok(())
                },
                misaligned,
                command(0)
            )
            .is_err());
        assert_eq!(calls, 0);
        assert_eq!(misaligned, before.as_slice());
    }

    #[test]
    fn empty_note_contract_keeps_legacy_completion_and_rejects_any_note_count() {
        let contract = AudioProcessorNoteInputContract::default();
        let auxiliary = crate::AudioProcessorAuxiliaryInputContract::default();
        let layout = SharedBlockLayout::uniform(2, 1, 0, 0).unwrap().with_notes(0, 0).unwrap();
        assert_eq!(layout.total_bytes, 8);
        let context = WorkerProcessContext {
            prepared_musical_timeline: None,
            auxiliary_outputs: &crate::AudioProcessorAuxiliaryOutputContract::default(),
            layout,
            auxiliary_inputs: &auxiliary,
            note_input_contract: &contract,
            parameter_ids: &[],
            render_contract: render(),
        };
        let mut storage = vec![0_u64; 1];
        let shared = bytemuck::cast_slice_mut(&mut storage);
        assert_eq!(
            context
                .process(
                    |mut block| {
                        assert!(block.note_input_contract().ports.is_empty());
                        assert_eq!(block.performance_events().count(), 0);
                        block.main_interleaved().fill(0.375);
                        Ok(())
                    },
                    shared,
                    command(0)
                )
                .unwrap(),
            WorkerProcessCompletion { note_end_count: None, tail: None }
        );
        assert_eq!(
            bytemuck::cast_slice::<u8, f32>(&shared[..8]),
            &[0.375, 0.375]
        );
        let mut calls = 0;
        assert!(context
            .process(
                |_| {
                    calls += 1;
                    Ok(())
                },
                shared,
                command(1)
            )
            .is_err());
        assert_eq!(calls, 0);
        assert!(context
            .process(
                |mut block| {
                    assert!(!block.try_push_note_end(AudioNoteEndEvent {
                        native_note_id: 0,
                        port_index: -1,
                        channel: -1,
                        key: -1,
                        flags: 0
                    }));
                    Ok(())
                },
                shared,
                command(0)
            )
            .is_err());
    }
}
