//! Non-realtime retained-native configuration work, separate from plan installation.

use crate::{AudioProcessorExecutionContract, AudioProcessorHostError};
use mondrian_core::NativeAudioReprepareRequest;
use std::num::NonZeroU64;

/// Exact request identity from one exclusive native owner.
///
/// A cohort is only meaningful with the processor object that produced it. It is
/// not an author-instance identity or an occurrence/session installation ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeRequestCohort {
    /// Native callback serial, or author revision for a measured VST3 change.
    pub serial: u32,
    /// Retained cause, preserving any VST3 callback bits unknown to the host.
    pub request: NativeAudioReprepareRequest,
}

impl NativeRequestCohort {
    /// Validate one nonempty recorded native request generation.
    pub fn new(
        serial: u32,
        request: NativeAudioReprepareRequest,
    ) -> Result<Self, AudioProcessorHostError> {
        if serial == 0
            || matches!(
                request,
                NativeAudioReprepareRequest::Vst3Restart { flags: 0 }
            )
        {
            return Err(AudioProcessorHostError::InvalidContract(
                "native request cohort is empty".into(),
            ));
        }
        Ok(Self { serial, request })
    }

    /// Parameter values and processing-stable information use author
    /// delivery. The flags alone do not prove that a particular prefix is valid.
    pub(crate) const fn is_vst3_parameter_refresh(self) -> bool {
        matches!(
            self.request,
            NativeAudioReprepareRequest::Vst3Restart { flags: 4 | 16 | 20 }
        )
    }

    /// Sticky exhaustion cannot be acknowledged or wrapped into a new cohort.
    pub const fn exhausted(self) -> bool {
        self.serial == u32::MAX
    }
}

/// One pending fact from its original owner; a bare request has no cohort identity.
///
/// This is observation only, never permission to service, retire or resume DSP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeObservedRequest {
    /// A generic adapter or retained phase exposes no actual callback serial.
    RequestOnly(NativeAudioReprepareRequest),
    /// Exact source generation observed on the same native owner.
    Cohort(NativeRequestCohort),
}

impl NativeObservedRequest {
    /// Diagnostic/product-notice projection; it does not establish cohort equality.
    pub const fn request(self) -> NativeAudioReprepareRequest {
        match self {
            Self::RequestOnly(request) => request,
            Self::Cohort(cohort) => cohort.request,
        }
    }
}

/// Borrowed non-RT command for the exact retained processor object.
///
/// The caller must quiesce admitted DSP/output before servicing. Constant values
/// occupy the full prepared lane order, in canonical definition coordinates; the
/// caller must establish that every present canonical curve is constant. None
/// lanes remain native-owned. This command does not evaluate curves or authorize
/// a new plan, PDC or Clock Master.
pub struct NativeConfigurationControlRequest<'a> {
    /// Non-consuming snapshot expected by the caller.
    pub expected_cohort: NativeRequestCohort,
    /// Distinguishes this service result from any other attempted installation.
    pub control_token: NonZeroU64,
    /// Full ordered ownership profile: None preserves native configuration;
    /// Some is an explicit canonical constant, never a sampled controller value.
    pub canonical_constant_values: &'a [Option<f64>],
    /// Upper bound on the returned canonical native configuration bytes.
    pub configuration_limit_bytes: usize,
    /// Additional request/capture/envelope byte buffers, excluding retained owners.
    pub control_buffer_grant_bytes: usize,
}

/// Typed capability refusals leave the native owner blocked and requests pending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeConfigurationRefusal {
    /// The native adapter does not provide this retained-control capability.
    UnsupportedAdapter,
    /// The bounded serial space is exhausted and cannot be safely retired.
    SerialExhausted,
    /// Structural, parameter-schema or unknown flags need a broader rebuild.
    UnsupportedRequest,
    /// Exact constant scalar configuration is unavailable or not representable.
    UnsupportedConstantProfile,
    /// Activated buses or structural parameter metadata differ from admission.
    MetadataChanged,
    /// The native state extension does not expose reusable configuration.
    ConfigurationUnavailable,
    /// The native state writer exceeded its admitted fixed extent.
    ConfigurationTooLarge,
    /// Additional host byte buffers cannot fit the explicit control grant.
    BufferGrantExceeded,
    /// An already granted fixed host allocation could not be obtained.
    ///
    /// This is temporary host resource refusal, separate from an insufficient
    /// byte grant or missing plugin state capability; the child remains retained.
    HostAllocationUnavailable,
    /// This child already holds a serviced candidate and cannot process old PCM.
    AwaitingInstallation,
}

