//! Plan-time processor resolution and Session-owned callback dispatch.

mod generated_notes;
pub(crate) mod host_output_fader;
pub(crate) mod native_author;
pub(crate) mod native_reprepare;
mod note_ledger;
mod notes;
pub(crate) mod state_entry;

use self::note_ledger::LedgerOrigin;
use crate::processor_parameters::{prepare_parameter_event_batch, ProcessorParameterEventScratch};
use crate::render::AudioExecutionBlock;
use crate::schedule::{
    PreparedAudioSchedule, PreparedProcessor, PreparedProcessorAuxiliaryBus, PreparedRack,
    PreparedSidechainBinding,
};
#[cfg(test)]
use crate::AudioParameterEvent;
use crate::{delay::FixedDelayLine, dsp};
use crate::{
    AudioExecutionError, AudioKernelBackend, AudioProcessor, AudioProcessorAudioIo,
    AudioProcessorAuxiliaryInputContract, AudioProcessorExecutionContract, AudioProcessorFactory,
    AudioProcessorHostError, AudioProcessorInputBus, AudioProcessorMainAndInputBuses,
    AudioProcessorOccurrence, AudioProcessorOccurrenceOwner, AudioProcessorPrepareRequest,
    AudioProcessorProcessContext, AudioProcessorResolver, AudioRenderContract, AudioRenderRequest,
    AudioStateEntry, BuiltInAudioProcessorResolver,
};
#[cfg(test)]
use mondrian_core::ParameterId;
use mondrian_core::{AudioChannelLayout, AudioSampleRate};
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct PreparedProcessorFactoryBinding {
    contract: AudioProcessorExecutionContract,
    parameter_event_capacity: Option<usize>,
    auxiliary_inputs: AudioProcessorAuxiliaryInputContract,
    auxiliary_outputs: crate::AudioProcessorAuxiliaryOutputContract,
    note_inputs: crate::AudioProcessorNoteInputContract,
    factory: Arc<dyn AudioProcessorFactory>,
}

impl PreparedProcessorFactoryBinding {
    pub(crate) fn resolve(
        resolver: &dyn AudioProcessorResolver,
        request: AudioProcessorPrepareRequest<'_>,
    ) -> Result<Self, AudioProcessorHostError> {
        if let Some(registrar) = request.native_child_settlement_registrar() {
            mark_unavailable_if_native_forwarding_unknown(registrar, || {
                resolver.native_child_settlement_requirement()
            });
        }
        let render_contract = request.render_contract();
        let required_parameter_events = request.parameter_event_capacity()?;
        let mode = render_contract.processing_mode;
        let factory = isolate_adapter_call("resolution", || resolver.prepare(request))?;
        let contract =
            isolate_adapter_value("execution-contract query", || factory.execution_contract())?;
        let parameter_event_capacity =
            isolate_adapter_value("parameter-event capacity query", || {
                factory.parameter_event_capacity()
            })?;
        if parameter_event_capacity.is_some_and(|capacity| capacity < required_parameter_events) {
            return Err(AudioProcessorHostError::InvalidContract(
                "processor event storage is smaller than its preparation request".to_owned(),
            ));
        }
        let auxiliary_inputs = isolate_adapter_value("auxiliary-input contract query", || {
            factory.auxiliary_input_contract()
        })?;
        auxiliary_inputs.validate_keys()?;
        let auxiliary_outputs = isolate_adapter_value("auxiliary-output contract query", || {
            factory.auxiliary_output_contract()
        })?;
        auxiliary_outputs.validate_keys()?;
        let note_inputs = isolate_adapter_value("Note input contract query", || {
            factory.note_input_contract()
        })?;
        note_inputs.validate()?;
        if !contract.admits(mode) {
            return Err(AudioProcessorHostError::InvalidContract(format!(
                "processor does not admit {mode:?} execution"
            )));
        }
        Ok(Self {
            contract,
            parameter_event_capacity,
            auxiliary_inputs,
            auxiliary_outputs,
            note_inputs,
            factory,
        })
    }

    pub(crate) fn matches_native_configuration(
        &self,
        format: crate::NativeConfigurationFormat,
        configuration: &[u8],
    ) -> bool {
        isolate_adapter_value("prepared native configuration comparison", || {
            self.factory.matches_native_configuration(format, configuration)
        })
        .unwrap_or(false)
    }

    pub(crate) fn visit_host_owned_storage<'a>(
        &'a self,
        visitor: &mut dyn FnMut(
            crate::AudioProcessorFactoryStorageBorrow<'a>,
        ) -> Result<(), crate::AudioProcessorFactoryStorageError>,
    ) -> Result<(), crate::AudioProcessorFactoryStorageError> {
        use crate::AudioProcessorFactoryStorageBorrow as Storage;
        visitor(Storage::arc_payload(&self.factory))?;
        visitor(Storage::complete(&self.auxiliary_inputs.buses)?)?;
        for bus in &self.auxiliary_inputs.buses {
            visitor(Storage::complete(&bus.bus_key)?)?;
        }
        self.visit_auxiliary_output_storage(visitor)?;
        visitor(Storage::complete(&self.note_inputs.ports)?)?;
        for port in &self.note_inputs.ports {
            visitor(Storage::complete(&port.port_key)?)?;
        }
        isolate_adapter_value("factory storage observation", || {
            self.factory.visit_host_owned_storage(visitor)
        })?
    }

    pub(crate) fn visit_auxiliary_output_storage<'a>(
        &'a self,
        visitor: &mut dyn FnMut(
            crate::AudioProcessorFactoryStorageBorrow<'a>,
        ) -> Result<(), crate::AudioProcessorFactoryStorageError>,
    ) -> Result<(), crate::AudioProcessorFactoryStorageError> {
        use crate::AudioProcessorFactoryStorageBorrow as Storage;
        visitor(Storage::complete(&self.auxiliary_outputs.buses)?)?;
        for bus in &self.auxiliary_outputs.buses {
            visitor(Storage::complete(&bus.bus_key)?)?;
        }
        Ok(())
    }

    fn native_child_settlement_requirement(
        &self,
    ) -> mondrian_core::NativeChildSettlementRequirement {
        isolate_adapter_value("native child settlement requirement", || {
            self.factory.native_child_settlement_requirement()
        })
        .unwrap_or(mondrian_core::NativeChildSettlementRequirement::Unavailable)
    }

    pub(crate) const fn contract(&self) -> AudioProcessorExecutionContract {
        self.contract
    }

    pub(crate) fn auxiliary_inputs(&self) -> &AudioProcessorAuxiliaryInputContract {
        &self.auxiliary_inputs
    }

    pub(crate) fn auxiliary_outputs(&self) -> &crate::AudioProcessorAuxiliaryOutputContract {
        &self.auxiliary_outputs
    }

    pub(crate) fn note_inputs(&self) -> &crate::AudioProcessorNoteInputContract {
        &self.note_inputs
    }

    pub(crate) fn supports_note_parameter_modulation(
        &self,
        lane: u16,
    ) -> Result<bool, AudioProcessorHostError> {
        isolate_adapter_value("Note parameter modulation contract query", || {
            self.factory.supports_note_parameter_modulation(lane)
        })
    }

    pub(crate) fn generated_note_outputs(
        &self,
    ) -> Result<Option<&crate::AudioProcessorGeneratedNoteContract>, AudioProcessorHostError> {
        isolate_adapter_value("generated Note output contract query", || {
            self.factory.generated_note_output_contract()
        })
    }

    pub(crate) fn input_names(
        &self,
    ) -> Result<Vec<crate::AudioProcessorPortName>, AudioProcessorHostError> {
        let names = isolate_adapter_value("auxiliary-input name query", || {
            self.factory.auxiliary_input_names()
        })?;
        crate::validate_auxiliary_input_names(&names, &self.auxiliary_inputs)?;
        Ok(names)
    }

    pub(crate) fn main_input_name(&self) -> Result<Option<String>, AudioProcessorHostError> {
        let name =
            isolate_adapter_value("main-input name query", || self.factory.main_input_name())?;
        crate::validate_main_input_label(name.as_deref())?;
        Ok(name)
    }

    pub(crate) fn with_native_author_seed(
        &self,
        format: crate::NativeConfigurationFormat,
        bytes: &[u8],
    ) -> Result<Self, AudioProcessorHostError> {
        let factory = isolate_adapter_call("native author factory seed", || {
            self.factory.with_native_configuration_seed(format, bytes)
        })?
        .ok_or_else(|| {
            AudioProcessorHostError::InvalidContract(
                "prepared factory does not support native state seeds".to_owned(),
            )
        })?;
        let contract = isolate_adapter_value("native seed execution-contract query", || {
            factory.execution_contract()
        })?;
        let parameter_event_capacity =
            isolate_adapter_value("native seed parameter-event capacity query", || {
                factory.parameter_event_capacity()
            })?;
        let auxiliary_inputs = isolate_adapter_value("native seed auxiliary-input query", || {
            factory.auxiliary_input_contract()
        })?;
        let auxiliary_outputs =
            isolate_adapter_value("native seed auxiliary-output query", || {
                factory.auxiliary_output_contract()
            })?;
        let note_inputs = isolate_adapter_value("native seed Note-input query", || {
            factory.note_input_contract()
        })?;
        note_inputs.validate()?;
        if contract != self.contract
            || parameter_event_capacity != self.parameter_event_capacity
            || auxiliary_inputs != self.auxiliary_inputs
            || auxiliary_outputs != self.auxiliary_outputs
            || note_inputs != self.note_inputs
        {
            return Err(AudioProcessorHostError::InvalidContract(
                "native state seed changed the prepared factory contract".to_owned(),
            ));
        }
        let before = self.input_names()?;
        let after = isolate_adapter_value("native seed auxiliary-input name query", || {
            factory.auxiliary_input_names()
        })?;
        crate::validate_auxiliary_input_names(&after, &auxiliary_inputs)?;
        if before != after {
            return Err(AudioProcessorHostError::InvalidContract(
                "native state seed changed the prepared auxiliary-input names".to_owned(),
            ));
        }
        Ok(Self {
            contract,
            parameter_event_capacity,
            auxiliary_inputs,
            auxiliary_outputs,
            note_inputs,
            factory,
        })
    }

    pub(crate) fn shared_factory(&self) -> Arc<dyn AudioProcessorFactory> {
        Arc::clone(&self.factory)
    }

    pub(crate) const fn parameter_event_capacity(&self) -> Option<usize> {
        self.parameter_event_capacity
    }

    pub(crate) fn native_reprepare_factory_bound(
        &self,
        identity: crate::NativeConfigurationSeedTicket,
        bytes: usize,
        inputs: Option<&crate::NativeAudioPortProposal>,
        notes: Option<&crate::AudioProcessorNoteInputContract>,
    ) -> Option<usize> {
        catch_unwind(AssertUnwindSafe(|| {
            self.factory.native_reprepare_factory_bound(identity, bytes, inputs, notes)
        }))
        .ok()
        .flatten()
    }

    pub(crate) fn reprepare_factory(
        &self,
        identity: crate::NativeConfigurationSeedTicket,
        bytes: &[u8],
        inputs: Option<&crate::NativeAudioPortProposal>,
        input_names: Option<&crate::NativeAudioPortNameRows>,
        notes: Option<&crate::AudioProcessorNoteInputContract>,
        report_peak: &mut dyn FnMut(usize),
    ) -> Result<Option<Arc<dyn AudioProcessorFactory>>, AudioProcessorHostError> {
        isolate_adapter_call("execution-only restart Factory", || {
            self.factory.with_native_reprepare_configuration(
                identity,
                bytes,
                inputs,
                input_names,
                notes,
                report_peak,
            )
        })
    }

    fn create(
        &self,
        native_child_settlement: Option<&mondrian_core::NativeChildSettlementRegistrar>,
    ) -> Result<Box<dyn AudioProcessor>, AudioProcessorHostError> {
        let current_contract = isolate_adapter_value("execution-contract revalidation", || {
            self.factory.execution_contract()
        })?;
        if current_contract != self.contract {
            return Err(AudioProcessorHostError::InvalidContract(
                "prepared factory changed its execution contract before Session creation"
                    .to_owned(),
            ));
        }
        let current_parameter_event_capacity =
            isolate_adapter_value("parameter-event capacity revalidation", || {
                self.factory.parameter_event_capacity()
            })?;
        if current_parameter_event_capacity != self.parameter_event_capacity {
            return Err(AudioProcessorHostError::InvalidContract(
                "prepared factory changed its parameter-event capacity before Session creation"
                    .to_owned(),
            ));
        }
        let current_auxiliary_inputs =
            isolate_adapter_value("auxiliary-input contract revalidation", || {
                self.factory.auxiliary_input_contract()
            })?;
        if current_auxiliary_inputs != self.auxiliary_inputs {
            return Err(AudioProcessorHostError::InvalidContract(
                "prepared factory changed its auxiliary-input contract before Session creation"
                    .to_owned(),
            ));
        }
        let current_auxiliary_outputs =
            isolate_adapter_value("auxiliary-output contract revalidation", || {
                self.factory.auxiliary_output_contract()
            })?;
        if current_auxiliary_outputs != self.auxiliary_outputs {
            return Err(AudioProcessorHostError::InvalidContract(
                "prepared factory changed its auxiliary-output contract before Session creation"
                    .to_owned(),
            ));
        }
        let current_note_inputs =
            isolate_adapter_value("Note input contract revalidation", || {
                self.factory.note_input_contract()
            })?;
        if current_note_inputs != self.note_inputs {
            return Err(AudioProcessorHostError::InvalidContract(
                "prepared factory changed its Note input contract before Session creation"
                    .to_owned(),
            ));
        }
        if let Some(registrar) = native_child_settlement
            && self.native_child_settlement_requirement()
                == mondrian_core::NativeChildSettlementRequirement::Unavailable
        {
            registrar.mark_unavailable();
        }
        isolate_adapter_call("instance creation", || {
            self.factory.create(native_child_settlement)
        })
    }
}

