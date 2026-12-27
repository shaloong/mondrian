//! Actual restored-instance Note input binding and one raw callback source.
//! No event scheduler, voice ledger, author state or DSP qualification lives here.

use super::clap_discovery::{invalid, unavailable};
use super::clap_note_port_metadata::{
    validate_factory_plugin_id, visit_ports, NotePortDirection, NotePortFingerprint,
};
use super::clap_project_state::ClapProjectState;
use super::clap_worker::{configure_render_mode, ClapHost, ClapHostShared, ClapNativeHostShared};
use super::native_request_cohort::{NativeRequestMarker, RecordedRequestCohort};
use crate::{
    AudioNoteCompletionPolicy, AudioNoteExecutionLimits, AudioProcessorHostError,
    AudioProcessorNoteInputContract, AudioProcessorNoteInputPort, AudioRenderContract,
};
use clack_extensions::thread_check::HostThreadCheckImpl;
use clack_host::prelude::{HostInfo, PluginEntry, PluginInstance};
use serde::{Deserialize, Serialize};
use std::fmt::Write;
use std::sync::atomic::{AtomicU32, Ordering};

const NATIVE_CLAP_DIALECT: u32 = clap_sys::ext::note_ports::CLAP_NOTE_DIALECT_CLAP as u32;
const MIDI1_DIALECT: u32 = clap_sys::ext::note_ports::CLAP_NOTE_DIALECT_MIDI as u32;
const MIDI2_DIALECT: u32 = clap_sys::ext::note_ports::CLAP_NOTE_DIALECT_MIDI2 as u32;
pub(super) const SUPPORTED_DIALECTS: u32 = NATIVE_CLAP_DIALECT | MIDI1_DIALECT | MIDI2_DIALECT;
const KNOWN_DIALECTS: u32 = 15;
const RESCAN_ALL: u32 = 1;
const RESCAN_NAMES: u32 = 2;
const KEY_CAPACITY: usize = 26;

#[derive(Clone, Copy)]
#[repr(u8)]
pub(super) enum NotePortFailure {
    WrongThread,
    DisabledOperation,
    UnknownFlags,
    ActiveAll,
    ExhaustedCohort,
}

/// One actual SDK services owner: inline by default, retained only for complete processing offers
/// query destruction observation. Raw callback flags are monotonic
/// evidence; only the exact successfully scanned legal cohort may be retired.
pub(super) struct NotePortRequests {
    cohort: NativeRequestMarker,
    observed_flags: AtomicU32,
    failures: AtomicU32,
}
impl NotePortRequests {
    pub(super) const fn new() -> Self {
        Self {
            cohort: NativeRequestMarker::new(),
            observed_flags: AtomicU32::new(0),
            failures: AtomicU32::new(0),
        }
    }
    pub(super) fn fail(&self, failure: NotePortFailure) {
        self.failures.fetch_or(1 << failure as u8, Ordering::Release);
    }
    pub(super) fn record(&self, flags: u32, actual_main: bool, enabled: bool, active: bool) {
        self.observed_flags.fetch_or(flags, Ordering::AcqRel);
        if !actual_main {
            self.fail(NotePortFailure::WrongThread);
            return;
        }
        if !enabled {
            self.fail(NotePortFailure::DisabledOperation);
            return;
        }
        // Only legitimate actual-main callbacks mutate the existing cohort.
        // Foreign callback refusal touches only immutable shared atomic fields.
        self.cohort.record(flags);
        if flags & !(RESCAN_ALL | RESCAN_NAMES) != 0 {
            self.fail(NotePortFailure::UnknownFlags);
        }
        if flags & RESCAN_ALL != 0 && active {
            self.fail(NotePortFailure::ActiveAll);
        }
        if self.cohort.snapshot().exhausted() {
            self.fail(NotePortFailure::ExhaustedCohort);
        }
    }
    pub(super) fn snapshot(&self) -> RecordedRequestCohort {
        self.cohort.snapshot()
    }
    pub(super) fn check(&self) -> Result<(), AudioProcessorHostError> {
        let failures = self.failures.load(Ordering::Acquire);
        if failures != 0 {
            return Err(unavailable(format!(
                "CLAP Note ports callback unavailable: failure_bits={failures:#x} raw_flags={:#x}",
                self.observed_flags.load(Ordering::Acquire)
            )));
        }
        Ok(())
    }
    pub(super) fn retire_scanned(
        &self,
        captured: RecordedRequestCohort,
    ) -> Result<(), AudioProcessorHostError> {
        self.check()?;
        if self.snapshot() != captured || captured.pending() && !self.cohort.retire(captured) {
            return Err(unavailable("CLAP Note ports changed during actual scan"));
        }
        self.check()?;
        if self.snapshot().pending() {
            return Err(unavailable("CLAP Note ports has a newer unscanned cohort"));
        }
        Ok(())
    }
}

/// A host offer bounded by the existing shared finite limits, independent of
/// plugin names, claimed voice counts or instrument classification.
pub(super) const fn offered_limits() -> AudioNoteExecutionLimits {
    AudioNoteExecutionLimits {
        input_events: crate::AUDIO_NOTE_EVENTS_PER_BLOCK,
        output_ends: crate::AUDIO_NOTE_ENDS_PER_BLOCK,
        retained_records: crate::AUDIO_NOTE_RECORDS,
        live_voices: crate::AUDIO_NOTE_RECORDS,
    }
}

pub(super) fn offered_limits_for(
    ports: &[AudioProcessorNoteInputPort],
) -> AudioNoteExecutionLimits {
    limits_for_ports(offered_limits(), ports)
}

fn limits_for_ports(
    mut limits: AudioNoteExecutionLimits,
    ports: &[AudioProcessorNoteInputPort],
) -> AudioNoteExecutionLimits {
    if ports.iter().all(|port| port.completion.completes_on_off_block()) {
        limits.output_ends = 0;
        limits.live_voices = 0;
    }
    limits
}

pub(super) fn validate_clap_contract(
    contract: &AudioProcessorNoteInputContract,
) -> Result<(), AudioProcessorHostError> {
    contract.validate()?;
    if contract.ports.iter().any(|port| port.channel_count != 16) {
        return Err(unavailable(
            "CLAP Note execution requires sixteen admitted channels per port",
        ));
    }
    if contract
        .ports
        .iter()
        .any(|port| port.supports_choke == port.completion.uses_key_address())
    {
        return Err(invalid(
            "CLAP Note Choke capability differs from the admitted dialect",
        ));
    }
    if contract
        .ports
        .iter()
        .any(|port| port.channel_input == crate::AudioChannelInput::Vst3Mapped)
    {
        return Err(invalid(
            "CLAP channel input must use an actual MIDI dialect",
        ));
    }
    Ok(())
}