/// Native configuration codec; state bytes are configuration, never a DSP checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeConfigurationFormat {
    /// Canonical VST3 host component/controller envelope.
    Vst3ComponentAndController,
    /// Bytes written by CLAP PluginState.
    ClapState,
}

pub(super) const VST3_LATENCY_CHANGED: u32 = 1 << 3;

impl NativeConfigurationFormat {
    // Exact ABI/request mapping. The owning worker still validates the routes.
    pub(crate) const fn for_retained_restart(request: NativeAudioReprepareRequest) -> Option<Self> {
        const VST3_RETAINED_RESTART_FLAGS: u32 = (1 << 1)
            | VST3_LATENCY_CHANGED
            | NativeAudioReprepareRequest::VST3_NOTE_EXPRESSION_CHANGED
            | NativeAudioReprepareRequest::VST3_MIDI_ASSIGNMENT_CHANGED;
        match request {
            NativeAudioReprepareRequest::ClapRestart => Some(Self::ClapState),
            NativeAudioReprepareRequest::Vst3ObservedLatencyChange => {
                Some(Self::Vst3ComponentAndController)
            }
            NativeAudioReprepareRequest::Vst3Restart { flags }
                if flags != 0 && flags & !VST3_RETAINED_RESTART_FLAGS == 0 =>
            {
                Some(Self::Vst3ComponentAndController)
            }
            _ => None,
        }
    }

    // Requested capture/envelope byte buffers only, excluding request values.
    // VST3 has at most two state streams plus one canonical envelope. Using 3N
    // avoids depending on the private SDK header size or single-component form.
    pub(crate) const fn capture_byte_buffer_bound(self, state_limit: usize) -> Option<usize> {
        match self {
            Self::ClapState => Some(state_limit),
            Self::Vst3ComponentAndController => state_limit.checked_mul(3),
        }
    }
}

/// Additional byte-buffer evidence; not a complete native resource admission.
///
/// Descriptors, retained payloads, COM/port/bus structures and vendor-private
/// allocations still require the full canonical owner ledger before installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeControlBufferReceipt {
    /// Child request values allocation, if owned by the control decoder.
    pub request_value_capacity_bytes: usize,
    /// Fixed native stream payload buffers while the state writer runs.
    pub capture_payload_bytes: usize,
    /// Actual capacity of the transferable state envelope/buffer.
    pub configuration_capacity_bytes: usize,
}

impl NativeControlBufferReceipt {
    /// Checked peak of the additional byte-buffer owners within the child.
    pub fn peak_bytes(self) -> Option<usize> {
        self.request_value_capacity_bytes
            .checked_add(self.capture_payload_bytes)?
            .checked_add(self.configuration_capacity_bytes)
    }
}

/// Observed retained-component candidate awaiting a separate exact installation.
#[derive(Debug, PartialEq, Eq)]
pub struct NativeConfigurationCandidate {
    /// Exact consumed cohort; subsequent callbacks remain independently pending.
    pub serviced_cohort: NativeRequestCohort,
    /// The control attempt that produced this candidate.
    pub control_token: NonZeroU64,
    /// Real latency/tail facts queried after legal activation in the unchanged mode.
    pub observed_contract: AudioProcessorExecutionContract,
    /// Activated VST3 Tuning capability by native event input ordinal.
    pub vst3_tuning_channels: Option<[u16; crate::AUDIO_NOTE_INPUT_PORTS]>,
    /// Identifies the state codec without guessing from opaque bytes.
    pub format: NativeConfigurationFormat,
    /// Transferred owned state allocation; not cloned during service publication.
    pub configuration: Vec<u8>,
    /// Additional capture/request/envelope owners and overlapping extent.
    pub buffers: NativeControlBufferReceipt,
    /// Parent decoded state allocation; zero for a child-local/direct candidate.
    ///
    /// Child and parent live in different processes and must be attributed to
    /// different accounting owners, even when their state bytes are identical.
    pub parent_configuration_capacity_bytes: usize,
    /// Input labels from the correlated, inactive CLAP port capture.
    pub input_port_names: Option<super::NativeAudioPortNameRows>,
}