impl fmt::Debug for PreparedProcessorFactoryBinding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreparedProcessorFactoryBinding")
            .field("contract", &self.contract)
            .field("auxiliary_inputs", &self.auxiliary_inputs)
            .field("auxiliary_outputs", &self.auxiliary_outputs)
            .field("note_inputs", self.note_inputs())
            .finish_non_exhaustive()
    }
}

struct MainBusAudioIo<'a> {
    channel_layout: AudioChannelLayout,
    frames: usize,
    pcm: &'a mut [f32],
    auxiliary_buses: &'a [PreparedProcessorAuxiliaryBus],
    auxiliary_pcm: &'a [f32],
    notes: Option<NoteBlockIo<'a>>,
    generated: Option<&'a mut generated_notes::GeneratedNoteCapture>,
    tail: &'a mut Option<crate::AudioProcessorTail>,
    output_buses: &'a [crate::schedule::PreparedProcessorOutputBus],
    output_pcm: &'a mut [Vec<f32>],
}

struct NoteBlockIo<'a> {
    inputs: &'a [crate::AudioProcessorEvent],
    ends: &'a mut Vec<crate::AudioNoteEndEvent>,
    end_limit: usize,
    ports: usize,
    refused: &'a mut bool,
}

impl AudioProcessorAudioIo for MainBusAudioIo<'_> {
    fn report_tail(&mut self, tail: crate::AudioProcessorTail) {
        *self.tail = Some(tail);
    }

    fn performance_events(&self) -> &[crate::AudioProcessorEvent] {
        self.notes.as_ref().map_or(&[], |notes| notes.inputs)
    }

    fn try_push_generated_events(
        &mut self,
        notes: &mut dyn ExactSizeIterator<Item = crate::AudioGeneratedEvent>,
    ) -> bool {
        if let Some(capture) = &mut self.generated {
            capture.capture(self.frames, notes)
        } else {
            notes.len() == 0
        }
    }

    fn try_push_note_end(&mut self, end: crate::AudioNoteEndEvent) -> bool {
        let Some(notes) = &mut self.notes else {
            return false;
        };
        if *notes.refused || !end.valid(notes.ports) || notes.ends.len() >= notes.end_limit {
            *notes.refused = true;
            return false;
        }
        notes.ends.push(end);
        true
    }

    fn main_layout(&self) -> AudioChannelLayout {
        self.channel_layout
    }

    fn frames(&self) -> usize {
        self.frames
    }

    fn main_interleaved(&mut self) -> &mut [f32] {
        self.pcm
    }

    fn auxiliary_output(&mut self, bus_key: &str) -> Option<crate::AudioProcessorOutputBus<'_>> {
        let bus = self.output_buses.iter().find(|bus| bus.bus_key == bus_key)?;
        let channel_layout = bus.channel_layout;
        let samples = self.frames.checked_mul(channel_layout.channel_count())?;
        let interleaved = self.output_pcm.get_mut(bus.buffer_slot)?.get_mut(..samples)?;
        Some(crate::AudioProcessorOutputBus {
            bus_key: &bus.bus_key,
            channel_layout,
            frames: self.frames,
            interleaved,
        })
    }

    fn auxiliary_input(&self, bus_key: &str) -> Option<AudioProcessorInputBus<'_>> {
        let bus = self.auxiliary_buses.iter().find(|bus| bus.bus_key == bus_key)?;
        Some(AudioProcessorInputBus {
            bus_key: &bus.bus_key,
            channel_layout: bus.channel_layout,
            frames: self.frames,
            interleaved: self.auxiliary_pcm.get(bus.sample_range(self.frames)?)?,
        })
    }

    fn main_and_auxiliary_input(
        &mut self,
        bus_key: &str,
    ) -> Option<AudioProcessorMainAndInputBuses<'_>> {
        let bus = self.auxiliary_buses.iter().find(|bus| bus.bus_key == bus_key)?;
        let auxiliary = AudioProcessorInputBus {
            bus_key: &bus.bus_key,
            channel_layout: bus.channel_layout,
            frames: self.frames,
            interleaved: self.auxiliary_pcm.get(bus.sample_range(self.frames)?)?,
        };
        Some(AudioProcessorMainAndInputBuses {
            main_layout: self.channel_layout,
            frames: self.frames,
            main_interleaved: self.pcm,
            auxiliary,
        })
    }
}

struct HostedProcessorInstance {
    occurrence: AudioProcessorOccurrence,
    processor: Box<dyn AudioProcessor>,
    continuity: HostedProcessorContinuity,
    observed_tail: Option<crate::AudioProcessorTail>,
    notes: Option<Box<notes::HostedNoteState>>,
    native_binding: crate::native_runtime_owner::NativeHostedBinding,
    native_author_outstanding: Option<native_author::NativeHostedAuthorDelivery>,
    // Actual committed child seed owner, not callback/install authority.
    native_reprepare_seed_bytes: usize,
    native_editor_detached: Option<mondrian_core::NativeAudioEditorTarget>,
    native_editor_open_pending: Option<(
        crate::AudioNativeProcessorOwnerLease,
        crate::NativeAudioObjectBindRequest,
    )>,
    native_editor_attachment: Option<(
        crate::AudioNativeProcessorOwnerLease,
        crate::NativeAudioObjectObservation,
    )>,
}

// Bound speculation and stack usage. Only independent installed children
// may overlap, and only for read-only Preserve polls on ordinary windows.
const PREFLIGHT_WIDTH: usize = 4;
type PreflightResult = Result<crate::NativeAudioObservations, AudioProcessorHostError>;

fn poll_installed_group(
    instances: &mut [HostedProcessorInstance],
) -> [Option<PreflightResult>; PREFLIGHT_WIDTH] {
    let mut lanes = instances
        .iter_mut()
        .map_while(|instance| {
            if !matches!(
                instance.native_binding,
                crate::native_runtime_owner::NativeHostedBinding::Installed { .. }
            ) {
                return None;
            }
            isolate_adapter_value("native preflight lane", || {
                instance.processor.native_preflight_lane()
            })
            .transpose()
        })
        .fuse();
    let pending: [_; PREFLIGHT_WIDTH] = std::array::from_fn(|_| {
        lanes.next().map(|lane| {
            lane.and_then(|lane| isolate_adapter_call("native control preflight", || lane.begin()))
        })
    });
    // Drain every sent request before inspecting even the first result.
    // A hold on an earlier owner cannot leave a stale reply for a later one.
    pending.map(|slot| {
        slot.map(|sent| {
            sent.and_then(|lane| isolate_adapter_call("native control preflight", || lane.finish()))
        })
    })
}

impl HostedProcessorInstance {
    fn has_unsettled_native_editor(&self) -> bool {
        self.native_editor_open_pending.is_some()
            || self.native_editor_attachment.is_some()
            || self.native_editor_detached.is_some()
    }
}

#[derive(Debug, Clone, Copy)]
enum HostedProcessorContinuity {
    Stateless,
    Unentered,
    Failed,
    Pending {
        epoch: crate::AudioContinuityEpoch,
    },
    Active {
        epoch: crate::AudioContinuityEpoch,
        next_sample: i64,
    },
}

impl HostedProcessorContinuity {
    fn native_epoch(
        self,
    ) -> Result<Option<crate::AudioContinuityEpoch>, crate::AudioNativeOwnerError> {
        match self {
            Self::Stateless | Self::Unentered => Ok(None),
            Self::Pending { epoch } | Self::Active { epoch, .. } => Ok(Some(epoch)),
            Self::Failed => Err(crate::AudioNativeOwnerError::ContinuityUnavailable),
        }
    }
}

pub(crate) struct PreparedProcessorHost {
    instances: Vec<HostedProcessorInstance>,
    entry_binding: Option<(
        crate::native_runtime_owner::NativeStateEntryBindingContext,
        crate::AudioSessionCursorIdentity,
    )>,
    parameter_events: ProcessorParameterEventScratch,
    render_contract: AudioRenderContract,
    maximum_parameter_lanes: usize,
    parameter_event_capacity: usize,
    session_scratch_bytes: usize,
    auxiliary_pcm: Vec<f32>,
    sidechain_frame_db: Vec<f64>,
    sidechain_gains: Vec<f32>,
    sidechain_mix_pcm: Vec<f32>,
    prepared_notes: Vec<Option<Box<notes::HostedNoteState>>>,
    generated_routing: Option<generated_notes::GeneratedNoteRouting>,
}

impl PreparedProcessorHost {
    pub(crate) fn swap_parameter_events(
        &mut self,
        next: &mut crate::processor_parameters::ProcessorParameterEventScratch,
        maximum_lanes: usize,
        event_capacity: usize,
    ) {
        self.maximum_parameter_lanes = maximum_lanes;
        self.parameter_event_capacity = event_capacity;
        std::mem::swap(&mut self.parameter_events, next)
    }

    pub(crate) fn native_observation_sources(&self) -> usize {
        self.instances
            .iter()
            .filter(|instance| instance.processor.native_observations_supported())
            .count()
    }

    pub(crate) fn native_observation_index(
        &self,
        target: mondrian_core::NativeAudioEditorTarget,
    ) -> Option<usize> {
        self.instances
            .iter()
            .filter(|instance| instance.processor.native_observations_supported())
            .position(|instance| {
                matches!(instance.native_binding,
                crate::native_runtime_owner::NativeHostedBinding::Installed { lease, .. }
                    if lease.editor_target() == target)
            })
    }