pub(super) fn validate_clap_completion(
    contract: &AudioProcessorNoteInputContract,
    note_only: bool,
) -> Result<(), AudioProcessorHostError> {
    validate_clap_contract(contract)?;
    if contract.ports.iter().any(|port| match port.completion {
        AudioNoteCompletionPolicy::NativeEnd => note_only,
        AudioNoteCompletionPolicy::SuccessfulOffBlock => !note_only,
        AudioNoteCompletionPolicy::SuccessfulKeyOffBlock
        | AudioNoteCompletionPolicy::SuccessfulUmpKeyOffBlock => false,
    }) {
        return Err(invalid(
            "CLAP Note completion differs from the native audio geometry",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum ClapNoteDialect {
    #[default]
    Native,
    Midi1,
    Midi2,
}

impl ClapNoteDialect {
    fn completion(self, note_only: bool) -> AudioNoteCompletionPolicy {
        match self {
            // The effect consumes the input gesture. Its generated downstream
            // notes have independent lifetimes in the Session route ledger.
            Self::Native if note_only => AudioNoteCompletionPolicy::SuccessfulOffBlock,
            Self::Native => AudioNoteCompletionPolicy::NativeEnd,
            Self::Midi1 => AudioNoteCompletionPolicy::SuccessfulKeyOffBlock,
            Self::Midi2 => AudioNoteCompletionPolicy::SuccessfulUmpKeyOffBlock,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ClapNoteRoute {
    pub(super) index: u16,
    pub(super) dialect: ClapNoteDialect,
}

/// Prepared slots stay stable across a native port reordering. Only this
/// adapter translates those slots into the current CLAP ABI indices.
#[derive(Clone, Copy, Default)]
pub(super) struct ClapNotePorts<'a> {
    pub(super) prepared: &'a [AudioProcessorNoteInputPort],
    pub(super) routes: &'a [ClapNoteRoute],
}

pub(super) struct RestoredNoteInputs {
    pub(super) contract: AudioProcessorNoteInputContract,
    fingerprints: [NotePortFingerprint; crate::AUDIO_NOTE_INPUT_PORTS],
    scanned_count: usize,
    host_dialects: u32,
    note_only: bool,
    routes: [ClapNoteRoute; crate::AUDIO_NOTE_INPUT_PORTS],
}

impl RestoredNoteInputs {
    pub(super) fn ports(&self) -> ClapNotePorts<'_> {
        let prepared = &self.contract.ports;
        ClapNotePorts { prepared, routes: &self.routes[..prepared.len()] }
    }

    fn bind_routes(&mut self) {
        let native = &self.fingerprints[..self.scanned_count];
        for (route, port) in self.routes.iter_mut().zip(&self.contract.ports) {
            let index = native
                .iter()
                .position(|row| row.id == port.native_id)
                .expect("validated Note port is present in the native census");
            let dialect = admitted_dialect(native[index], index, self.host_dialects)
                .expect("validated Note port preference")
                .expect("validated Note port has a supported dialect");
            *route = ClapNoteRoute { index: index as u16, dialect };
        }
    }

    fn align_to_prepared(&mut self, expected: &AudioProcessorNoteInputContract) -> bool {
        let ports = &mut self.contract.ports;
        if self.contract.limits != expected.limits || ports.len() != expected.ports.len() {
            return false;
        }
        for (index, bound) in expected.ports.iter().enumerate() {
            let Some(relative) = ports[index..].iter().position(|actual| {
                actual.native_id == bound.native_id
                    && actual.port_key == bound.port_key
                    && actual.channel_count == bound.channel_count
                    && actual.completion == bound.completion
                    && actual.supports_choke == bound.supports_choke
                    && actual.supports_pressure == bound.supports_pressure
                    && actual.channel_input == bound.channel_input
            }) else {
                return false;
            };
            ports.swap(index, index + relative);
            // The public descriptor retains its startup ABI census. Only the
            // adapter's owned translation follows the live native ordering.
            ports[index].native_index = bound.native_index;
        }
        self.bind_routes();
        true
    }

    pub(super) fn allocated_bytes(&self) -> Result<usize, AudioProcessorHostError> {
        self.contract.allocated_bytes()
    }
    pub(super) fn reservation_bytes(count: usize) -> Result<usize, AudioProcessorHostError> {
        if count > crate::AUDIO_NOTE_INPUT_PORTS {
            return Err(invalid("CLAP Note port count exceeds bound"));
        }
        std::alloc::Layout::array::<AudioProcessorNoteInputPort>(count)
            .map_err(|_| invalid("CLAP Note binding reservation overflowed"))?
            .size()
            .checked_add(
                count
                    .checked_mul(KEY_CAPACITY)
                    .ok_or_else(|| invalid("CLAP Note keys overflowed"))?,
            )
            .ok_or_else(|| invalid("CLAP Note binding reservation overflowed"))
    }
}

fn check_role(
    shared: &ClapNativeHostShared,
    require_inactive: bool,
) -> Result<(), AudioProcessorHostError> {
    if !shared.control.is_main_thread() || shared.control.note_dialects == 0 {
        return Err(unavailable(
            "CLAP Note negotiation requires its explicit actual-main operation",
        ));
    }
    if require_inactive && shared.services.active.load(Ordering::Acquire) {
        return Err(unavailable(
            "CLAP full Note scan requires the actual inactive instance",
        ));
    }
    shared.services.note_ports.check()
}

fn check_restart(current: bool) -> Result<(), AudioProcessorHostError> {
    if !current {
        return Err(unavailable(
            "CLAP Note negotiation has a different pending restart",
        ));
    }
    Ok(())
}

fn admitted_dialect(
    port: NotePortFingerprint,
    index: usize,
    host_dialects: u32,
) -> Result<Option<ClapNoteDialect>, AudioProcessorHostError> {
    let preference = port.preferred;
    if !preference.is_power_of_two()
        || preference & !KNOWN_DIALECTS != 0
        || port.supported & preference == 0
    {
        return Err(unavailable(format!(
            "CLAP native Note preferred dialect unavailable at input index {index}: raw={preference:#x}"
        )));
    }
    // Native Note carries the authored note ID and NOTE_END. Among the raw
    // routes, honor the plugin's declared preference when available.
    let supported = port.supported & host_dialects;
    Ok(if supported & NATIVE_CLAP_DIALECT != 0 {
        Some(ClapNoteDialect::Native)
    } else if supported & MIDI2_DIALECT != 0
        && (preference == MIDI2_DIALECT || supported & MIDI1_DIALECT == 0)
    {
        Some(ClapNoteDialect::Midi2)
    } else if supported & MIDI1_DIALECT != 0 {
        Some(ClapNoteDialect::Midi1)
    } else {
        None
    })
}

fn reserve_clap_note_ports(
    count: usize,
) -> Result<Vec<AudioProcessorNoteInputPort>, AudioProcessorHostError> {
    let mut ports = Vec::new();
    ports
        .try_reserve_exact(count)
        .map_err(|_| invalid("CLAP Note binding storage unavailable"))?;
    if ports.capacity() > count {
        return Err(invalid("CLAP Note binding capacity exceeds reservation"));
    }
    Ok(ports)
}

fn realize_clap_note_input(
    port: super::NativeClapNoteInput,
) -> Result<AudioProcessorNoteInputPort, AudioProcessorHostError> {
    let mut key = String::new();
    key.try_reserve_exact(KEY_CAPACITY)
        .map_err(|_| invalid("CLAP Note stable key storage unavailable"))?;
    if key.capacity() > KEY_CAPACITY {
        return Err(invalid("CLAP Note key capacity exceeds reservation"));
    }
    write!(&mut key, "clap.note-input.{}", port.native_id)
        .map_err(|_| invalid("CLAP Note stable key formatting failed"))?;
    let exact_note = !port.completion.uses_key_address();
    Ok(AudioProcessorNoteInputPort {
        completion: port.completion,
        // Key-addressed pressure is representable on MIDI and UMP ports;
        // the ledger prevents overlapping voices on those same addresses.
        supports_pressure: true,
        supports_choke: exact_note,
        channel_input: port.channel_input,
        tuning_channels: if exact_note { u16::MAX } else { 0 },
        channel_count: 16,
        port_key: key,
        native_id: port.native_id,
        native_index: port.native_index,
    })
}

fn channel_input(supported: u32) -> crate::AudioChannelInput {
    use super::clap_generated_notes::{MIDI1_DIALECT, MIDI2_DIALECT};
    use crate::AudioChannelInput;
    match (
        supported & MIDI1_DIALECT != 0,
        supported & MIDI2_DIALECT != 0,
    ) {
        (true, true) => AudioChannelInput::Midi1And2,
        (true, false) => AudioChannelInput::Midi1,
        (false, true) => AudioChannelInput::Midi2,
        (false, false) => AudioChannelInput::Unsupported,
    }
}

impl super::NativeClapNoteInputProposal {
    pub(crate) fn contract_storage_bound(&self) -> Result<usize, AudioProcessorHostError> {
        RestoredNoteInputs::reservation_bytes(self.ports().len())
    }

    /// Realize the same stable keys as cold preparation. Preserve admitted
    /// input/record capacity and derive native completion capacity from policy.
    pub(crate) fn realize_contract(
        &self,
        mut limits: AudioNoteExecutionLimits,
    ) -> Result<AudioProcessorNoteInputContract, AudioProcessorHostError> {
        if self.ports().len() == 0 {
            return Ok(AudioProcessorNoteInputContract::default());
        }
        let mut ports = reserve_clap_note_ports(self.ports().len())?;
        for &port in self.ports() {
            ports.push(realize_clap_note_input(port)?);
        }
        if limits.output_ends == 0 {
            // The prior roster was key-addressed. If the new roster includes
            // native completion, use the normal finite host End offer.
            limits.output_ends = offered_limits().output_ends;
            limits.live_voices = limits.retained_records;
        }
        let contract =
            AudioProcessorNoteInputContract { limits: limits_for_ports(limits, &ports), ports };
        validate_clap_contract(&contract)?;
        Ok(contract)
    }
}

fn scan(
    instance: &mut PluginInstance<ClapHost>,
    limits: AudioNoteExecutionLimits,
    retire: bool,
    note_only: bool,
) -> Result<RestoredNoteInputs, AudioProcessorHostError> {
    if instance.is_active() {
        return Err(unavailable(
            "CLAP full Note scan requires the actual deactivated SDK instance",
        ));
    }
    instance.access_shared_handler(|shared| check_role(shared, true))?;
    let captured = instance.access_shared_handler(|shared| shared.services.note_ports.snapshot());
    let control = instance.access_shared_handler(|shared| shared.control.clone());
    let restart_is_current = || !control.restart_requested();
    check_restart(restart_is_current())?;
    let mut fingerprints = [NotePortFingerprint::default(); crate::AUDIO_NOTE_INPUT_PORTS];
    let count = visit_ports(
        &instance.plugin_handle(),
        NotePortDirection::Input,
        restart_is_current,
        |index, _, port, _| {
            if let Some(slot) = fingerprints.get_mut(index as usize) {
                *slot = port;
            }
        },
    )?;
    instance.access_shared_handler(|shared| check_role(shared, true))?;
    check_restart(restart_is_current())?;
    let Some(count) = count.filter(|&count| count != 0) else {
        return Err(unavailable("CLAP native Note input ports are absent"));
    };
    if count > crate::AUDIO_NOTE_INPUT_PORTS {
        return Err(invalid("CLAP Note input scan exceeds shared index bound"));
    }
    let host_dialects = control.note_dialects;
    let supported_count = fingerprints[..count]
        .iter()
        .filter(|port| port.supported & host_dialects != 0)
        .count();
    if supported_count == 0 {
        return Err(unavailable(
            "CLAP Note input dialects are unavailable on all inputs",
        ));
    }
    let mut ports = reserve_clap_note_ports(supported_count)?;
    for (index, port) in fingerprints[..count].iter().enumerate() {
        if let Some(completion) = admitted_dialect(*port, index, host_dialects)?
            .map(|dialect| dialect.completion(note_only))
        {
            ports.push(realize_clap_note_input(super::NativeClapNoteInput {
                completion,
                native_id: port.id,
                native_index: index as u16,
                channel_input: channel_input(port.supported & host_dialects),
            })?);
        }
    }
    let mut binding = RestoredNoteInputs {
        contract: AudioProcessorNoteInputContract {
            limits: limits_for_ports(limits, &ports),
            ports,
        },
        fingerprints,
        scanned_count: count,
        host_dialects,
        note_only,
        routes: [ClapNoteRoute::default(); crate::AUDIO_NOTE_INPUT_PORTS],
    };
    binding.contract.validate()?;
    binding.bind_routes();
    if binding.allocated_bytes()? > RestoredNoteInputs::reservation_bytes(supported_count)? {
        return Err(invalid(
            "CLAP actual Note binding storage exceeds its reservation",
        ));
    }
    instance.access_shared_handler(|shared| {
        shared.services.note_ports.check()?;
        if retire {
            shared.services.note_ports.retire_scanned(captured)
        } else if shared.services.note_ports.snapshot() != captured {
            Err(unavailable("CLAP Note ports changed during actual scan"))
        } else {
            Ok(())
        }
    })?;
    Ok(binding)
}

struct NoteInputCensus {
    rows: [NotePortFingerprint; crate::AUDIO_NOTE_INPUT_PORTS],
    count: usize,
    host_dialects: u32,
    note_only: bool,
}

impl NoteInputCensus {
    fn proposal(
        &self,
        cohort: super::NativeRequestCohort,
        token: std::num::NonZeroU64,
    ) -> Result<super::NativeClapNoteInputProposal, AudioProcessorHostError> {
        let mut proposal =
            super::NativeClapNoteInputProposal::new(cohort, token).map_err(invalid)?;
        for (index, &native) in self.rows[..self.count].iter().enumerate() {
            if let Some(completion) = admitted_dialect(native, index, self.host_dialects)?
                .map(|dialect| dialect.completion(self.note_only))
            {
                proposal
                    .push(super::NativeClapNoteInput {
                        native_id: native.id,
                        native_index: index as u16,
                        completion,
                        channel_input: channel_input(native.supported & self.host_dialects),
                    })
                    .map_err(invalid)?;
            }
        }
        Ok(proposal)
    }

    fn preserves_admitted_ports(
        &self,
        prepared: &[AudioProcessorNoteInputPort],
    ) -> Result<bool, AudioProcessorHostError> {
        let mut admitted = 0;
        let mut matches = true;
        for (index, &native) in self.rows[..self.count].iter().enumerate() {
            let Some(completion) = admitted_dialect(native, index, self.host_dialects)?
                .map(|dialect| dialect.completion(self.note_only))
            else {
                continue;
            };
            admitted += 1;
            matches &= prepared.iter().any(|port| {
                port.native_id == native.id
                    && port.completion == completion
                    && port.channel_input == channel_input(native.supported & self.host_dialects)
            });
        }
        // Native input IDs have already been checked for uniqueness.
        Ok(matches && admitted == prepared.len())
    }
}

fn observe_note_inputs(
    instance: &mut PluginInstance<ClapHost>,
    expected: &RestoredNoteInputs,
    names_only: bool,
    admitted_restart: Option<RecordedRequestCohort>,
    retire_matching: bool,
) -> Result<(NoteInputCensus, bool), AudioProcessorHostError> {
    if !names_only && instance.is_active() {
        return Err(unavailable(
            "CLAP full Note scan requires the actual deactivated SDK instance",
        ));
    }
    instance.access_shared_handler(|shared| check_role(shared, !names_only))?;
    let captured = instance.access_shared_handler(|shared| shared.services.note_ports.snapshot());
    if names_only && captured.flags() & !RESCAN_NAMES != 0 {
        return Err(unavailable(
            "CLAP Note names service cannot retire a full-port request",
        ));
    }
    let control = instance.access_shared_handler(|shared| shared.control.clone());
    let restart_is_current = || match admitted_restart {
        Some(expected) => control.restart_cohort() == expected,
        None => !control.restart_requested(),
    };
    check_restart(restart_is_current())?;
    let mut observed = NoteInputCensus {
        rows: [NotePortFingerprint::default(); crate::AUDIO_NOTE_INPUT_PORTS],
        count: 0,
        host_dialects: control.note_dialects,
        note_only: expected.note_only,
    };
    let count = visit_ports(
        &instance.plugin_handle(),
        NotePortDirection::Input,
        restart_is_current,
        |index, _, port, _| {
            observed.rows[index as usize] = port;
        },
    )?;
    observed.count = count.unwrap_or_default();
    instance.access_shared_handler(|shared| check_role(shared, !names_only))?;
    check_restart(restart_is_current())?;
    instance.access_shared_handler(|shared| {
        let requests = &shared.services.note_ports;
        if requests.snapshot() != captured {
            return Err(unavailable("CLAP Note ports changed during actual scan"));
        }
        let same_binding = if admitted_restart.is_some() && !names_only {
            observed.preserves_admitted_ports(&expected.contract.ports)?
        } else {
            observed.rows[..observed.count] == expected.fingerprints[..expected.scanned_count]
        };
        if same_binding && retire_matching {
            requests.retire_scanned(captured)?;
        }
        Ok((observed, same_binding))
    })
}

fn revalidate_note_inputs(
    instance: &mut PluginInstance<ClapHost>,
    expected: &RestoredNoteInputs,
    names_only: bool,
    admitted_restart: Option<RecordedRequestCohort>,
) -> Result<(), AudioProcessorHostError> {
    if observe_note_inputs(instance, expected, names_only, admitted_restart, true)?.1 {
        return Ok(());
    }
    Err(unavailable(
        "CLAP actual Note input IDs/order/dialects changed; new exact contract required",
    ))
}

/// Check the existing binding during the exact stopped restart being serviced.
/// The ABI census can change while the admitted slots stay identical.
/// Changes to the admitted set or delivery policy keep both scans pending.
pub(super) fn revalidate_retained_note_inputs(
    instance: &mut PluginInstance<ClapHost>,
    expected: &mut RestoredNoteInputs,
    restart: RecordedRequestCohort,
    request: &super::NativeConfigurationControlRequest<'_>,
) -> Result<Option<super::NativeClapNoteInputProposal>, AudioProcessorHostError> {
    check_restart(
        restart.pending()
            && !restart.exhausted()
            && restart.serial() == request.expected_cohort.serial,
    )?;
    let (observed, same_binding) =
        observe_note_inputs(instance, expected, false, Some(restart), true)?;
    if !same_binding {
        return observed.proposal(request.expected_cohort, request.control_token).map(Some);
    }
    expected.fingerprints = observed.rows;
    expected.scanned_count = observed.count;
    expected.bind_routes();
    Ok(None)
}

/// Prepare a replacement binding on the original stopped instance. Keep the
/// original binding and its pending callback alive until installation.
pub(super) fn stage_stopped_note_inputs(
    instance: &mut PluginInstance<ClapHost>,
    current: &RestoredNoteInputs,
    restart: RecordedRequestCohort,
    proposal: super::NativeClapNoteInputProposal,
) -> Result<Option<RestoredNoteInputs>, AudioProcessorHostError> {
    check_restart(
        restart.pending()
            && !restart.exhausted()
            && restart.serial() == proposal.observed_cohort.serial,
    )?;
    let (observed, _) = observe_note_inputs(instance, current, false, Some(restart), false)?;
    if observed.proposal(proposal.observed_cohort, proposal.control_token)? != proposal {
        return Ok(None);
    }
    let mut next = RestoredNoteInputs {
        contract: proposal.realize_contract(current.contract.limits)?,
        fingerprints: observed.rows,
        scanned_count: observed.count,
        host_dialects: current.host_dialects,
        note_only: current.note_only,
        routes: [ClapNoteRoute::default(); crate::AUDIO_NOTE_INPUT_PORTS],
    };
    next.bind_routes();
    Ok(Some(next))
}

/// Activation may use the staged translation only after a second exact scan.
pub(super) fn confirm_staged_note_inputs(
    instance: &mut PluginInstance<ClapHost>,
    staged: &RestoredNoteInputs,
    restart: RecordedRequestCohort,
) -> Result<bool, AudioProcessorHostError> {
    let captured = instance.access_shared_handler(|shared| shared.services.note_ports.snapshot());
    let (observed, _) = observe_note_inputs(instance, staged, false, Some(restart), false)?;
    if observed.rows[..observed.count] != staged.fingerprints[..staged.scanned_count] {
        return Ok(false);
    }
    instance.access_shared_handler(|shared| shared.services.note_ports.retire_scanned(captured))?;
    Ok(true)
}

pub(super) fn negotiate_restored(
    instance: &mut PluginInstance<ClapHost>,
    expected: &AudioProcessorNoteInputContract,
    note_only: bool,
) -> Result<RestoredNoteInputs, AudioProcessorHostError> {
    validate_clap_completion(expected, note_only)?;
    let captured = instance.access_shared_handler(|shared| shared.services.note_ports.snapshot());
    // Retire only after the restored ports match the prepared IDs and delivery rules.
    let mut binding = scan(instance, expected.limits, false, note_only)?;
    if !binding.align_to_prepared(expected) {
        return Err(unavailable(
            "CLAP actual restored Note inputs differ from the prepared contract",
        ));
    }
    instance.access_shared_handler(|shared| shared.services.note_ports.retire_scanned(captured))?;
    Ok(binding)
}

pub(super) fn service_names(
    instance: &mut PluginInstance<ClapHost>,
    expected: &RestoredNoteInputs,
    admitted_restart: Option<RecordedRequestCohort>,
) -> Result<(), AudioProcessorHostError> {
    let (cohort, restart_pending) = instance.access_shared_handler(|shared| {
        shared.services.note_ports.check()?;
        Ok::<_, AudioProcessorHostError>((
            shared.services.note_ports.snapshot(),
            shared.control.restart_requested(),
        ))
    })?;
    // A pending restart owns rescan work until its inactive control transaction.
    // Main ticks may still service observations, the GUI and orderly shutdown.
    if admitted_restart.is_none() && restart_pending {
        return Ok(());
    }
    if cohort.pending() {
        revalidate_note_inputs(instance, expected, true, admitted_restart)?;
    }
    Ok(())
}

/// Service the same NotePort request across all directions before retirement.
pub(super) fn service_processing_note_names(
    instance: &mut PluginInstance<ClapHost>,
    inputs: Option<&RestoredNoteInputs>,
    outputs: Option<&super::clap_generated_notes::GeneratedOutputRoster>,
    restart: Option<RecordedRequestCohort>,
) -> Result<(), AudioProcessorHostError> {
    if let Some(outputs) = outputs {
        let captured = instance.access_shared_handler(|host| {
            host.services.note_ports.check()?;
            Ok::<_, AudioProcessorHostError>(host.services.note_ports.snapshot())
        })?;
        let restart_pending =
            instance.access_shared_handler(|host| host.control.restart_requested());
        if restart.is_none() && restart_pending {
            return Ok(());
        }
        if captured.pending() {
            super::clap_generated_notes::revalidate_outputs(instance, outputs, restart, true)?;
            if inputs.is_none() {
                return instance.access_shared_handler(|host| {
                    host.services.note_ports.retire_scanned(captured)
                });
            }
        }
    }
    if let Some(inputs) = inputs {
        service_names(instance, inputs, restart)?;
    }
    Ok(())
}

pub(super) const NOTE_PROBE_VERSION: u32 = 4;
pub(super) const NOTE_OFFER_VERSION: u32 = 9;

/// Render/state-bound offer from the separate actual native ProbeNotes operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// This cannot stand in for concrete-instance revalidation or DSP qualification.
pub struct ClapNoteInputContractProbe {
    /// Response version, explicitly validated by the parent.
    pub schema_version: u32,
    /// Exact selected native definition.
    pub plugin_id: String,
    /// Fingerprint checked before and after the isolated operation.
    pub binary_sha256: [u8; 32],
    /// Supplied opaque state digest; None means no state was supplied.
    pub state_sha256: Option<[u8; 32]>,
    /// Exact selected render sample rate.
    pub sample_rate: u32,
    /// Exact selected render layout.
    pub channel_layout: mondrian_core::AudioChannelLayout,
    /// Exact selected maximum operation extent.
    pub max_block_frames: usize,
    /// Whether the actual inactive render-mode negotiation selected offline.
    pub offline: bool,
    /// Negotiated port/storage offer, not Note DSP/Session qualification.
    pub contract: AudioProcessorNoteInputContract,
}

pub(super) fn probe_loaded(
    entry: &PluginEntry,
    plugin_id: &str,
    binary_sha256: [u8; 32],
    state: Option<&[u8]>,
    render: AudioRenderContract,
) -> Result<ClapNoteInputContractProbe, AudioProcessorHostError> {
    super::clap_note_port_metadata::validate_request(plugin_id, state)?;
    if render.sample_rate == 0
        || u32::try_from(render.max_block_frames).ok().is_none_or(|frames| frames == 0)
    {
        return Err(invalid("CLAP Note contract probe render extent is invalid"));
    }
    let id = std::ffi::CString::new(plugin_id)
        .map_err(|_| invalid("CLAP Note plugin ID contains NUL"))?;
    let factory = entry
        .get_plugin_factory()
        .ok_or_else(|| unavailable("CLAP library has no plugin factory"))?;
    validate_factory_plugin_id(&factory, &id)?;
    let info = HostInfo::new(
        "Mondrian",
        "Mondrian",
        "https://github.com/shaloong/mondrian",
        env!("CARGO_PKG_VERSION"),
    )
    .map_err(|error| invalid(format!("CLAP host identity is invalid: {error}")))?;
    let shared = ClapHostShared::new_with_note_input();
    let native_shared = shared.clone().with_native_logs()?;
    let mut instance = PluginInstance::<ClapHost>::new(
        |_| native_shared,
        |shared| super::clap_main_services::ClapHostMainThread::new(shared),
        entry,
        &id,
        &info,
    )
    .map_err(|error| unavailable(format!("CLAP Note probe instance failed: {error}")))?;
    shared.service_callbacks(&mut instance)?;
    let mut inactive = instance
        .inactive_plugin_handle()
        .ok_or_else(|| invalid("CLAP cold Note probe is active"))?;
    if super::clap_audio_config::negotiate_initial(&mut inactive, render.channel_layout, None)? {
        shared.service_callbacks(&mut instance)?;
    }
    if let Some(state) = state {
        let handle = instance.plugin_handle();
        let extension = ClapProjectState::query(&handle)
            .ok_or_else(|| unavailable("CLAP Note plugin lacks state restoration"))?;
        let mut reader = state;
        extension
            .load(&handle, &mut reader)
            .map_err(|error| unavailable(format!("CLAP Note state restore failed: {error}")))?;
    }
    shared.service_callbacks(&mut instance)?;
    configure_render_mode(&instance.plugin_handle(), render.processing_mode)?;
    shared.service_callbacks(&mut instance)?;
    let audio = super::clap_discovery::inspect_audio_ports(
        &instance.plugin_handle(),
        render.channel_layout,
        false,
    )?;
    let binding = scan(
        &mut instance,
        offered_limits(),
        true,
        audio.main_audio_output_id.is_none(),
    )?;
    let result = ClapNoteInputContractProbe {
        schema_version: NOTE_PROBE_VERSION,
        plugin_id: plugin_id.to_owned(),
        binary_sha256,
        state_sha256: super::clap_note_port_metadata::state_digest(state),
        sample_rate: render.sample_rate,
        channel_layout: render.channel_layout,
        max_block_frames: render.max_block_frames,
        offline: render.processing_mode == crate::AudioProcessingMode::Offline,
        contract: binding.contract,
    };
    drop(instance); // Inactive actual instance is destroyed before publishing.
    Ok(result)
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum NoteProcessingDirections {
    Input,
    Output,
    Both,
}

impl NoteProcessingDirections {
    pub(super) fn input(self) -> bool {
        matches!(self, Self::Input | Self::Both)
    }

    pub(super) fn output(self) -> bool {
        matches!(self, Self::Output | Self::Both)
    }

    pub(super) fn offered_dialects(self) -> u32 {
        if self.output() {
            super::clap_generated_notes::ROUTABLE_DIALECTS
        } else {
            SUPPORTED_DIALECTS
        }
    }
}

/// Full same-instance metadata response; it does not grant Note execution.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClapNoteProcessingOfferV9 {
    /// Exact full-processing response version.
    pub schema_version: u32,
    /// Same-instance identity/render/Note facts, with no execution authority.
    pub notes: ClapNoteInputContractProbe,
    pub(super) generated_outputs: Vec<super::clap_generated_notes::ClapGeneratedOutputPort>,
    pub(super) processing: super::clap_discovery::ProbeResult,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub(super) main_input_name: Option<String>,
    /// Native auxiliary names from this same restored/configured inactive scan.
    pub(super) input_names: Vec<crate::AudioProcessorPortName>,
}

impl ClapNoteProcessingOfferV9 {
    /// Native main-input shape from the same Notes-enabled instance.
    pub fn main_audio_input(&self) -> super::ClapMainAudioInput {
        self.processing.main_audio_input
    }

    /// Main native output ID from this restored instance, absent for a Note-only processor.
    pub fn main_audio_output_id(&self) -> Option<u32> {
        self.processing.main_audio_output_id
    }
    /// Clone the same-instance ordered auxiliary output contract for native preparation.
    pub fn auxiliary_outputs(&self) -> crate::AudioProcessorAuxiliaryOutputContract {
        super::protocol::outputs_from_wire(self.processing.auxiliary_outputs.clone())
    }

    /// Borrow same-instance parameter facts; no copying or execution authority.
    pub fn parameters(&self) -> &[super::ClapParameterDescriptor] {
        super::clap_discovery::note_processing_parameters(&self.processing)
    }
    /// Borrow ordered auxiliary keys/layouts without exposing the private wire DTO.
    pub fn auxiliary_inputs(
        &self,
    ) -> impl ExactSizeIterator<Item = (&str, mondrian_core::AudioChannelLayout)> + '_ {
        super::clap_discovery::note_processing_auxiliary_inputs(&self.processing)
    }
    /// Actual activated instance's captured native latency, in sample frames.
    pub fn latency_frames(&self) -> u32 {
        self.processing.latency_frames
    }
    /// Actual activated instance's tail, expressed in the existing audio domain.
    pub fn tail(&self) -> crate::AudioProcessorTail {
        super::clap_discovery::note_processing_tail(&self.processing)
    }
    /// Exact requested mode, validated against the same-instance processing facts.
    pub fn processing_mode(&self) -> crate::AudioProcessingMode {
        super::clap_discovery::note_processing_mode(&self.processing)
    }
}

fn check_processing_control(shared: &ClapHostShared) -> Result<(), AudioProcessorHostError> {
    let source = shared.parameter_source.snapshot();
    if shared.restart_requested() || shared.has_unserviced_callbacks() {
        return Err(unavailable(
            "CLAP Note processing offer has unresolved restart/main callback",
        ));
    }
    if source.incomplete != 0
        || source.publishing_output
        || source.pending_output != 0
        || source.pending_author_output != 0
        || source.pending_controls != 0
        || source.open_parameter_gestures != 0
    {
        return Err(unavailable(format!(
            "CLAP Note processing offer has unresolved parameter source: {source:?}"
        )));
    }
    Ok(())
}

fn check_processing_role(
    shared: &ClapNativeHostShared,
    inactive: bool,
) -> Result<(), AudioProcessorHostError> {
    check_role(shared, inactive)?;
    check_restart(!shared.control.restart_requested())?;
    if shared.services.wrong_thread.load(Ordering::Acquire) {
        return Err(unavailable(
            "CLAP Note processing offer has unresolved native role violations",
        ));
    }
    if shared.control.has_unserviced_callbacks() {
        return Err(unavailable(
            "CLAP Note processing offer has unresolved main callback",
        ));
    }
    Ok(())
}

fn check_processing_sources(
    shared: &ClapNativeHostShared,
    inactive: bool,
) -> Result<(), AudioProcessorHostError> {
    check_processing_role(shared, inactive)?;
    if shared.services.flush_requested.load(Ordering::Acquire) {
        return Err(unavailable(
            "CLAP Note processing offer has an unserved parameter flush",
        ));
    }
    check_processing_control(&shared.control)
}

fn check_destroyed_processing_services(
    services: &super::clap_main_services::ClapNativeServicesShared,
) -> Result<(), AudioProcessorHostError> {
    services.note_ports.check()?;
    if services.note_ports.snapshot().pending() {
        return Err(unavailable(
            "CLAP Note processing destroy left an unscanned raw Note request",
        ));
    }
    if services.active.load(Ordering::Acquire)
        || services.wrong_thread.load(Ordering::Acquire)
        || services.flush_requested.load(Ordering::Acquire)
    {
        return Err(unavailable(
            "CLAP Note processing destroy left active/role/flush observations",
        ));
    }
    Ok(())
}

pub(super) fn probe_loaded_processing(
    entry: &PluginEntry,
    plugin_id: &str,
    binary_sha256: [u8; 32],
    state: Option<&[u8]>,
    render: AudioRenderContract,
    directions: NoteProcessingDirections,
    audio_port_config: Option<clack_host::prelude::ClapId>,
) -> Result<ClapNoteProcessingOfferV9, AudioProcessorHostError> {
    super::clap_note_port_metadata::validate_request(plugin_id, state)?;
    let max_frames = u32::try_from(render.max_block_frames)
        .ok()
        .filter(|frames| *frames > 0)
        .ok_or_else(|| invalid("CLAP Note processing probe block extent is invalid"))?;
    if render.sample_rate == 0 {
        return Err(invalid("CLAP Note processing probe rate is invalid"));
    }
    let id = std::ffi::CString::new(plugin_id)
        .map_err(|_| invalid("CLAP Note plugin ID contains NUL"))?;
    let factory = entry
        .get_plugin_factory()
        .ok_or_else(|| unavailable("CLAP library has no plugin factory"))?;
    validate_factory_plugin_id(&factory, &id)?;
    let info = HostInfo::new(
        "Mondrian",
        "Mondrian",
        "https://github.com/shaloong/mondrian",
        env!("CARGO_PKG_VERSION"),
    )
    .map_err(|error| invalid(format!("CLAP host identity is invalid: {error}")))?;
    let shared = ClapHostShared::new_with_note_dialects(directions.offered_dialects());
    let services = std::sync::Arc::new(super::clap_main_services::ClapNativeServicesShared::new());
    let native_shared = shared.clone().with_retained_native_services(services.clone())?;
    let mut instance = PluginInstance::<ClapHost>::new(
        |_| native_shared,
        |shared| super::clap_main_services::ClapHostMainThread::new(shared),
        entry,
        &id,
        &info,
    )
    .map_err(|error| {
        unavailable(format!(
            "CLAP Note processing probe instance failed: {error}"
        ))
    })?;
    shared.service_callbacks(&mut instance)?;
    instance.access_shared_handler(|host| check_processing_role(host, true))?;
    let mut inactive = instance
        .inactive_plugin_handle()
        .ok_or_else(|| invalid("CLAP cold Note processing probe is active"))?;
    let configuration_changed = super::clap_audio_config::negotiate_initial(
        &mut inactive,
        render.channel_layout,
        audio_port_config,
    )?;
    let selected_configuration = super::clap_audio_config::SelectedConfiguration::capture(
        &inactive,
        render.channel_layout,
        audio_port_config,
    )?;
    if configuration_changed {
        shared.service_callbacks(&mut instance)?;
        instance.access_shared_handler(|host| check_processing_role(host, true))?;
    }
    if let Some(state) = state {
        let handle = instance.plugin_handle();
        let extension = ClapProjectState::query(&handle)
            .ok_or_else(|| unavailable("CLAP Note plugin lacks state restoration"))?;
        let mut reader = state;
        extension
            .load(&handle, &mut reader)
            .map_err(|error| unavailable(format!("CLAP Note state restore failed: {error}")))?;
    }
    shared.service_callbacks(&mut instance)?;
    instance.access_shared_handler(|host| check_processing_role(host, true))?;
    configure_render_mode(&instance.plugin_handle(), render.processing_mode)?;
    shared.service_callbacks(&mut instance)?;
    instance.access_shared_handler(|host| check_processing_role(host, true))?;
    let flushed_through = if services.flush_requested.load(Ordering::Acquire) {
        let parameters =
            super::clap_discovery::list_parameters_observed(&instance.plugin_handle(), None)?;
        let mut output = super::clap_output_events::ClapOutputEvents::new(
            &parameters,
            std::sync::Arc::clone(&shared.parameter_source),
        )?;
        let through = super::clap_main_services::flush_cold_parameter_notifications(
            &mut instance,
            &mut output,
        )?;
        shared.service_callbacks(&mut instance)?;
        through
    } else {
        None
    };
    let initial_parameter_source = shared.parameter_source.snapshot();
    if let Some(configuration) = &selected_configuration {
        let inactive = instance
            .inactive_plugin_handle()
            .ok_or_else(|| invalid("CLAP cold Note processing probe is active"))?;
        configuration.verify(&inactive, render.channel_layout)?;
    }
    let (parameters, port_revision, audio) = {
        let handle = instance.plugin_handle();
        let mut capture = super::clap_discovery::ParameterQueryCapture::from_environment();
        let parameters =
            super::clap_discovery::list_parameters_observed(&handle, capture.as_mut())?;
        let (port_revision, audio) =
            super::clap_main_services::scan_audio_port_revision(&mut instance, |handle| {
                super::clap_discovery::inspect_audio_ports(
                    handle,
                    render.channel_layout,
                    audio_port_config.is_some(),
                )
            })?;
        (parameters, port_revision, audio)
    };
    // A rescan requested during cold load is satisfied by the above complete
    // census. Other controls and callbacks remain subject to the strict gate.
    instance.access_handler(|main| {
        main.acknowledge_initial_parameter_rescans(initial_parameter_source, flushed_through)
    });
    instance.access_shared_handler(|host| check_processing_sources(host, true))?;
    let captured_notes = instance.access_shared_handler(|host| host.services.note_ports.snapshot());
    let binding = directions
        .input()
        .then(|| {
            scan(
                &mut instance,
                offered_limits(),
                false,
                audio.main_audio_output_id.is_none(),
            )
        })
        .transpose()?;
    let generated_outputs = if directions.output() {
        Some(super::clap_generated_notes::scan_outputs(&mut instance)?)
    } else {
        None
    };
    instance
        .access_shared_handler(|host| host.services.note_ports.retire_scanned(captured_notes))?;
    instance.access_shared_handler(|host| check_processing_sources(host, true))?;
    let configuration = clack_host::prelude::PluginAudioConfiguration {
        sample_rate: f64::from(render.sample_rate),
        min_frames_count: 1,
        max_frames_count: max_frames,
    };
    // Failed activate leaves an inactive instance and never enters cleanup.
    let (mut processor, latency) = super::clap_worker::activate_clap(
        &mut instance,
        configuration,
        port_revision,
        "CLAP Note processing probe activation",
    )?;
    let captured = (|| -> Result<_, AudioProcessorHostError> {
        shared.service_callbacks(&mut instance)?;
        service_processing_note_names(
            &mut instance,
            binding.as_ref(),
            generated_outputs.as_ref(),
            None,
        )?;
        instance.access_shared_handler(|host| check_processing_sources(host, false))?;
        let tail = {
            let _audio_role = shared.enter_audio_thread();
            let handle = processor.plugin_handle();
            handle
                .get_extension::<clack_extensions::tail::PluginTail>()
                .map(|extension| extension.get(&handle))
                .unwrap_or(clack_extensions::tail::TailLength::Finite(0))
        };
        shared.service_callbacks(&mut instance)?;
        service_processing_note_names(
            &mut instance,
            binding.as_ref(),
            generated_outputs.as_ref(),
            None,
        )?;
        instance.access_shared_handler(|host| check_processing_sources(host, false))?;
        super::clap_discovery::processing_result_for_notes(
            plugin_id, render, parameters, &audio, latency, tail,
        )
    })();
    // Cleanup executes for every post-activation success or failure. No start
    // or process is needed for a metadata offer; Tail uses the real audio role.
    {
        let _audio_role = shared.enter_audio_thread();
        processor.ensure_processing_stopped();
    }
    drop(processor);
    let cleanup = super::clap_worker::deactivate_clap(&mut instance)
        .map_err(|error| {
            unavailable(format!(
                "CLAP Note processing probe deactivate failed: {error}"
            ))
        })
        .and_then(|()| shared.service_callbacks(&mut instance))
        .and_then(|()| instance.access_shared_handler(|host| check_processing_sources(host, true)))
        .and_then(|()| {
            if let Ok(processing) = &captured {
                let handle = instance.plugin_handle();
                let mut capture = super::clap_discovery::ParameterQueryCapture::from_environment();
                let parameters =
                    super::clap_discovery::list_parameters_observed(&handle, capture.as_mut())?;
                let (_, audio) =
                    super::clap_main_services::scan_audio_port_revision(&mut instance, |handle| {
                        super::clap_discovery::inspect_audio_ports(
                            handle,
                            render.channel_layout,
                            audio_port_config.is_some(),
                        )
                    })?;
                super::clap_discovery::revalidate_processing_metadata_for_notes(
                    processing,
                    &parameters,
                    &audio,
                )?;
            }
            instance.access_shared_handler(|host| check_processing_sources(host, true))
        })
        .and_then(|()| {
            let captured =
                instance.access_shared_handler(|host| host.services.note_ports.snapshot());
            if let Some(outputs) = &generated_outputs {
                super::clap_generated_notes::revalidate_outputs(
                    &mut instance,
                    outputs,
                    None,
                    false,
                )?;
            }
            if let Some(inputs) = &binding {
                revalidate_note_inputs(&mut instance, inputs, false, None)?;
            } else {
                instance.access_shared_handler(|host| {
                    host.services.note_ports.retire_scanned(captured)
                })?;
            }
            Ok(())
        })
        .and_then(|()| instance.access_shared_handler(|host| check_processing_sources(host, true)));
    let processing = match (captured, cleanup) {
        (Ok(processing), Ok(())) => processing,
        (Err(error), Ok(())) => return Err(error),
        (Ok(_), Err(cleanup)) => return Err(cleanup),
        (Err(error), Err(cleanup)) => {
            return Err(unavailable(format!(
                "CLAP Note processing probe failed: {error}; cleanup failed: {cleanup}",
            )))
        }
    };
    let notes = ClapNoteInputContractProbe {
        schema_version: NOTE_PROBE_VERSION,
        plugin_id: plugin_id.to_owned(),
        binary_sha256,
        state_sha256: super::clap_note_port_metadata::state_digest(state),
        sample_rate: render.sample_rate,
        channel_layout: render.channel_layout,
        max_block_frames: render.max_block_frames,
        offline: render.processing_mode == crate::AudioProcessingMode::Offline,
        contract: binding.map_or_else(Default::default, |inputs| inputs.contract),
    };
    // The retained Arc is the SDK callback owner's same services payload, not
    // copied observations or a reference into the destroyed HostWrapper.
    drop(instance);
    check_destroyed_processing_services(&services)?;
    check_processing_control(&shared)?;
    Ok(ClapNoteProcessingOfferV9 {
        schema_version: NOTE_OFFER_VERSION,
        notes,
        generated_outputs: generated_outputs.into_iter().flatten().flatten().collect(),
        processing,
        // Preserve the initial inactive snapshot, like the ordinary probe. Names may
        // legally change across activation; do not substitute the later scan.
        main_input_name: audio.main_input_name,
        input_names: audio.names,
    })
}

#[cfg(test)]
#[path = "clap_note_input_contract_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "clap_note_processing_offer_tests.rs"]
mod processing_offer_tests;