/// One admissible input from the stopped CLAP instance, in actual ABI order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeClapNoteInput {
    /// Stable ID declared by the plug-in for this input.
    pub native_id: u32,
    /// Current ABI index, which may differ from the prepared graph slot.
    pub native_index: u16,
    /// Delivery and completion policy selected by the adapter.
    pub completion: crate::AudioNoteCompletionPolicy,
    pub channel_input: crate::AudioChannelInput,
}

/// The complete eligible Note census of one stopped restart. An empty census
/// means every previously admitted Note input was removed or lost its dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeClapNoteInputProposal {
    /// The still-pending native restart.
    pub observed_cohort: NativeRequestCohort,
    /// The stopped service attempt which observed these inputs.
    pub control_token: NonZeroU64,
    ports: [Option<NativeClapNoteInput>; crate::AUDIO_NOTE_INPUT_PORTS],
    count: u8,
}

impl NativeClapNoteInputProposal {
    pub(super) fn new(
        observed_cohort: NativeRequestCohort,
        control_token: NonZeroU64,
    ) -> Result<Self, &'static str> {
        if observed_cohort.request != NativeAudioReprepareRequest::ClapRestart
            || observed_cohort.serial == 0
            || observed_cohort.exhausted()
        {
            return Err("invalid CLAP Note proposal cohort");
        }
        Ok(Self {
            observed_cohort,
            control_token,
            ports: [None; crate::AUDIO_NOTE_INPUT_PORTS],
            count: 0,
        })
    }

    /// The complete eligible inputs in native order.
    pub fn ports(&self) -> impl ExactSizeIterator<Item = &NativeClapNoteInput> {
        self.ports[..usize::from(self.count)].iter().map(|row| row.as_ref().unwrap())
    }

    pub(super) fn push(&mut self, port: NativeClapNoteInput) -> Result<(), &'static str> {
        if port.native_id == u32::MAX
            || port.channel_input == crate::AudioChannelInput::Vst3Mapped
            || usize::from(port.native_index) >= crate::AUDIO_NOTE_INPUT_PORTS
            || self.ports().last().is_some_and(|prior| prior.native_index >= port.native_index)
            || self.ports().any(|prior| prior.native_id == port.native_id)
        {
            return Err("invalid CLAP Note proposal port");
        }
        let row = self
            .ports
            .get_mut(usize::from(self.count))
            .ok_or("CLAP Note proposal is full")?;
        *row = Some(port);
        self.count += 1;
        Ok(())
    }
}

/// Non-RT result; none of these variants unblocks DSP or installs a prepared plan.
#[derive(Debug, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "The bounded port observations are part of the admitted inline control owner."
)]
pub enum NativeConfigurationControlOutcome {
    /// Native component is activated but stopped; old contract remains blocked.
    ReadyForInstall(NativeConfigurationCandidate),
    /// Legally observed while inactive; no activation or mapping migration yet.
    AudioPortsChanged(super::NativeAudioPortProposal),
    /// The stopped CLAP instance requires replacement admission of its Note inputs.
    ClapNoteInputsChanged {
        /// Complete eligible Note census.
        notes: NativeClapNoteInputProposal,
        /// PCM geometry from the same stop, when it also changed.
        audio: Option<super::NativeAudioPortProposal>,
    },
    /// A newer callback invalidated the expected cohort; no automatic retry follows.
    StillPending(Option<NativeRequestCohort>),
    /// This bounded service cannot safely provide the requested capability.
    CapabilityRefused(NativeConfigurationRefusal),
}