    pub(crate) fn poll_native_observation_at(
        &mut self,
        index: usize,
        root: crate::AudioSessionCursorIdentity,
        local: crate::AudioSessionCursorIdentity,
        sequence: mondrian_core::SequenceId,
        installed_serial: Option<std::num::NonZeroU64>,
        cancellation: &mondrian_core::ExecutionCancellationToken,
    ) -> Result<Option<mondrian_core::NativeAudioObservationBatch>, crate::AudioProcessorHostError>
    {
        if cancellation.is_canceled() {
            return Ok(None);
        }
        let instance = self
            .instances
            .iter_mut()
            .filter(|instance| instance.processor.native_observations_supported())
            .nth(index)
            .ok_or_else(|| {
                crate::AudioProcessorHostError::InvalidContract(
                    "native observation occurrence changed".to_owned(),
                )
            })?;
        let installed = match instance.native_binding {
            crate::native_runtime_owner::NativeHostedBinding::Installed { lease, object }
                if lease.address().root == root
                    && lease.address().local == local
                    && lease.address().occurrence == instance.occurrence
                    && lease.address().epoch
                        == instance.continuity.native_epoch().map_err(|error| {
                            crate::AudioProcessorHostError::InvalidContract(error.to_string())
                        })?
                    && Some(lease.installed_root_serial()) == installed_serial =>
            {
                Some((lease, object))
            }
            _ => None,
        };
        let consumption = match installed {
            Some((lease, object)) if instance.native_author_outstanding.is_none() => {
                crate::NativeAudioObservationConsumption::DrainAuthor(
                    crate::NativeAudioObjectBindRequest {
                        binding: lease.binding(),
                        expected_object: object,
                    },
                )
            }
            _ => crate::NativeAudioObservationConsumption::Drain,
        };
        let mut observations = isolate_adapter_call("native observation", || {
            instance.processor.poll_native_observations(consumption)
        })?;
        let author = observations.author.take();
        let proposal = match installed {
            Some((lease, object)) => {
                if observations.object != Some(object) {
                    instance.native_editor_attachment = None;
                    instance.native_binding =
                        crate::native_runtime_owner::NativeHostedBinding::Unbound;
                    return Err(crate::AudioProcessorHostError::InvalidContract(
                        "native author object changed".to_owned(),
                    ));
                }
                if let Some(author) = author {
                    author.source.validate().map_err(|reason| {
                        crate::AudioProcessorHostError::InvalidContract(format!(
                            "native author source refused: {reason:?}"
                        ))
                    })?;
                    if author.source.failure().is_some() {
                        return Err(crate::AudioProcessorHostError::InvalidContract(
                            "native author source is lifetime-incomplete".to_owned(),
                        ));
                    }
                    let expected = crate::NativeAudioObjectBindRequest {
                        binding: lease.binding(),
                        expected_object: object,
                    };
                    match author.delivery {
                        crate::NativeAudioAuthorDeliveryState::Delivered(delivery) => {
                            delivery.validate(author.source).map_err(|reason| {
                                crate::AudioProcessorHostError::InvalidContract(format!(
                                    "native author delivery refused: {reason:?}"
                                ))
                            })?;
                            if instance.native_author_outstanding.is_some()
                                || delivery.binding() != expected
                            {
                                return Err(crate::AudioProcessorHostError::InvalidContract(
                                    "native author delivery binding changed".to_owned(),
                                ));
                            }
                            let request_cohort = delivery.request_cohort();
                            let (_, revision, events, configuration, completion) =
                                delivery.into_parts();
                            let mut callbacks = Vec::with_capacity(events.len());
                            for event in events {
                                callbacks.push(match event {
                                    crate::NativeAudioAuthorEvent::Parameter(event) => mondrian_core::NativeAudioAuthorCallback::Parameter {
                                        parameter: event.parameter,
                                        phase: match event.phase {
                                            crate::NativeAudioAuthorParameterPhase::Begin => mondrian_core::NativeAudioParameterCallbackPhase::Begin,
                                            crate::NativeAudioAuthorParameterPhase::Value => mondrian_core::NativeAudioParameterCallbackPhase::Value,
                                            crate::NativeAudioAuthorParameterPhase::End => mondrian_core::NativeAudioParameterCallbackPhase::End,
                                        },
                                        value_bits: event.value.map(crate::NativeAudioAuthorScalar::bits),
                                    },
                                    crate::NativeAudioAuthorEvent::ParameterAtExecution { parameter: event, sample_position, sample_rate } => mondrian_core::NativeAudioAuthorCallback::ParameterAtExecution {
                                        parameter: event.parameter,
                                        phase: match event.phase {
                                            crate::NativeAudioAuthorParameterPhase::Begin => mondrian_core::NativeAudioParameterCallbackPhase::Begin,
                                            crate::NativeAudioAuthorParameterPhase::Value => mondrian_core::NativeAudioParameterCallbackPhase::Value,
                                            crate::NativeAudioAuthorParameterPhase::End => mondrian_core::NativeAudioParameterCallbackPhase::End,
                                        },
                                        value_bits: event.value.map(crate::NativeAudioAuthorScalar::bits),
                                        position: mondrian_core::DomainTime::new(
                                            mondrian_core::AuthoringTimeDomain::Sequence(sequence),
                                            mondrian_core::TimelineTime::new(sample_position, i64::from(sample_rate))
                                                .map_err(|_| crate::AudioProcessorHostError::NativeParameterSourceUnavailable)?,
                                        ),
                                    },
                                    crate::NativeAudioAuthorEvent::ParameterValuesRescanned { kind, values } => {
                                        let limit = mondrian_core::NATIVE_AUDIO_AUTHOR_RESCAN_VALUES;
                                        if values.len() > limit || values.capacity() > limit {
                                            return Err(crate::AudioProcessorHostError::InvalidContract(
                                                mondrian_core::NativeAudioAuthorProjectionError::Extent.to_string(),
                                            ));
                                        }
                                        // A fallible collect can recycle the larger native-event
                                        // allocation as tuples and inflate its element capacity.
                                        // Own a bounded tuple allocation instead. It overlaps the
                                        // source briefly on this non-RT poll; no full startup/RT
                                        // aggregate resource grant is asserted by this projection.
                                        let mut projected = Vec::new();
                                        projected.try_reserve_exact(values.len()).map_err(|_| {
                                            crate::AudioProcessorHostError::NativeParameterSourceUnavailable
                                        })?;
                                        if projected.capacity() > limit {
                                            return Err(crate::AudioProcessorHostError::InvalidContract(
                                                mondrian_core::NativeAudioAuthorProjectionError::Extent.to_string(),
                                            ));
                                        }
                                        for event in values {
                                            let scalar = event.value.ok_or(
                                                crate::AudioProcessorHostError::NativeParameterSourceUnavailable,
                                            )?;
                                            projected.push((event.parameter, scalar.bits()));
                                        }
                                        mondrian_core::NativeAudioAuthorCallback::ParameterValuesRescanned {
                                            kind, values: projected,
                                        }
                                    },
                                    crate::NativeAudioAuthorEvent::ParameterReferencesCleared { parameter, flags } => mondrian_core::NativeAudioAuthorCallback::ParameterReferencesCleared { parameter, flags },
                                    crate::NativeAudioAuthorEvent::DirtyChanged(value) => mondrian_core::NativeAudioAuthorCallback::DirtyChanged(value),
                                    crate::NativeAudioAuthorEvent::GroupStarted => mondrian_core::NativeAudioAuthorCallback::GroupStarted,
                                    crate::NativeAudioAuthorEvent::GroupFinished => mondrian_core::NativeAudioAuthorCallback::GroupFinished,
                                });
                            }
                            let proposal = mondrian_core::NativeAudioAuthorProposal::project(
                                lease.editor_target(),
                                sequence,
                                revision,
                                mondrian_core::NativeAudioAuthorBoundaryFacts {
                                    completion,
                                    open_parameter_edits: author.source.open_parameter_edits(),
                                    group_depth: author.source.group_depth(),
                                },
                                callbacks,
                                configuration,
                            )
                            .map_err(|error| {
                                crate::AudioProcessorHostError::InvalidContract(error.to_string())
                            })?;
                            instance.native_author_outstanding =
                                Some(native_author::NativeHostedAuthorDelivery::new(
                                    proposal,
                                    request_cohort,
                                ));
                        }
                        crate::NativeAudioAuthorDeliveryState::AwaitingAcknowledgement {
                            binding,
                            revision,
                            request_cohort,
                        } if instance.native_author_outstanding.as_ref().is_some_and(
                            |retained| {
                                retained.matches_source_and_current(
                                    binding,
                                    revision,
                                    request_cohort,
                                    lease.editor_target(),
                                    object,
                                )
                            },
                        ) => {}
                        crate::NativeAudioAuthorDeliveryState::Preserved
                            if instance.native_author_outstanding.is_none() => {}
                        crate::NativeAudioAuthorDeliveryState::Refused(
                            crate::NativeAudioAuthorRefusal::DspFeedbackPending,
                        ) if author.source.pending_dsp_feedback_values() != 0
                            && instance.native_author_outstanding.is_none() =>
                        {
                            // Main may publish a newer Value after the joined
                            // zero-sample DSP catchup. No event has been drained
                            // by this reply. Keep the actual source for the next
                            // fair serial Poll; PCM/lifecycle still use their
                            // independent current typed source admission.
                        }
                        crate::NativeAudioAuthorDeliveryState::Refused(
                            crate::NativeAudioAuthorRefusal::ControllerSynchronizationPending,
                        ) if instance.native_author_outstanding.is_none() => {
                            // A bounded Main turn retained controller mirrors,
                            // not a delivered author batch. Preserve the exact
                            // source; another serial Poll may finish the work.
                        }
                        crate::NativeAudioAuthorDeliveryState::Refused(reason) => {
                            return Err(crate::AudioProcessorHostError::InvalidContract(format!(
                                "native author producer refused: {reason:?}"
                            )));
                        }
                        _ => {
                            return Err(crate::AudioProcessorHostError::InvalidContract(
                                "native author outstanding receipt mismatch".to_owned(),
                            ))
                        }
                    }
                } else if instance.native_author_outstanding.is_some() {
                    return Err(crate::AudioProcessorHostError::InvalidContract(
                        "native author source disappeared with outstanding work".to_owned(),
                    ));
                }
                instance
                    .native_author_outstanding
                    .as_ref()
                    .map(|retained| retained.proposal.clone())
            }
            None => None,
        };
        let parameters = match installed {
            Some((lease, object)) if !observations.parameters.is_empty() => Some(
                mondrian_core::NativeAudioParameterObservation::project(
                    lease.editor_target(),
                    object.process_id(),
                    object.object_serial(),
                    observations.parameter_revision,
                    std::mem::take(&mut observations.parameters),
                )
                .map_err(|error| {
                    crate::AudioProcessorHostError::InvalidContract(error.to_string())
                })?,
            ),
            _ => None,
        };
        // Retain the actual author result before cancellation/completion gates.
        // A cancelled or stale completion cannot erase an unaccepted callback.
        let diagnostics = crate::native_diagnostic_projection::project(
            root,
            local,
            instance.occurrence,
            observations,
        )?;
        if cancellation.is_canceled() {
            return Ok(None);
        }
        let attachment = installed.and_then(|(lease, object)| {
            if let Some((prior, attached)) = instance.native_editor_attachment
                && attached == object
                && prior.editor_target() != lease.editor_target()
            {
                return Some(mondrian_core::NativeAudioEditorAttachmentObservation {
                    previous: prior.editor_target(),
                    current: lease.editor_target(),
                    process_id: object.process_id(),
                    object_serial: object.object_serial(),
                    retained: true,
                });
            }
            instance.native_editor_detached.map(|previous| {
                mondrian_core::NativeAudioEditorAttachmentObservation {
                    previous,
                    current: lease.editor_target(),
                    process_id: object.process_id(),
                    object_serial: object.object_serial(),
                    retained: false,
                }
            })
        });
        let batch = mondrian_core::NativeAudioObservationBatch {
            diagnostics,
            author: proposal,
            parameters,
            attachment,
        };
        Ok((!batch.is_empty_complete()).then_some(batch))
    }

    pub(crate) fn validate_native_author_source_closed(
        &mut self,
        root: crate::AudioSessionCursorIdentity,
        local: crate::AudioSessionCursorIdentity,
        installed_serial: std::num::NonZeroU64,
        cancellation: &mondrian_core::ExecutionCancellationToken,
    ) -> Result<(), crate::NativeAudioAuthorAdmissionError> {
        for instance in &mut self.instances {
            if cancellation.is_canceled() {
                return Err(crate::NativeAudioAuthorAdmissionError::Cancelled);
            }
            if !instance.processor.native_observations_supported() {
                continue;
            }
            let (lease, object) = match instance.native_binding {
                crate::native_runtime_owner::NativeHostedBinding::Installed { lease, object }
                    if lease.address().root == root
                        && lease.address().local == local
                        && lease.address().occurrence == instance.occurrence
                        && lease.address().epoch == instance.continuity.native_epoch()?
                        && lease.installed_root_serial() == installed_serial =>
                {
                    (lease, object)
                }
                _ => return Err(crate::AudioNativeOwnerError::OwnerUnavailable.into()),
            };
            let observations =
                isolate_adapter_call("native author closed-source admission", || {
                    instance.processor.preflight_native_observations(object)
                })?;
            // Cancellation wins even when a foreign callback made the reply
            // incomplete. No consumed source or author mutation occurs here.
            if cancellation.is_canceled() {
                return Err(crate::NativeAudioAuthorAdmissionError::Cancelled);
            }
            if observations.object != Some(object) {
                instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Unbound;
                return Err(crate::AudioNativeOwnerError::OwnerUnavailable.into());
            }
            crate::native_audio_author_runtime::closed_source(
                observations.author.as_ref(),
                instance.native_author_outstanding.is_some(),
            )
            .map_err(|reason| crate::NativeAudioAuthorAdmissionError::Pending {
                target: Box::new(lease.editor_target()),
                reason,
            })?;
        }
        Ok(())
    }

    pub(crate) fn set_native_entry_context(
        &mut self,
        context: Option<crate::native_runtime_owner::NativeStateEntryBindingContext>,
        local: crate::AudioSessionCursorIdentity,
    ) {
        self.entry_binding = context.map(|context| (context, local));
    }

    pub(crate) fn revoke_native_bindings_for_entry(&mut self) {
        // Retain only cleanup identity for a view that may survive its actual
        // first signal. This receipt grants neither Open nor author permission.
        for instance in &mut self.instances {
            instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Unbound;
        }
    }

    pub(crate) fn revoke_native_bindings(&mut self) {
        self.clear_note_entry_permits();
        // Revoking the binding changes native access, while an actual view
        // remains owned by its original object until close or replacement.
        self.revoke_native_bindings_for_entry();
    }

    fn prepare_native_binding(
        instance: &mut HostedProcessorInstance,
        root: crate::AudioSessionCursorIdentity,
        local: crate::AudioSessionCursorIdentity,
    ) -> Result<bool, crate::AudioNativeOwnerError> {
        // An accepted open still owns its binding until its terminal poll.
        if instance.native_editor_open_pending.is_some() {
            return Ok(false);
        }
        // Observation/publication rebind cannot carry a lifecycle transaction.
        notes::clear_pending_entry(instance);
        let Some(object) = isolate_adapter_call("native object observation", || {
            instance.processor.native_audio_object_observation()
        })?
        else {
            return Ok(false);
        };
        let epoch = instance.continuity.native_epoch()?;
        let request = crate::NativeAudioObjectBindRequest {
            binding: mondrian_core::AudioProcessorBindingId::new(),
            expected_object: object,
        };
        let receipt = match isolate_adapter_call("native object binding", || {
            instance.processor.bind_native_audio_object(request)
        })? {
            crate::NativeAudioObjectBindOutcome::Bound(receipt)
                if receipt.binding() == request.binding && receipt.object() == object =>
            {
                receipt
            }
            crate::NativeAudioObjectBindOutcome::Bound(_) => {
                return Err(crate::AudioNativeOwnerError::BindingRefused(
                    crate::NativeAudioObjectBindRefusal::ObjectChanged,
                ))
            }
            crate::NativeAudioObjectBindOutcome::Refused(reason) => {
                return Err(crate::AudioNativeOwnerError::BindingRefused(reason))
            }
        };
        instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Prepared {
            address: crate::AudioNativeProcessorAddress {
                root,
                local,
                occurrence: instance.occurrence,
                epoch,
            },
            receipt,
        };
        Ok(true)
    }

    fn bind_entered_instance(
        instance: &mut HostedProcessorInstance,
        context: Option<&(
            crate::native_runtime_owner::NativeStateEntryBindingContext,
            crate::AudioSessionCursorIdentity,
        )>,
        cancellation: Option<&mondrian_core::ExecutionCancellationToken>,
    ) -> Result<(), crate::AudioNativeOwnerError> {
        let Some((context, local)) = context else {
            return Ok(());
        };
        context.validate(cancellation)?;
        if !Self::prepare_native_binding(instance, context.root, *local)? {
            return Ok(());
        }
        if let Err(error) = context.validate(cancellation) {
            instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Unbound;
            return Err(error);
        }
        Self::publish_prepared_native_binding(instance, context.claim.generation());
        Ok(())
    }

    fn publish_prepared_native_binding(
        instance: &mut HostedProcessorInstance,
        installed_root_serial: std::num::NonZeroU64,
    ) {
        if let crate::native_runtime_owner::NativeHostedBinding::Prepared { address, receipt } =
            instance.native_binding
        {
            instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Installed {
                lease: crate::AudioNativeProcessorOwnerLease::issue(
                    address,
                    receipt.binding(),
                    installed_root_serial,
                ),
                object: receipt.object(),
            };
            if let Some((prior, object)) = instance.native_editor_attachment
                && object != receipt.object()
            {
                instance.native_editor_detached = Some(prior.editor_target());
                instance.native_editor_attachment = None;
            }
        }
    }

    /// Bind observation/control permission on existing local objects. This
    /// never enters/reset DSP or supplies an execution position. The next real
    /// local Enter revokes and rebinds its actual new continuity epoch.
    pub(crate) fn bind_native_observation_owners(
        &mut self,
        cancellation: &mondrian_core::ExecutionCancellationToken,
    ) -> Result<(), crate::AudioNativeOwnerError> {
        let Some((context, local)) = self.entry_binding.clone() else {
            return if cancellation.is_canceled() && !self.instances.is_empty() {
                Err(crate::AudioNativeOwnerError::Cancelled)
            } else {
                Ok(())
            };
        };
        for instance in &mut self.instances {
            context.validate(Some(cancellation))?;
            if matches!(
                instance.native_binding,
                crate::native_runtime_owner::NativeHostedBinding::Unbound
            ) && Self::prepare_native_binding(instance, context.root, local)?
            {
                Self::validate_continuing_note_binding(instance)?;
                context.validate(Some(cancellation))?;
                Self::publish_continuing_native_binding(instance, context.claim.generation());
            }
        }
        Ok(())
    }

    pub(crate) fn prepare_native_bindings(
        &mut self,
        root: crate::AudioSessionCursorIdentity,
        local: crate::AudioSessionCursorIdentity,
        cancellation: &mondrian_core::ExecutionCancellationToken,
    ) -> Result<usize, crate::AudioNativeOwnerError> {
        let mut prepared = 0usize;
        for instance in &mut self.instances {
            if cancellation.is_canceled() {
                return Err(crate::AudioNativeOwnerError::Cancelled);
            }
            if !Self::prepare_native_binding(instance, root, local)? {
                continue;
            }
            prepared = prepared
                .checked_add(1)
                .ok_or(crate::AudioNativeOwnerError::RecordExtentOverflow)?;
        }
        Ok(prepared)
    }

    pub(crate) fn validate_prepared_native_bindings(
        &self,
        root: crate::AudioSessionCursorIdentity,
        local: crate::AudioSessionCursorIdentity,
    ) -> Result<usize, crate::AudioNativeOwnerError> {
        let mut prepared = 0usize;
        for instance in &self.instances {
            match instance.native_binding {
                crate::native_runtime_owner::NativeHostedBinding::Prepared { address, .. } => {
                    if address.root != root
                        || address.local != local
                        || address.occurrence != instance.occurrence
                        || address.epoch != instance.continuity.native_epoch()?
                    {
                        return Err(crate::AudioNativeOwnerError::OwnerUnavailable);
                    }
                    Self::validate_continuing_note_binding(instance)?;
                    prepared = prepared
                        .checked_add(1)
                        .ok_or(crate::AudioNativeOwnerError::RecordExtentOverflow)?;
                }
                crate::native_runtime_owner::NativeHostedBinding::Installed { .. } => {
                    return Err(crate::AudioNativeOwnerError::OwnerUnavailable)
                }
                crate::native_runtime_owner::NativeHostedBinding::Unbound => {}
            }
        }
        Ok(prepared)
    }

    pub(crate) fn publish_native_bindings(&mut self, installed_root_serial: std::num::NonZeroU64) {
        // All foreign acknowledgements and cancellation/claim checks precede
        // this bounded record move. It allocates nothing and performs no DSP.
        for instance in &mut self.instances {
            Self::publish_continuing_native_binding(instance, installed_root_serial);
        }
    }

    fn validate_continuing_note_binding(
        instance: &HostedProcessorInstance,
    ) -> Result<(), crate::AudioNativeOwnerError> {
        if let crate::native_runtime_owner::NativeHostedBinding::Prepared { address, receipt } =
            instance.native_binding
            && let Some(notes) = &instance.notes
            && let Some(prior) = notes.ledger.origin()
        {
            // The binding or Source claim may change before a nested instance
            // enters its next epoch. Retain ownership of all original Offs.
            if prior.address != address {
                return Err(crate::AudioNativeOwnerError::OwnerUnavailable);
            }
            notes
                .ledger
                .preflight_continuing_rebind(
                    prior,
                    LedgerOrigin {
                        address,
                        binding: receipt.binding(),
                        object: receipt.object(),
                    },
                )
                .map_err(|_| crate::AudioNativeOwnerError::OwnerUnavailable)?;
        }
        Ok(())
    }

    fn publish_continuing_native_binding(
        instance: &mut HostedProcessorInstance,
        installed_root_serial: std::num::NonZeroU64,
    ) {
        if let crate::native_runtime_owner::NativeHostedBinding::Prepared { address, receipt } =
            instance.native_binding
            && let Some(notes) = &mut instance.notes
            && notes.ledger.origin().is_some()
        {
            notes.ledger.commit_prevalidated_continuing_rebind(LedgerOrigin {
                address,
                binding: receipt.binding(),
                object: receipt.object(),
            });
        }
        Self::publish_prepared_native_binding(instance, installed_root_serial);
    }

    pub(crate) fn native_owner_lease(
        &self,
        address: crate::AudioNativeProcessorAddress,
    ) -> Option<crate::AudioNativeProcessorOwnerLease> {
        self.instances.iter().find_map(|instance| match instance.native_binding {
            crate::native_runtime_owner::NativeHostedBinding::Installed { lease, .. }
                if lease.address() == address =>
            {
                Some(lease)
            }
            _ => None,
        })
    }

    pub(crate) fn find_native_owner_lease_for_locator(
        &self,
        locator: mondrian_core::NativeAudioEditorLocator,
        root: crate::AudioSessionCursorIdentity,
        local: crate::AudioSessionCursorIdentity,
        installed_serial: std::num::NonZeroU64,
    ) -> Result<Option<crate::AudioNativeProcessorOwnerLease>, crate::AudioNativeOwnerError> {
        let mut found = None;
        for instance in &self.instances {
            if let crate::native_runtime_owner::NativeHostedBinding::Installed { lease, .. } =
                instance.native_binding
                && lease.address().root == root
                && lease.address().local == local
                && lease.address().occurrence == instance.occurrence
                && lease.address().epoch == instance.continuity.native_epoch()?
                && lease.installed_root_serial() == installed_serial
                && locator.matches_target(lease.editor_target())
                && found.replace(lease).is_some()
            {
                return Err(crate::AudioNativeOwnerError::OwnerUnavailable);
            }
        }
        Ok(found)
    }

    pub(crate) fn validate_native_owner(
        &mut self,
        lease: crate::AudioNativeProcessorOwnerLease,
    ) -> Result<crate::NativeAudioObjectObservation, crate::AudioNativeOwnerError> {
        let instance = self
            .instances
            .iter_mut()
            .find(|instance| instance.occurrence == lease.address().occurrence)
            .ok_or(crate::AudioNativeOwnerError::OwnerUnavailable)?;
        let object = match instance.native_binding {
            crate::native_runtime_owner::NativeHostedBinding::Installed {
                lease: current,
                object,
            } if lease == current => object,
            _ => return Err(crate::AudioNativeOwnerError::OwnerUnavailable),
        };
        if isolate_adapter_call("native owner validation", || {
            instance.processor.native_audio_object_observation()
        })? != Some(object)
        {
            instance.native_editor_attachment = None;
            instance.native_editor_detached = None;
            instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Unbound;
            return Err(crate::AudioNativeOwnerError::OwnerUnavailable);
        }
        Ok(object)
    }

    pub(crate) fn retained_native_close_lease(
        &self,
        previous: mondrian_core::NativeAudioEditorTarget,
        root: crate::AudioSessionCursorIdentity,
        local: crate::AudioSessionCursorIdentity,
        serial: std::num::NonZeroU64,
    ) -> Option<crate::AudioNativeProcessorOwnerLease> {
        self.instances.iter().find_map(|instance| {
            let (lease, object) = match instance.native_binding {
                crate::native_runtime_owner::NativeHostedBinding::Installed { lease, object }
                    if lease.address().root == root
                        && lease.address().local == local
                        && lease.installed_root_serial() == serial
                        && lease.address().occurrence == instance.occurrence
                        && instance.continuity.native_epoch().ok()
                            == Some(lease.address().epoch) =>
                {
                    (lease, object)
                }
                _ => return None,
            };
            if lease.editor_target() == previous {
                return Some(lease);
            }
            let (prior, prior_object) = instance.native_editor_attachment?;
            (prior.editor_target() == previous
                && prior_object == object
                && prior.address().root.session_id == root.session_id
                && prior.address().local.session_id == local.session_id
                && prior.address().occurrence == lease.address().occurrence)
                .then_some(lease)
        })
    }

    pub(crate) fn query_native_port_names(
        &mut self,
        lease: crate::AudioNativeProcessorOwnerLease,
        after_revision: u64,
    ) -> Result<Option<crate::NativeAudioPortNames>, crate::AudioNativeOwnerError> {
        let object = self.validate_native_owner(lease)?;
        let instance = self
            .instances
            .iter_mut()
            .find(|instance| instance.occurrence == lease.address().occurrence)
            .ok_or(crate::AudioNativeOwnerError::OwnerUnavailable)?;
        if instance.native_author_outstanding.is_some() || instance.native_editor_detached.is_some()
        {
            return Ok(None);
        }
        let request = crate::NativeAudioObjectBindRequest {
            binding: lease.binding(),
            expected_object: object,
        };
        match isolate_adapter_call("native port names query", || {
            instance.processor.query_native_port_names(request, after_revision)
        }) {
            Ok(names) => Ok(names),
            Err(error) => {
                instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Unbound;
                Err(error.into())
            }
        }
    }