/// Worker-local phase independent of authored generations and Undo/dirty state.
pub(super) enum NativeConfigurationPhase {
    /// Already admitted root-window work still follows its original contract.
    Admitted,
    /// A non-RT service has started; no further old-contract DSP is legal.
    Blocked(NativeAudioReprepareRequest),
    /// An exact inactive port observation remains owned by the stopped child.
    AudioPortsProposed(super::NativeAudioPortProposal),
    /// This exact census owns the stopped instance until Note admission or teardown.
    ClapNoteInputsProposed {
        notes: NativeClapNoteInputProposal,
        audio: Option<super::NativeAudioPortProposal>,
    },
    /// Replacement port buffers are inactive and have no right to a shared mapping.
    AudioPortsStaged(super::NativeAudioPortBufferReceipt),
    /// Native PCM may have been replaced. Only the staged-port transaction can
    /// authorize a candidate, even if another service call arrives.
    PortReprepareHeld(NativeAudioReprepareRequest),
    /// Native activation/state captured; graph and transport installation are
    /// still outstanding. An old-layout seed must never authorize processing.
    AudioPortsCaptured {
        proposal: super::NativeAudioPortProposal,
        candidate: super::native_configuration_seed::ReadyNativeConfiguration,
    },
    /// A complete serviced candidate exists, awaiting exact plan installation.
    ReadyForInstall {
        request: NativeAudioReprepareRequest,
        control_token: NonZeroU64,
        candidate: super::native_configuration_seed::ReadyNativeConfiguration,
    },
}

impl NativeConfigurationPhase {
    pub(super) fn arm_ports(
        &mut self,
        proposal: super::NativeAudioPortProposal,
        ticket: super::NativeConfigurationSeedTicket,
    ) -> bool {
        if !matches!(self, Self::AudioPortsCaptured { proposal: p, candidate }
            if *p == proposal && candidate.ticket() == ticket)
        {
            return false;
        }
        let Self::AudioPortsCaptured { candidate, .. } =
            std::mem::replace(self, Self::Blocked(proposal.observed_cohort.request))
        else {
            unreachable!()
        };
        *self = Self::ReadyForInstall {
            request: proposal.observed_cohort.request,
            control_token: proposal.control_token,
            candidate,
        };
        true
    }

    pub(super) fn issued_ports(
        proposal: super::NativeAudioPortProposal,
        candidate: &NativeConfigurationCandidate,
    ) -> Self {
        Self::AudioPortsCaptured {
            proposal,
            candidate: super::native_configuration_seed::ReadyNativeConfiguration::issued(
                candidate,
            ),
        }
    }

    pub(super) fn issued(candidate: &NativeConfigurationCandidate) -> Self {
        Self::ReadyForInstall {
            request: candidate.serviced_cohort.request,
            control_token: candidate.control_token,
            candidate: super::native_configuration_seed::ReadyNativeConfiguration::issued(
                candidate,
            ),
        }
    }

    pub(super) fn seed_ticket(&self) -> Option<super::NativeConfigurationSeedTicket> {
        match self {
            Self::ReadyForInstall { candidate, .. } => Some(candidate.ticket()),
            _ => None,
        }
    }

    pub(super) fn stage_seed(
        &mut self,
        seed: super::NativeConfigurationOwnedSeed,
    ) -> super::NativeConfigurationSeedOutcome {
        match self {
            Self::ReadyForInstall { candidate, .. } => candidate.stage(seed),
            _ => super::NativeConfigurationSeedOutcome::Refused(
                super::NativeConfigurationSeedRefusal::StaleTicket,
            ),
        }
    }

    pub(super) fn seed_receipt(
        &self,
        ticket: super::NativeConfigurationSeedTicket,
    ) -> Result<super::NativeConfigurationSeedReceipt, super::NativeConfigurationSeedRefusal> {
        match self {
            Self::ReadyForInstall { candidate, .. } if candidate.ticket() == ticket => candidate
                .staged_receipt()
                .ok_or(super::NativeConfigurationSeedRefusal::SeedNotStaged),
            _ => Err(super::NativeConfigurationSeedRefusal::StaleTicket),
        }
    }

    pub(super) fn take_seed(
        &mut self,
        ticket: super::NativeConfigurationSeedTicket,
    ) -> Result<
        (Vec<u8>, super::NativeConfigurationSeedReceipt),
        super::NativeConfigurationSeedRefusal,
    > {
        match self {
            Self::ReadyForInstall { candidate, .. } => candidate.take_seed(ticket),
            _ => Err(super::NativeConfigurationSeedRefusal::StaleTicket),
        }
    }