    pub(crate) fn query_native_parameter(
        &mut self,
        lease: crate::AudioNativeProcessorOwnerLease,
        parameter: &mondrian_core::ParameterId,
        native_id: u32,
    ) -> Result<mondrian_core::NativeAudioParameterQueryOutcome, crate::AudioNativeOwnerError> {
        use mondrian_core::{
            NativeAudioParameterQueryOutcome as Out, NativeAudioParameterQueryRefusal as Refusal,
        };
        let object = match self.validate_native_owner(lease) {
            Ok(object) => object,
            Err(crate::AudioNativeOwnerError::OwnerUnavailable) => {
                return Ok(Out::Refused(Refusal::OwnerChanged))
            }
            Err(error) => return Err(error),
        };
        let instance = self
            .instances
            .iter_mut()
            .find(|instance| instance.occurrence == lease.address().occurrence)
            .ok_or(crate::AudioNativeOwnerError::OwnerUnavailable)?;
        if instance.native_author_outstanding.is_some() || instance.native_editor_detached.is_some()
        {
            return Ok(Out::Refused(Refusal::Busy));
        }
        let binding = crate::NativeAudioObjectBindRequest {
            binding: lease.binding(),
            expected_object: object,
        };
        let result = isolate_adapter_call("native parameter query", || {
            instance.processor.query_native_parameter(binding, native_id)
        });
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Unbound;
                return Err(error.into());
            }
        };
        let (revision, facts) = match result {
            Ok(current) => current,
            Err(refusal) => return Ok(Out::Refused(refusal)),
        };
        if facts.len() != 1
            || facts[0].parameter != *parameter
            || facts[0].revision != revision
            || facts[0].event_flags != 0
            || facts[0].origin
                != (mondrian_core::NativeAudioParameterObservationOrigin::MainQuery {
                    rescan_flags: 0,
                })
        {
            instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Unbound;
            return Err(crate::AudioNativeOwnerError::Processor(
                AudioProcessorHostError::InvalidContract(
                    "native parameter query did not return its exact selected ID".into(),
                ),
            ));
        }
        let observation = match mondrian_core::NativeAudioParameterObservation::project(
            lease.editor_target(),
            object.process_id(),
            object.object_serial(),
            revision,
            facts,
        ) {
            Ok(observation) => observation,
            Err(error) => {
                instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Unbound;
                return Err(crate::AudioNativeOwnerError::Processor(
                    AudioProcessorHostError::InvalidContract(error.to_string()),
                ));
            }
        };
        Ok(Out::Observed(Box::new(observation)))
    }
    pub(crate) fn control_native_editor(
        &mut self,
        lease: crate::AudioNativeProcessorOwnerLease,
        title: Option<mondrian_core::NativeAudioEditorTitle>,
        static_parameter_values: Vec<(u32, u64)>,
        deferred_open: bool,
    ) -> Result<crate::NativeAudioEditorOpenProgress, crate::AudioNativeOwnerError> {
        use crate::NativeAudioEditorOpenProgress as Progress;
        self.validate_native_owner(lease)?;
        let instance = self
            .instances
            .iter_mut()
            .find(|instance| instance.occurrence == lease.address().occurrence)
            .ok_or(crate::AudioNativeOwnerError::OwnerUnavailable)?;
        let object = match instance.native_binding {
            crate::native_runtime_owner::NativeHostedBinding::Installed {
                lease: current,
                object,
            } if current == lease => object,
            _ => return Err(crate::AudioNativeOwnerError::OwnerUnavailable),
        };
        let binding = crate::NativeAudioObjectBindRequest {
            binding: lease.binding(),
            expected_object: object,
        };
        if instance.native_editor_open_pending.is_some() {
            return Ok(Progress::Settled(crate::NativeAudioEditorOutcome::Refused(
                crate::NativeAudioEditorRefusal::ConfigurationPending,
            )));
        }
        let result = match title {
            Some(title) => isolate_adapter_call("native editor open", || {
                let request = crate::NativeAudioEditorOpenRequest::new(binding, title)
                    .with_static_parameter_values(static_parameter_values)?;
                if deferred_open {
                    instance.processor.advance_native_audio_editor_open(
                        crate::NativeAudioEditorOpenStep::Begin(request),
                    )
                } else {
                    instance.processor.open_native_audio_editor(request).map(Progress::Settled)
                }
            }),
            None => isolate_adapter_call("native editor close", || {
                instance.processor.close_native_audio_editor(binding).map(Progress::Settled)
            }),
        };
        if matches!(&result, Ok(Progress::Pending(actual)) if *actual == binding) {
            instance.native_editor_open_pending = Some((lease, binding));
            return Ok(Progress::Pending(binding));
        }
        Self::settle_editor_progress(instance, lease, binding, result, false)
    }

    pub(crate) fn poll_native_editor_open(
        &mut self,
        continuation: &crate::NativeAudioEditorContinuation,
    ) -> Result<crate::NativeAudioEditorOpenProgress, crate::AudioNativeOwnerError> {
        use crate::NativeAudioEditorOpenProgress as Progress;
        let crate::NativeAudioEditorContinuation { lease, binding } = *continuation;
        let instance = self
            .instances
            .iter_mut()
            .find(|instance| {
                instance.occurrence == lease.address().occurrence
                    && instance.native_editor_open_pending == Some((lease, binding))
            })
            .ok_or(crate::AudioNativeOwnerError::OwnerUnavailable)?;
        let result = isolate_adapter_call("native editor poll", || {
            instance
                .processor
                .advance_native_audio_editor_open(crate::NativeAudioEditorOpenStep::Poll(binding))
        });
        if matches!(&result, Ok(Progress::Pending(actual)) if *actual == binding) {
            return Ok(Progress::Pending(binding));
        }
        instance.native_editor_open_pending = None;
        Self::settle_editor_progress(instance, lease, binding, result, true)
    }

    pub(crate) fn close_cancelled_native_editor_open(
        &mut self,
        continuation: &crate::NativeAudioEditorContinuation,
    ) -> Result<crate::NativeAudioEditorOutcome, crate::AudioNativeOwnerError> {
        use crate::NativeAudioEditorOpenProgress as Progress;
        let crate::NativeAudioEditorContinuation { lease, binding } = *continuation;
        let instance = self
            .instances
            .iter_mut()
            .find(|instance| {
                instance.occurrence == lease.address().occurrence
                    && instance.native_editor_attachment == Some((lease, binding.expected_object))
                    && instance.native_editor_open_pending.is_none()
            })
            .ok_or(crate::AudioNativeOwnerError::OwnerUnavailable)?;
        let result = isolate_adapter_call("close cancelled native editor", || {
            instance.processor.close_native_audio_editor(binding).map(Progress::Settled)
        });
        match Self::settle_editor_progress(instance, lease, binding, result, true)? {
            Progress::Settled(outcome) => Ok(outcome),
            Progress::Pending(_) => Err(crate::AudioNativeOwnerError::OwnerUnavailable),
        }
    }

    fn settle_editor_progress(
        instance: &mut HostedProcessorInstance,
        lease: crate::AudioNativeProcessorOwnerLease,
        binding: crate::NativeAudioObjectBindRequest,
        result: Result<crate::NativeAudioEditorOpenProgress, AudioProcessorHostError>,
        retain_cleanup: bool,
    ) -> Result<crate::NativeAudioEditorOpenProgress, crate::AudioNativeOwnerError> {
        use crate::NativeAudioEditorOpenProgress as Progress;
        let object = binding.expected_object;
        match result {
            Ok(Progress::Settled(outcome)) => {
                let actual = match outcome {
                    crate::NativeAudioEditorOutcome::Opened { binding, .. }
                    | crate::NativeAudioEditorOutcome::Closed { binding }
                    | crate::NativeAudioEditorOutcome::ClosePending { binding, .. } => {
                        Some(binding)
                    }
                    crate::NativeAudioEditorOutcome::Refused(_) => None,
                };
                if actual.is_some_and(|actual| actual != binding) {
                    instance.native_editor_attachment = None;
                    instance.native_binding =
                        crate::native_runtime_owner::NativeHostedBinding::Unbound;
                    return Err(crate::AudioNativeOwnerError::OwnerUnavailable);
                }
                match outcome {
                    crate::NativeAudioEditorOutcome::Opened { .. } => {
                        // A single actual view attachment receipt is stable
                        // over any number of same-object parameter Plan swaps.
                        instance.native_editor_attachment = Some((lease, object));
                        instance.native_editor_detached = None;
                    }
                    crate::NativeAudioEditorOutcome::Closed { .. } => {
                        instance.native_editor_attachment = None;
                        instance.native_editor_detached = None;
                    }
                    crate::NativeAudioEditorOutcome::ClosePending { .. } if retain_cleanup => {
                        instance.native_editor_attachment = Some((lease, object));
                        instance.native_editor_detached = None;
                    }
                    crate::NativeAudioEditorOutcome::Refused(_)
                    | crate::NativeAudioEditorOutcome::ClosePending { .. } => {}
                }
                Ok(Progress::Settled(outcome))
            }
            Ok(Progress::Pending(_)) => {
                instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Unbound;
                Err(crate::AudioNativeOwnerError::OwnerUnavailable)
            }
            Err(error) => {
                instance.native_editor_attachment = None;
                instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Unbound;
                Err(error.into())
            }
        }
    }

    pub(crate) fn visit_continuity_evidence(
        &self,
        identity: crate::AudioSessionCursorIdentity,
        sample_rate: AudioSampleRate,
        visitor: &mut impl crate::AudioContinuityEvidenceVisitor,
    ) -> Result<(), AudioExecutionError> {
        for instance in &self.instances {
            let state = match instance.continuity {
                HostedProcessorContinuity::Stateless => crate::AudioProcessorCursorState::Stateless,
                HostedProcessorContinuity::Unentered => crate::AudioProcessorCursorState::Unentered,
                HostedProcessorContinuity::Failed => crate::AudioProcessorCursorState::Failed,
                HostedProcessorContinuity::Pending { epoch } => {
                    crate::AudioProcessorCursorState::WaitingForFirstSignal { epoch }
                }
                HostedProcessorContinuity::Active { epoch, next_sample } => {
                    crate::AudioProcessorCursorState::Active {
                        epoch,
                        next_input_signal_sample: mondrian_core::AudioSamplePosition::new(
                            next_sample,
                            sample_rate,
                        ),
                    }
                }
            };
            visitor.processor(crate::AudioProcessorCursorEvidence {
                identity,
                occurrence: instance.occurrence,
                state,
            })?;
        }
        Ok(())
    }

    /// Prepare only the canonical Session-owned host buffers. Native creation
    /// belongs to `populate_instances`, after all canonical Session storage checks.
    pub(crate) fn allocate_storage(
        schedule: &PreparedAudioSchedule,
        render_contract: AudioRenderContract,
    ) -> Result<Self, AudioExecutionError> {
        if !schedule.notes.matches_factory_contracts(&schedule.processors) {
            return Err(AudioExecutionError::InvalidPreparedSchedule);
        }
        let maximum_parameter_lanes = schedule
            .processors
            .iter()
            .map(|processor| processor.parameter_ids.len())
            .max()
            .unwrap_or(0);
        if schedule
            .processors
            .iter()
            .any(|processor| processor.parameter_ids.len() != processor.parameter_curves.len())
        {
            return Err(AudioExecutionError::InvalidPreparedSchedule);
        }
        let parameter_event_capacity = schedule.summary.maximum_parameter_events_per_block;
        let session_scratch_bytes = schedule
            .processors
            .iter()
            .try_fold(0_usize, |bytes, processor| {
                bytes.checked_add(processor.factory.contract().session_scratch_bytes())
            })
            .ok_or(AudioExecutionError::BufferTooLarge)?;
        if session_scratch_bytes != schedule.summary.processor_session_scratch_bytes
            || session_scratch_bytes
                .checked_add(
                    Self::note_storage_bytes(schedule)
                        .map_err(|_| AudioExecutionError::BufferTooLarge)?,
                )
                .is_none_or(|bytes| bytes > render_contract.processor_session_scratch_budget_bytes)
        {
            return Err(AudioExecutionError::InvalidPreparedSchedule);
        }
        let gain_samples = render_contract
            .max_block_frames
            .checked_mul(schedule.summary.maximum_sidechain_channels)
            .ok_or(AudioExecutionError::BufferTooLarge)?;
        // All Note storage is admitted and allocated before ANY native create.
        let mut prepared_notes = Vec::new();
        if schedule.has_note_inputs() {
            prepared_notes
                .try_reserve_exact(schedule.processors.len())
                .map_err(|_| notes::refusal("Note occurrence storage unavailable"))?;
            if prepared_notes.capacity() != schedule.processors.len() {
                return Err(notes::refusal("Note occurrence allocation exceeds admission").into());
            }
            for (slot, processor) in schedule.processors.iter().enumerate() {
                prepared_notes.push(if schedule.processor_has_note_input(slot) {
                    notes::HostedNoteState::prepare(processor.factory.note_inputs())?
                } else {
                    None
                });
            }
        }
        Ok(Self {
            instances: Vec::with_capacity(schedule.processors.len()),
            entry_binding: None,
            parameter_events: ProcessorParameterEventScratch::new(
                maximum_parameter_lanes,
                parameter_event_capacity,
            ),
            render_contract,
            maximum_parameter_lanes,
            parameter_event_capacity,
            session_scratch_bytes,
            auxiliary_pcm: vec![
                0.0;
                schedule
                    .summary
                    .maximum_processor_auxiliary_channels
                    .checked_mul(render_contract.max_block_frames)
                    .ok_or(AudioExecutionError::BufferTooLarge)?
            ],
            sidechain_frame_db: vec![0.0; render_contract.max_block_frames],
            sidechain_gains: vec![0.0; gain_samples],
            sidechain_mix_pcm: vec![
                0.0;
                schedule
                    .summary
                    .maximum_sidechain_mix_channels
                    .checked_mul(render_contract.max_block_frames)
                    .ok_or(AudioExecutionError::BufferTooLarge)?
            ],
            prepared_notes,
            generated_routing: generated_notes::GeneratedNoteRouting::allocate(
                schedule.generated_note_routes.len(),
            )?,
        })
    }

    /// Populate the already reserved occurrence storage exactly once. This
    /// private step invokes factories and may fail; it is never a commit guard.
    pub(crate) fn populate_instances(
        &mut self,
        schedule: &PreparedAudioSchedule,
        native_child_settlement: Option<&mondrian_core::NativeChildSettlementRegistrar>,
    ) -> Result<(), AudioExecutionError> {
        if !self.instances.is_empty() || self.instances.capacity() < schedule.processors.len() {
            return Err(AudioExecutionError::InvalidPreparedSchedule);
        }
        for (slot, processor) in schedule.processors.iter().enumerate() {
            let continuity = if processor.factory.contract().requires_state_entry() {
                HostedProcessorContinuity::Unentered
            } else {
                HostedProcessorContinuity::Stateless
            };
            self.instances.push(HostedProcessorInstance {
                occurrence: processor.occurrence,
                processor: processor.factory.create(native_child_settlement)?,
                continuity,
                observed_tail: None,
                notes: self.prepared_notes.get_mut(slot).and_then(Option::take),
                native_binding: crate::native_runtime_owner::NativeHostedBinding::Unbound,
                native_author_outstanding: None,
                native_reprepare_seed_bytes: 0,
                native_editor_attachment: None,
                native_editor_open_pending: None,
                native_editor_detached: None,
            });
        }
        Ok(())
    }

    pub(crate) fn installed_native_child_settlement_requirement(
        &self,
        schedule: &PreparedAudioSchedule,
    ) -> mondrian_core::NativeChildSettlementRequirement {
        use mondrian_core::NativeChildSettlementRequirement as Requirement;
        if self.instances.len() != schedule.processors.len() {
            return Requirement::Unavailable;
        }
        let mut aggregate = Requirement::NotApplicable;
        for (instance, prepared) in self.instances.iter().zip(&schedule.processors) {
            if instance.occurrence != prepared.occurrence
                || matches!(instance.continuity, HostedProcessorContinuity::Failed)
            {
                return Requirement::Unavailable;
            }
            // Use the original panic-isolated factory declaration, never the
            // author format name, resolver default or absence of callbacks.
            match prepared.factory.native_child_settlement_requirement() {
                Requirement::Unavailable => return Requirement::Unavailable,
                Requirement::Required => aggregate = Requirement::Required,
                Requirement::NotApplicable => {}
            }
        }
        aggregate
    }

    pub(crate) fn bind_native_child_settlement(
        &mut self,
        schedule: &PreparedAudioSchedule,
        registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        use mondrian_core::{
            NativeChildSettlementBinding as Binding, NativeChildSettlementError as Error,
            NativeChildSettlementRequirement as Requirement,
        };
        if self.instances.len() != schedule.processors.len() {
            registrar.mark_unavailable();
            return Err(Error::Unavailable);
        }
        let mut failure = None;
        for (instance, prepared) in self.instances.iter_mut().zip(&schedule.processors) {
            let requirement = prepared.factory.native_child_settlement_requirement();
            let result = isolate_adapter_value("native child settlement binding", || {
                instance.processor.bind_native_child_settlement(registrar)
            })
            .unwrap_or(Err(Error::Unavailable));
            let matched = matches!(
                (requirement, &result),
                (Requirement::Required, Ok(Binding::Registered))
                    | (Requirement::NotApplicable, Ok(Binding::NotApplicable))
            );
            if !matched {
                registrar.mark_unavailable();
                failure.get_or_insert_with(|| result.err().unwrap_or(Error::Unavailable));
            }
        }
        failure.map_or(Ok(()), Err)
    }

    pub(crate) fn validate_reprepare_capture(
        &mut self,
        schedule: &PreparedAudioSchedule,
        selection: &native_reprepare::ReprepareSelection,
        cancellation: &mondrian_core::ExecutionCancellationToken,
    ) -> Result<(), crate::NativeAudioReprepareError> {
        use crate::native_runtime_owner::NativeHostedBinding;
        use crate::NativeAudioReprepareError as Error;
        if self.instances.len() != schedule.processors.len()
            || selection.index >= self.instances.len()
        {
            return Err(Error::Admission("restart Hosted shape changed"));
        }
        for (index, (instance, prepared)) in
            self.instances.iter_mut().zip(&schedule.processors).enumerate()
        {
            if cancellation.is_canceled() {
                return Err(Error::Cancelled);
            }
            if instance.native_author_outstanding.is_some()
                || instance.has_unsettled_native_editor()
            {
                return Err(Error::Admission("restart author or editor work is pending"));
            }
            if !native_reprepare::note_restart_admitted(
                instance,
                index == selection.index,
                selection.cohort.request,
            ) {
                return Err(Error::Admission("restart Note ownership changed"));
            }
            let NativeHostedBinding::Installed { lease, object } = instance.native_binding else {
                if index != selection.index
                    && !instance.processor.native_observations_supported()
                    && prepared.factory.native_child_settlement_requirement()
                        == mondrian_core::NativeChildSettlementRequirement::NotApplicable
                    && isolate_adapter_call("restart peer recheck", || {
                        instance.processor.preflight_reprepare()
                    })?
                    .is_none()
                {
                    continue;
                }
                return Err(Error::Admission("retained restart binding is unavailable"));
            };
            if index == selection.index && (lease != selection.lease || object != selection.object)
            {
                return Err(Error::Admission("retained restart object changed"));
            }
            let observed = isolate_adapter_call("restart prepared Source recheck", || {
                instance.processor.preflight_native_observations(object)
            })?;
            if observed.object != Some(object) || observed.editor_cleanup.is_some() {
                return Err(Error::Admission("restart native owner or editor changed"));
            }
            crate::native_audio_author_runtime::admit_restart_source(
                observed.author.as_ref(),
                (index == selection.index).then_some(selection.cohort.request),
            )
            .map_err(|_| Error::Admission("restart author source is not closed and empty"))?;
            if index == selection.index {
                // Capture retires the serviced callback, while its issued phase
                // and the parent Session ticket remain HOLD. A fresh callback
                // must not be confused with this captured configuration.
                if observed.pending_reprepare
                    != Some(crate::NativeObservedRequest::RequestOnly(
                        selection.cohort.request,
                    ))
                {
                    return Err(Error::Admission("restart callback cohort changed"));
                }
                let cohort = isolate_adapter_call("restart captured cohort recheck", || {
                    instance.processor.native_configuration_cohort()
                })?;
                if cohort.is_some() {
                    return Err(Error::Cohort(cohort));
                }
            } else if observed.pending_reprepare.is_some() {
                return Err(Error::Admission("another native restart is pending"));
            }
        }
        Ok(())
    }

    pub(crate) fn occurrence_count(&self) -> usize {
        self.instances.len()
    }

    pub(crate) const fn maximum_parameter_lanes(&self) -> usize {
        self.maximum_parameter_lanes
    }

    pub(crate) const fn parameter_event_capacity(&self) -> usize {
        self.parameter_event_capacity
    }

    pub(crate) const fn session_scratch_bytes(&self) -> usize {
        self.session_scratch_bytes
    }

    pub(crate) fn has_failed_instance(&self) -> bool {
        self.instances
            .iter()
            .any(|instance| matches!(instance.continuity, HostedProcessorContinuity::Failed))
    }

    pub(crate) fn observed_reprepare_after_process(&self) -> Result<bool, AudioProcessorHostError> {
        for instance in &self.instances {
            if isolate_adapter_value("retained processing restart observation", || {
                instance.processor.observed_reprepare_after_process()
            })? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn preflight_native_control(
        &mut self,
        entry_program: Option<&crate::CompiledAudioProgram>,
    ) -> Result<Option<(AudioProcessorOccurrence, crate::NativeObservedRequest)>, AudioExecutionError>
    {
        use crate::native_runtime_owner::NativeHostedBinding::Installed;
        let mut replies = None;
        for index in 0..self.instances.len() {
            if let Installed { lease, object } = self.instances[index].native_binding {
                let polled = replies.as_mut().and_then(Iterator::next).or_else(|| {
                    if entry_program.is_some()
                        || !self
                            .instances
                            .get(index + 1)
                            .is_some_and(|next| matches!(next.native_binding, Installed { .. }))
                    {
                        return None;
                    }
                    let batch = poll_installed_group(&mut self.instances[index..]);
                    replies.insert(batch.into_iter().flatten()).next()
                });
                let instance = &mut self.instances[index];
                let observations = polled.unwrap_or_else(|| {
                    isolate_adapter_call("native control preflight", || {
                        instance.processor.preflight_native_observations(object)
                    })
                })?;
                if observations.object != Some(object) {
                    instance.native_editor_attachment = None;
                    instance.native_binding =
                        crate::native_runtime_owner::NativeHostedBinding::Unbound;
                    return Err(AudioProcessorHostError::PoisonedInstance.into());
                }
                match observations.editor_cleanup {
                    Some(crate::NativeAudioEditorCloseStage::ClearHostFrame) => {
                        return Err(AudioExecutionError::EditorCleanupRequired(Box::new(
                            lease.editor_target(),
                        )))
                    }
                    Some(crate::NativeAudioEditorCloseStage::RemoveView) => {
                        return Err(AudioProcessorHostError::PoisonedInstance.into())
                    }
                    None => {}
                }
                if let Some(program) = entry_program
                    && instance.notes.as_ref().is_some_and(|notes| notes.ledger.origin().is_some())
                    && matches!(
                        &crate::schedule::processor(program, instance.occurrence)
                            .map_err(|_| AudioExecutionError::InvalidPreparedSchedule)?
                            .definition,
                        mondrian_timeline::AudioProcessorDefinitionRef::Vst3 { .. }
                    )
                {
                    if instance.native_editor_attachment.is_some()
                        || instance.native_editor_detached.is_some()
                    {
                        return Err(notes::refusal(
                            "Note replacement requires the native editor to be closed",
                        )
                        .into());
                    }
                    crate::native_audio_author_runtime::closed_source(
                        observations.author.as_ref(),
                        instance.native_author_outstanding.is_some(),
                    )
                    .map_err(|reason| {
                        AudioExecutionError::NativeAuthorPending(Box::new(
                            crate::NativeAudioAuthorExecutionHold {
                                target: lease.editor_target(),
                                reason,
                            },
                        ))
                    })?;
                }
                // Preserve ordered source edits before configuration service
                // or constant parameter delivery can overwrite the controller.
                // Open edits/groups with no pending batch remain audible.
                let author = observations.author.as_ref();
                let outstanding = instance.native_author_outstanding.is_some();
                // Retained reprepare moves the callback owner before Enter
                // can bind its new epoch. The old lease cannot publish author
                // state. Admit only a dirty notice through this binding cut;
                // the normal preflight still fences the first DSP window.
                let entering_transferred = entry_program.is_some()
                    && matches!(instance.continuity, HostedProcessorContinuity::Unentered)
                    && self
                        .entry_binding
                        .as_ref()
                        .is_some_and(|(_, local)| lease.address().local != *local);
                let author_ready = if entering_transferred
                    && !outstanding
                    && author.is_some_and(|author| author.source.pending_state_dirty_only)
                {
                    crate::native_audio_author_runtime::admit_restart_source(
                        author,
                        Some(mondrian_core::NativeAudioReprepareRequest::ClapRestart),
                    )
                } else {
                    crate::native_audio_author_runtime::author_pcm_source(author, outstanding)
                };
                if let Err(reason) = author_ready {
                    return Err(AudioExecutionError::NativeAuthorPending(Box::new(
                        crate::NativeAudioAuthorExecutionHold {
                            target: lease.editor_target(),
                            reason,
                        },
                    )));
                }
                if let Some(request) = observations.pending_reprepare {
                    return Ok(Some((instance.occurrence, request)));
                }
                // This exact installed object's same snapshot already covered
                // pending flags; another PollPending round trip is redundant.
                continue;
            }
            let instance = &mut self.instances[index];
            if let Some(request) = isolate_adapter_call("pending preflight", || {
                instance.processor.preflight_reprepare()
            })? {
                return Ok(Some((instance.occurrence, request)));
            }
        }
        Ok(None)
    }

    pub(crate) fn enter_state(
        &mut self,
        program: &crate::CompiledAudioProgram,
        processors: &[PreparedProcessor],
        entry: AudioStateEntry,
        cancellation: Option<&mondrian_core::ExecutionCancellationToken>,
    ) -> Result<(), AudioExecutionError> {
        if processors.len() != self.instances.len() {
            return Err(AudioExecutionError::InvalidPreparedSchedule);
        }
        if let Some(routing) = &mut self.generated_routing {
            routing.reset();
        }
        let entry_binding = &self.entry_binding;
        for (processor, instance) in processors.iter().zip(&mut self.instances) {
            if cancellation.is_some_and(mondrian_core::ExecutionCancellationToken::is_canceled) {
                return Err(crate::AudioNativeOwnerError::Cancelled.into());
            }
            if let Some((context, _)) = entry_binding {
                context.validate(cancellation).map_err(AudioExecutionError::from)?;
            }
            if processor.occurrence != instance.occurrence {
                return Err(AudioExecutionError::InvalidPreparedSchedule);
            }
            if !processor.factory.contract().requires_state_entry() {
                if !matches!(instance.continuity, HostedProcessorContinuity::Stateless) {
                    return Err(AudioExecutionError::InvalidPreparedSchedule);
                }
                Self::bind_entered_instance(instance, entry_binding.as_ref(), cancellation)?;
                continue;
            }
            // Revoke before every actual lifecycle attempt, including failed or
            // lazy Contribution entry. A retained PID cannot preserve the lease.
            instance.native_binding = crate::native_runtime_owner::NativeHostedBinding::Unbound;
            if matches!(
                processor.occurrence.owner,
                AudioProcessorOccurrenceOwner::Contribution { .. }
            ) {
                instance.continuity = HostedProcessorContinuity::Pending { epoch: entry.epoch };
            } else {
                let signal_start_sample =
                    subtract_signal_delay(entry.start_sample, processor.input_signal_delay_frames)?;
                let replacement_required = instance
                    .notes
                    .as_ref()
                    .is_some_and(|notes| notes.requires_note_reentry_proof())
                    && matches!(
                        &crate::schedule::processor(program, instance.occurrence)
                            .map_err(|_| AudioExecutionError::InvalidPreparedSchedule)?
                            .definition,
                        mondrian_timeline::AudioProcessorDefinitionRef::Vst3 { .. }
                    );
                let pending_note_entry = match Self::take_note_entry(
                    instance,
                    entry,
                    entry_binding.as_ref(),
                    cancellation,
                    replacement_required,
                ) {
                    Ok(pending) => pending,
                    Err(error) => {
                        instance.continuity = HostedProcessorContinuity::Failed;
                        return Err(error);
                    }
                };
                if let Err(error) = isolate_adapter_call("state entry", || {
                    instance.processor.enter_state(signal_start_sample)
                }) {
                    instance.continuity = HostedProcessorContinuity::Failed;
                    return Err(error.into());
                }
                instance.continuity = HostedProcessorContinuity::Active {
                    epoch: entry.epoch,
                    next_sample: signal_start_sample,
                };
                if let Err(error) =
                    Self::bind_entered_instance(instance, entry_binding.as_ref(), cancellation)
                        .map_err(AudioExecutionError::from)
                        .and_then(|()| {
                            Self::bind_note_cold_entry(instance, pending_note_entry, entry)
                        })
                {
                    // Preserve the existing note-free cancellation evidence.
                    // A Note owner cannot resume an unconfirmed ledger entry.
                    if instance.notes.is_some() {
                        instance.continuity = HostedProcessorContinuity::Failed;
                    }
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_rack(
        &mut self,
        rack: &PreparedRack,
        processors: &[PreparedProcessor],
        score: &crate::schedule::PreparedNoteScore,
        generated_routes: &[crate::schedule::PreparedGeneratedNoteRoute],
        processor_auxiliary_buses: &[PreparedProcessorAuxiliaryBus],
        processor_output_buses: &[crate::schedule::PreparedProcessorOutputBus],
        output_pcm: &mut [Vec<f32>],
        sidechain_bindings: &[PreparedSidechainBinding],
        block: AudioExecutionBlock,
        musical_timeline: Option<&mondrian_core::PreparedMusicalTimeline>,
        sample_rate: AudioSampleRate,
        channel_layout: AudioChannelLayout,
        backend: AudioKernelBackend,
        pcm: &mut [f32],
        sidechain_source_buffers: &[Vec<f32>],
        sidechain_delay_lines: &mut [FixedDelayLine],
        processor_delay_lines: &mut [FixedDelayLine],
        sidechain_offset_frames: usize,
        cancellation: Option<&mondrian_core::ExecutionCancellationToken>,
    ) -> Result<(), AudioExecutionError> {
        let request = block.request;
        let expected_samples = request
            .frames
            .checked_mul(channel_layout.channel_count())
            .ok_or(AudioExecutionError::BufferTooLarge)?;
        if pcm.len() != expected_samples
            || sample_rate.hz() != self.render_contract.sample_rate
            || channel_layout != self.render_contract.channel_layout
            || request.frames > self.render_contract.max_block_frames
        {
            return Err(AudioExecutionError::InvalidPreparedSchedule);
        }
        let entry_binding = &self.entry_binding;
        let instances = &mut self.instances;
        let parameter_events = &mut self.parameter_events;
        let auxiliary_pcm = &mut self.auxiliary_pcm;
        let sidechain_frame_db = &mut self.sidechain_frame_db;
        let sidechain_gains = &mut self.sidechain_gains;
        let sidechain_mix_pcm = &mut self.sidechain_mix_pcm;
        let generated_routing = &mut self.generated_routing;
        let mut processor_index = rack.processors.start;
        let mut offset = 0;
        while processor_index < rack.processors.end {
            let processor = processors
                .get(processor_index)
                .ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
            let instance = instances
                .get_mut(processor_index)
                .ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
            if instance.occurrence != processor.occurrence {
                return Err(AudioExecutionError::InvalidPreparedSchedule);
            }
            Self::refuse_pending_note_entry_pcm(instance)?;
            // Finish this insert's whole input before handing the in-place
            // buffer to the next one. Only its own clock can cut its slice.
            let remaining = if offset == 0 {
                block
            } else {
                block.part(offset..request.frames)?
            };
            let (signal_request, signal_execution_start) =
                remaining.signal_prefix(processor.input_signal_delay_frames)?;
            let end = offset + signal_request.frames;
            if end < request.frames
                && (signal_request.frames == 0 || !processor.can_split_loop_locally())
            {
                return Err(AudioExecutionError::InvalidPreparedSchedule);
            }
            let channels = channel_layout.channel_count();
            let pcm = &mut pcm[offset * channels..end * channels];
            let request = AudioRenderRequest { frames: signal_request.frames, ..remaining.request };
            match instance.continuity {
                HostedProcessorContinuity::Stateless => {
                    if processor.factory.contract().requires_state_entry() {
                        return Err(AudioExecutionError::InvalidPreparedSchedule);
                    }
                }
                HostedProcessorContinuity::Unentered => {
                    return Err(AudioExecutionError::StateEntryRequired);
                }
                HostedProcessorContinuity::Failed => {
                    return Err(AudioProcessorHostError::PoisonedInstance.into());
                }
                HostedProcessorContinuity::Pending { epoch } => {
                    if let Some((context, _)) = entry_binding {
                        context.validate(cancellation)?;
                    }
                    if cancellation
                        .is_some_and(mondrian_core::ExecutionCancellationToken::is_canceled)
                    {
                        return Err(crate::AudioNativeOwnerError::Cancelled.into());
                    }
                    instance.native_binding =
                        crate::native_runtime_owner::NativeHostedBinding::Unbound;
                    if let Err(error) = isolate_adapter_call("lazy state entry", || {
                        instance.processor.enter_state(signal_execution_start)
                    }) {
                        instance.continuity = HostedProcessorContinuity::Failed;
                        return Err(error.into());
                    }
                    instance.continuity = HostedProcessorContinuity::Active {
                        epoch,
                        next_sample: signal_execution_start,
                    };
                    if let Err(error) =
                        Self::bind_entered_instance(instance, entry_binding.as_ref(), cancellation)
                    {
                        instance.continuity = HostedProcessorContinuity::Failed;
                        return Err(error.into());
                    }
                }
                HostedProcessorContinuity::Active { next_sample, .. }
                    if next_sample != signal_execution_start =>
                {
                    return Err(AudioExecutionError::InvalidPreparedSchedule);
                }
                HostedProcessorContinuity::Active { .. } => {}
            }
            let batch = prepare_parameter_event_batch(
                processor,
                signal_request,
                sample_rate,
                parameter_events,
            )?;
            let context = AudioProcessorProcessContext::new(
                signal_request,
                sample_rate,
                channel_layout,
                self.render_contract.processing_mode,
                backend,
            )
            .with_execution_start_sample(signal_execution_start)
            .with_sample_loop(block.sample_loop)
            .with_prepared_musical_timeline(musical_timeline)
            .admitted_root_window();
            let auxiliary_buses = prepare_processor_auxiliary_buses(
                processor,
                processor_auxiliary_buses,
                sidechain_bindings,
                sidechain_source_buffers,
                sidechain_delay_lines,
                signal_request,
                sample_rate,
                sidechain_offset_frames,
                auxiliary_pcm,
                sidechain_frame_db,
                sidechain_gains,
                sidechain_mix_pcm,
                backend,
            )?;
            let auxiliary_samples = auxiliary_buses
                .last()
                .map(|bus| bus.sample_range(signal_request.frames).map(|range| range.end))
                .unwrap_or(Some(0))
                .ok_or(AudioExecutionError::BufferTooLarge)?;
            processor_delay_lines
                .get_mut(processor_index)
                .ok_or(AudioExecutionError::InvalidPreparedSchedule)?
                .delay_interleaved_in_place(pcm);
            let note_origin = if instance.notes.is_some() {
                Some(notes::origin(instance)?)
            } else {
                None
            };
            let ready = if let Some(routing) = generated_routing.as_ref() {
                routing.ready(processor_index, request.start_sample, request.frames)?
            } else {
                0..0
            };
            let queued = generated_routing
                .as_ref()
                .map_or(&[][..], |routing| routing.queued(ready.clone()));
            if let Some(state) = &mut instance.notes {
                if let Err(error) = state.prepare_block(
                    score,
                    processor_index,
                    note_origin.expect("Note operation origin"),
                    AudioRenderRequest {
                        start_sample: signal_execution_start,
                        ..signal_request
                    },
                    request.start_sample,
                    block.sample_loop,
                    queued,
                    generated_routes,
                    &processor.factory.note_inputs().ports,
                ) {
                    instance.continuity = HostedProcessorContinuity::Failed;
                    return Err(error.into());
                }
            } else if !queued.is_empty() {
                return Err(AudioExecutionError::InvalidPreparedSchedule);
            }
            let is_note_producer = processor.routes_generated_notes;
            if let Some(routing) = generated_routing.as_mut() {
                routing.consume(ready);
                if is_note_producer {
                    routing.capture.clear();
                }
            }
            let output_buses = processor_output_buses
                .get(processor.output_buses.clone())
                .ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
            for bus in output_buses {
                let samples = request
                    .frames
                    .checked_mul(bus.channel_layout.channel_count())
                    .ok_or(AudioExecutionError::BufferTooLarge)?;
                output_pcm
                    .get_mut(bus.buffer_slot)
                    .and_then(|pcm| pcm.get_mut(..samples))
                    .ok_or(AudioExecutionError::InvalidPreparedSchedule)?
                    .fill(0.0);
            }
            let mut tail = None;
            let result = {
                let note_io = instance.notes.as_mut().map(|state| NoteBlockIo {
                    inputs: &state.inputs,
                    ends: &mut state.ends,
                    end_limit: state.end_limit,
                    ports: state.ports,
                    refused: &mut state.output_refused,
                });
                let mut audio = MainBusAudioIo {
                    channel_layout,
                    frames: request.frames,
                    pcm,
                    auxiliary_buses,
                    auxiliary_pcm: &auxiliary_pcm[..auxiliary_samples],
                    notes: note_io,
                    generated: generated_routing
                        .as_mut()
                        .filter(|_| is_note_producer)
                        .map(|routing| &mut routing.capture),
                    tail: &mut tail,
                    output_buses,
                    output_pcm,
                };
                isolate_adapter_call("block processing", || {
                    instance.processor.process(context, &mut audio, batch)
                })
            };
            if let Err(error) = result {
                if let AudioProcessorHostError::ReprepareRequired(
                    request @ crate::NativeObservedRequest::Cohort(_),
                ) = error
                {
                    return Err(AudioExecutionError::NativeProcessorDeferred {
                        occurrence: instance.occurrence,
                        request,
                    });
                }
                instance.continuity = HostedProcessorContinuity::Failed;
                return Err(error.into());
            }
            if let Some(tail) = tail {
                if matches!(tail, crate::AudioProcessorTail::Finite(0))
                    || !processor.factory.contract().requires_state_entry()
                {
                    instance.continuity = HostedProcessorContinuity::Failed;
                    return Err(AudioProcessorHostError::InvalidContract(
                        "processor reported an invalid live tail".to_owned(),
                    )
                    .into());
                }
                instance.observed_tail = Some(tail);
            }
            if let Some(state) = &mut instance.notes
                && let Err(error) =
                    state.accept_native_return(note_origin.expect("Note operation origin"))
            {
                instance.continuity = HostedProcessorContinuity::Failed;
                return Err(error.into());
            }
            if let Some(routing) = generated_routing.as_mut().filter(|_| is_note_producer)
                && let Err(error) =
                    routing.publish(generated_routes, processor_index, request.start_sample)
            {
                instance.continuity = HostedProcessorContinuity::Failed;
                return Err(error.into());
            }
            if let Some(slot) = processor.main_output_buffer {
                output_pcm
                    .get_mut(slot)
                    .and_then(|output| output.get_mut(..expected_samples))
                    .ok_or(AudioExecutionError::InvalidPreparedSchedule)?
                    .copy_from_slice(pcm);
            }
            if let HostedProcessorContinuity::Active { epoch, .. } = instance.continuity {
                let next_sample = signal_execution_start
                    .checked_add(
                        i64::try_from(request.frames)
                            .map_err(|_| AudioExecutionError::BufferTooLarge)?,
                    )
                    .ok_or(AudioExecutionError::BufferTooLarge)?;
                instance.continuity = HostedProcessorContinuity::Active { epoch, next_sample };
            }
            if end == block.request.frames {
                processor_index += 1;
                offset = 0;
            } else {
                offset = end;
            }
        }
        Ok(())
    }

    pub(crate) fn contribution_tail(
        &self,
        rack: &PreparedRack,
        processors: &[PreparedProcessor],
    ) -> Result<crate::AudioProcessorTail, AudioExecutionError> {
        let instances = self
            .instances
            .get(rack.processors.clone())
            .ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
        if instances.iter().all(|instance| instance.observed_tail.is_none()) {
            return Ok(rack.tail);
        }
        let prepared = processors
            .get(rack.processors.clone())
            .ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
        instances.iter().zip(prepared).try_fold(
            crate::AudioProcessorTail::None,
            |aggregate, (instance, processor)| {
                crate::schedule::accumulate_sequential_tail(
                    aggregate,
                    instance.observed_tail.unwrap_or_else(|| processor.factory.contract().tail()),
                )
                .ok_or(AudioExecutionError::BufferTooLarge)
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn parameter_events_for_test(
        &mut self,
        processors: &[PreparedProcessor],
        processor_index: usize,
        request: AudioRenderRequest,
        sample_rate: AudioSampleRate,
    ) -> Result<Vec<(ParameterId, Vec<AudioParameterEvent>)>, AudioExecutionError> {
        let processor = processors
            .get(processor_index)
            .ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
        let signal_request = AudioRenderRequest {
            transport_activity: request.transport_activity,
            start_sample: subtract_signal_delay(
                request.start_sample,
                processor.input_signal_delay_frames,
            )?,
            frames: request.frames,
        };
        let batch = prepare_parameter_event_batch(
            processor,
            signal_request,
            sample_rate,
            &mut self.parameter_events,
        )?;
        (0..batch.lane_count())
            .map(|lane| {
                let parameter_id = batch
                    .parameter_id(lane)
                    .ok_or(AudioExecutionError::InvalidPreparedSchedule)?
                    .clone();
                let events = batch
                    .events(lane)
                    .ok_or(AudioExecutionError::InvalidPreparedSchedule)?
                    .to_vec();
                Ok((parameter_id, events))
            })
            .collect()
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_processor_auxiliary_buses<'a>(
    processor: &PreparedProcessor,
    processor_auxiliary_buses: &'a [PreparedProcessorAuxiliaryBus],
    sidechain_bindings: &[PreparedSidechainBinding],
    sidechain_source_buffers: &[Vec<f32>],
    sidechain_delay_lines: &mut [FixedDelayLine],
    signal_request: AudioRenderRequest,
    sample_rate: AudioSampleRate,
    source_offset_frames: usize,
    auxiliary_pcm: &mut [f32],
    sidechain_frame_db: &mut [f64],
    sidechain_gains: &mut [f32],
    sidechain_mix_pcm: &mut [f32],
    backend: AudioKernelBackend,
) -> Result<&'a [PreparedProcessorAuxiliaryBus], AudioExecutionError> {
    let buses = processor_auxiliary_buses
        .get(processor.auxiliary_buses.clone())
        .ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
    let required_samples = buses
        .last()
        .map(|bus| bus.sample_range(signal_request.frames).map(|range| range.end))
        .unwrap_or(Some(0))
        .ok_or(AudioExecutionError::BufferTooLarge)?;
    let auxiliary_pcm = auxiliary_pcm
        .get_mut(..required_samples)
        .ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
    auxiliary_pcm.fill(0.0);
    for bus in buses {
        let range = bus
            .sample_range(signal_request.frames)
            .ok_or(AudioExecutionError::BufferTooLarge)?;
        let destination = auxiliary_pcm
            .get_mut(range)
            .ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
        let bus_samples = destination.len();
        let bus_channels = bus.channel_layout.channel_count();
        for binding_index in bus.bindings.clone() {
            let binding = sidechain_bindings
                .get(binding_index)
                .ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
            let source_start = source_offset_frames
                .checked_mul(binding.source_channels)
                .ok_or(AudioExecutionError::BufferTooLarge)?;
            let source_end = signal_request
                .frames
                .checked_mul(binding.source_channels)
                .and_then(|samples| source_start.checked_add(samples))
                .ok_or(AudioExecutionError::BufferTooLarge)?;
            let source = sidechain_source_buffers
                .get(binding.source_buffer_slot)
                .and_then(|source| source.get(source_start..source_end))
                .ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
            let delay_line = sidechain_delay_lines
                .get_mut(binding_index)
                .ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
            // The immutable matrix precedes the route's destination-width PDC.
            // Gain still evaluates at target signal time after the delay.
            let source = if let Some(mixer) = &binding.channel_mixer {
                let mapped = sidechain_mix_pcm
                    .get_mut(..bus_samples)
                    .ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
                mixer.mix_into(backend, signal_request.frames, source, mapped)?;
                &mapped[..]
            } else {
                source
            };
            if let Some(curve) = &binding.gain_automation {
                let frame_db = sidechain_frame_db
                    .get_mut(..signal_request.frames)
                    .ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
                let mut cursor = curve.initial_cursor(signal_request.start_sample);
                for (frame, value) in frame_db.iter_mut().enumerate() {
                    let sample = signal_request
                        .start_sample
                        .checked_add(
                            i64::try_from(frame)
                                .map_err(|_| AudioExecutionError::BufferTooLarge)?,
                        )
                        .ok_or(AudioExecutionError::BufferTooLarge)?;
                    *value = curve.evaluate_sample(sample, sample_rate, &mut cursor)?;
                }
                let gains = sidechain_gains
                    .get_mut(..bus_samples)
                    .ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
                dsp::expand_frame_db_to_interleaved_gains(frame_db, bus_channels, gains);
                delay_line.add_interleaved_with_gains(source, destination, gains)?;
            } else {
                let gain =
                    binding.constant_gain.ok_or(AudioExecutionError::InvalidPreparedSchedule)?;
                delay_line.add_interleaved_constant(source, destination, gain)?;
            }
        }
    }
    Ok(buses)
}

pub(crate) fn mark_unavailable_if_native_forwarding_unknown(
    registrar: &mondrian_core::NativeChildSettlementRegistrar,
    query: impl FnOnce() -> mondrian_core::NativeChildSettlementRequirement,
) {
    if !matches!(
        isolate_adapter_value("native child settlement forwarding", query),
        Ok(mondrian_core::NativeChildSettlementRequirement::Required
            | mondrian_core::NativeChildSettlementRequirement::NotApplicable)
    ) {
        registrar.mark_unavailable();
    }
}

fn isolate_adapter_call<T>(
    operation: &'static str,
    call: impl FnOnce() -> Result<T, AudioProcessorHostError>,
) -> Result<T, AudioProcessorHostError> {
    match catch_unwind(AssertUnwindSafe(call)) {
        Ok(result) => result,
        Err(_) => Err(AudioProcessorHostError::AdapterPanicked(operation)),
    }
}

fn isolate_adapter_value<T>(
    operation: &'static str,
    call: impl FnOnce() -> T,
) -> Result<T, AudioProcessorHostError> {
    match catch_unwind(AssertUnwindSafe(call)) {
        Ok(value) => Ok(value),
        Err(_) => Err(AudioProcessorHostError::AdapterPanicked(operation)),
    }
}

fn subtract_signal_delay(
    execution_sample: i64,
    signal_delay_frames: usize,
) -> Result<i64, AudioExecutionError> {
    let signal_delay =
        i64::try_from(signal_delay_frames).map_err(|_| AudioExecutionError::BufferTooLarge)?;
    execution_sample
        .checked_sub(signal_delay)
        .ok_or(AudioExecutionError::BufferTooLarge)
}

impl fmt::Debug for PreparedProcessorHost {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreparedProcessorHost")
            .field("occurrence_count", &self.instances.len())
            .field("render_contract", &self.render_contract)
            .field("maximum_parameter_lanes", &self.maximum_parameter_lanes)
            .field("parameter_event_capacity", &self.parameter_event_capacity)
            .field("session_scratch_bytes", &self.session_scratch_bytes)
            .finish()
    }
}

pub(crate) fn default_processor_resolver() -> &'static BuiltInAudioProcessorResolver {
    static RESOLVER: BuiltInAudioProcessorResolver = BuiltInAudioProcessorResolver;
    &RESOLVER
}

pub(crate) fn prepare_processor_factory(
    resolver: &dyn AudioProcessorResolver,
    processor: &crate::plan::CompiledProcessor,
    occurrence: AudioProcessorOccurrence,
    contract: AudioRenderContract,
    note_input_requested: bool,
    generated_note_capacity: usize,
    musical_timeline: Option<&mondrian_core::PreparedMusicalTimeline>,
    native_child_settlement: Option<&mondrian_core::NativeChildSettlementRegistrar>,
) -> Result<PreparedProcessorFactoryBinding, AudioProcessorHostError> {
    PreparedProcessorFactoryBinding::resolve(
        resolver,
        AudioProcessorPrepareRequest::new(
            occurrence,
            &processor.definition,
            &processor.parameters,
            processor.opaque_state.as_deref(),
            contract,
        )
        .with_note_input_requested(note_input_requested)
        .with_generated_note_capacity(generated_note_capacity)
        .with_prepared_musical_timeline(musical_timeline)
        .with_native_child_settlement_registrar(native_child_settlement),
    )
}