    pub(super) const fn blocked_request(&self) -> Option<NativeAudioReprepareRequest> {
        match self {
            Self::Admitted => None,
            Self::Blocked(request)
            | Self::PortReprepareHeld(request)
            | Self::ReadyForInstall { request, .. } => Some(*request),
            Self::AudioPortsProposed(proposal) => Some(proposal.observed_cohort.request),
            Self::ClapNoteInputsProposed { audio: Some(proposal), .. } => {
                Some(proposal.observed_cohort.request)
            }
            Self::ClapNoteInputsProposed { notes, audio: None } => {
                Some(notes.observed_cohort.request)
            }
            Self::AudioPortsStaged(receipt) => {
                Some(receipt.request.proposal.observed_cohort.request)
            }
            Self::AudioPortsCaptured { proposal, .. } => Some(proposal.observed_cohort.request),
        }
    }

    pub(super) const fn ready_token(&self) -> Option<NonZeroU64> {
        match self {
            Self::ReadyForInstall { control_token, .. } => Some(*control_token),
            Self::AudioPortsCaptured { candidate, .. } => Some(candidate.ticket().control_token),
            _ => None,
        }
    }
}

pub(super) fn observed_contract(
    original: AudioProcessorExecutionContract,
    latency: usize,
    tail: crate::AudioProcessorTail,
) -> Result<AudioProcessorExecutionContract, AudioProcessorHostError> {
    AudioProcessorExecutionContract::new(
        latency,
        tail,
        original.requires_state_entry(),
        original.realtime_capable(),
        original.offline_capable(),
        original.session_scratch_bytes(),
    )
}

pub(super) struct FixedConfigurationWriter {
    bytes: crate::NativeHostFixedBytes,
}

impl FixedConfigurationWriter {
    pub(super) fn new(limit: usize, grant: usize) -> Result<Self, NativeConfigurationRefusal> {
        let bytes =
            crate::NativeHostFixedBytes::new(limit, grant).map_err(|error| match error {
                crate::NativeHostBufferError::ExtentOverflow
                | crate::NativeHostBufferError::GrantExceeded { .. } => {
                    NativeConfigurationRefusal::BufferGrantExceeded
                }
                crate::NativeHostBufferError::AllocationUnavailable => {
                    NativeConfigurationRefusal::HostAllocationUnavailable
                }
            })?;
        Ok(Self { bytes })
    }

    pub(super) fn capacity(&self) -> usize {
        self.bytes.allocation_layout().bytes
    }

    pub(super) fn finish(self) -> Result<Vec<u8>, NativeConfigurationRefusal> {
        // Box-to-Vec transfer preserves the same allocation and full admitted
        // capacity. No shrink/copy moves resource demand outside this receipt.
        self.bytes
            .into_payload_vector()
            .map_err(|_| NativeConfigurationRefusal::ConfigurationTooLarge)
    }
}

impl std::io::Write for FixedConfigurationWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        std::io::Write::write(&mut self.bytes, bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(&mut self.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn captured_input_change_cannot_stage_or_commit_an_old_geometry_seed() {
        let cohort = NativeRequestCohort::new(3, NativeAudioReprepareRequest::ClapRestart).unwrap();
        let token = NonZeroU64::new(9).unwrap();
        let proposal = super::super::NativeAudioPortProposal::new(cohort, token).unwrap();
        let candidate = NativeConfigurationCandidate {
            serviced_cohort: cohort,
            control_token: token,
            observed_contract: AudioProcessorExecutionContract::new(
                3,
                crate::AudioProcessorTail::Finite(3),
                true,
                true,
                true,
                0,
            )
            .unwrap(),
            format: NativeConfigurationFormat::ClapState,
            configuration: vec![0],
            buffers: NativeControlBufferReceipt {
                request_value_capacity_bytes: 0,
                capture_payload_bytes: 0,
                configuration_capacity_bytes: 1,
            },
            parent_configuration_capacity_bytes: 0,
            input_port_names: None,
            vst3_tuning_channels: None,
        };
        let ticket = super::super::NativeConfigurationSeedTicket::from_candidate(&candidate);
        let mut phase = NativeConfigurationPhase::issued_ports(proposal, &candidate);
        assert_eq!(phase.blocked_request(), Some(cohort.request));
        assert_eq!(phase.ready_token(), Some(token));
        assert_eq!(phase.seed_ticket(), None);
        assert!(matches!(
            phase.stage_seed(super::super::NativeConfigurationOwnedSeed {
                ticket,
                configuration: vec![0],
                seed_capacity_grant_bytes: 1,
            }),
            super::super::NativeConfigurationSeedOutcome::Refused(
                super::super::NativeConfigurationSeedRefusal::StaleTicket
            )
        ));
        assert!(phase.seed_receipt(ticket).is_err());
        assert!(phase.take_seed(ticket).is_err());
        let mut wrong = ticket;
        wrong.control_token = NonZeroU64::new(10).unwrap();
        assert!(!phase.arm_ports(proposal, wrong));
        assert_eq!(phase.seed_ticket(), None);
        assert!(phase.arm_ports(proposal, ticket));
        assert_eq!(phase.seed_ticket(), Some(ticket));
        assert_eq!(phase.blocked_request(), Some(cohort.request));
        assert_eq!(
            NativeConfigurationPhase::issued(&candidate).seed_ticket(),
            Some(ticket)
        );
    }

    #[test]
    fn retained_restart_format_requires_exact_abi_flags_and_preserves_capture_bounds() {
        use NativeAudioReprepareRequest::{ClapRestart, Vst3Restart};
        assert_eq!(
            NativeConfigurationFormat::for_retained_restart(ClapRestart),
            Some(NativeConfigurationFormat::ClapState)
        );
        let note = NativeAudioReprepareRequest::VST3_NOTE_EXPRESSION_CHANGED;
        let midi = NativeAudioReprepareRequest::VST3_MIDI_ASSIGNMENT_CHANGED;
        for flags in [2, 8, 2 | 8, note, note | 8, midi, midi | note, midi | 2] {
            assert_eq!(
                NativeConfigurationFormat::for_retained_restart(Vst3Restart { flags }),
                Some(NativeConfigurationFormat::Vst3ComponentAndController)
            );
        }
        for flags in [0, 1, 4, 2 | 4, 9, 12, u32::MAX] {
            assert_eq!(
                NativeConfigurationFormat::for_retained_restart(Vst3Restart { flags }),
                None
            );
        }
        for n in [0, 1, 64 * 1024, usize::MAX / 3] {
            assert_eq!(
                NativeConfigurationFormat::ClapState.capture_byte_buffer_bound(n),
                Some(n)
            );
            assert_eq!(
                NativeConfigurationFormat::Vst3ComponentAndController.capture_byte_buffer_bound(n),
                Some(n * 3)
            );
        }
        assert_eq!(
            NativeConfigurationFormat::ClapState.capture_byte_buffer_bound(usize::MAX),
            Some(usize::MAX)
        );
        assert_eq!(
            NativeConfigurationFormat::Vst3ComponentAndController
                .capture_byte_buffer_bound(usize::MAX / 3 + 1),
            None
        );
        assert_eq!(
            NativeConfigurationFormat::Vst3ComponentAndController
                .capture_byte_buffer_bound(usize::MAX),
            None
        );
    }

    #[test]
    fn native_configuration_writer_ignored_overflow_never_publishes_truncated_state() {
        let mut writer = FixedConfigurationWriter::new(4, 4).expect("fixed grant");
        let capacity = writer.capacity();
        writer.write_all(&[1, 2, 3, 4]).expect("at limit");
        assert!(writer.write_all(&[5]).is_err());
        assert_eq!(writer.capacity(), capacity);
        assert_eq!(
            writer.finish(),
            Err(NativeConfigurationRefusal::ConfigurationTooLarge)
        );
    }

    #[test]
    fn native_configuration_writer_transfer_preserves_capacity_and_byte_budget() {
        assert!(matches!(
            FixedConfigurationWriter::new(4, 3),
            Err(NativeConfigurationRefusal::BufferGrantExceeded)
        ));
        let mut writer = FixedConfigurationWriter::new(4, 4).expect("grant");
        writer.write_all(&[1, 2]).expect("partial state");
        let capacity = writer.capacity();
        let state = writer.finish().expect("capture");
        assert_eq!(state, [1, 2]);
        assert_eq!(state.capacity(), capacity);
        assert_eq!(
            NativeControlBufferReceipt {
                request_value_capacity_bytes: 8,
                capture_payload_bytes: 4,
                configuration_capacity_bytes: capacity
            }
            .peak_bytes(),
            Some(12 + capacity)
        );
    }
}
