//! Inactive CLAP Note port facts. These observations grant no event execution.

use super::clap_discovery::{invalid, unavailable};
use super::clap_project_state::ClapProjectState;
use super::clap_worker::{ClapHost, ClapHostShared};
use crate::AudioProcessorHostError;
use clack_extensions::note_ports::PluginNotePorts;
use clack_extensions::thread_check::HostThreadCheckImpl;
use clack_host::prelude::{HostInfo, PluginEntry, PluginInstance, PluginMainThreadHandle};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::ffi::CString;

pub(super) const SCHEMA_VERSION: u32 = 1;
const MAX_INPUTS: usize = crate::AUDIO_NOTE_INPUT_PORTS;
const MAX_OUTPUTS: usize = crate::AUDIO_GENERATED_NOTE_OUTPUT_PORTS;

#[derive(Clone, Copy)]
pub(super) enum NotePortDirection {
    Input,
    Output,
}

impl NotePortDirection {
    fn limit(self) -> usize {
        match self {
            Self::Input => MAX_INPUTS,
            Self::Output => MAX_OUTPUTS,
        }
    }
}
pub(super) const MAX_STATE_BYTES: usize = crate::NATIVE_AUDIO_AUTHOR_CONFIGURATION_BYTES;
const MAX_NAME_BYTES: usize = 255;
const KNOWN_DIALECTS: u32 = 1 | 2 | 4 | 8;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NotePortMetadataRequest {
    pub(super) schema_version: u32,
    pub(super) plugin_id: String,
    #[serde(default, with = "super::native_state_json")]
    pub(super) state: Option<Vec<u8>>,
}

/// Event processing remains unavailable even when a plugin declares ports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClapNoteExecution {
    /// No input delivery or output consumer is implemented by this query.
    Unsupported,
}

/// Interpretation of a native preference, independent of host execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClapNotePreferredDialectStatus {
    /// Native preferred value is zero.
    Unspecified,
    /// A single known dialect is included in the native supported mask.
    KnownSupported,
    /// A single known dialect is missing from the native supported mask.
    KnownUnsupported,
    /// Multiple known dialect bits were supplied where one is required.
    InvalidKnownCombination,
    /// The original numeric preference contains an unknown bit.
    Unknown,
}

/// One native port descriptor. Its stable ID is scoped to its direction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClapNotePortDescriptor {
    /// Current native ABI order, starting at zero.
    pub port_index: u32,
    /// Definition-local unsigned ID, including zero and high unsigned values.
    pub id: u32,
    /// Bytes before the first NUL in the fixed native name buffer.
    pub name_bytes: Vec<u8>,
    /// Unmodified native supported mask, including unknown future bits.
    pub supported_dialects: u32,
    /// Unmodified native preference, including invalid or future values.
    pub preferred_dialect: u32,
}

impl ClapNotePortDescriptor {
    /// Classify the preference without discarding the original native values.
    pub fn preferred_dialect_status(&self) -> ClapNotePreferredDialectStatus {
        let value = self.preferred_dialect;
        if value == 0 {
            ClapNotePreferredDialectStatus::Unspecified
        } else if value & !KNOWN_DIALECTS != 0 {
            ClapNotePreferredDialectStatus::Unknown
        } else if !value.is_power_of_two() {
            ClapNotePreferredDialectStatus::InvalidKnownCombination
        } else if self.supported_dialects & value == value {
            ClapNotePreferredDialectStatus::KnownSupported
        } else {
            ClapNotePreferredDialectStatus::KnownUnsupported
        }
    }
}

/// Versioned facts from one inactive native instance, never author/DSP state.
///
/// Absence of this response is uninspected. `extension_present=false` is a
/// successful actual query; an empty census can also have the extension present.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClapNotePortMetadata {
    /// This additive operation uses version 1; no absent-version default exists.
    pub schema_version: u32,
    /// Exact selected native definition ID.
    pub plugin_id: String,
    /// Binary fingerprint checked before and after isolated inspection.
    pub binary_sha256: [u8; 32],
    /// Digest of supplied opaque bytes; None means no state was supplied.
    pub state_sha256: Option<[u8; 32]>,
    /// Actual presence of PluginNotePorts.
    pub extension_present: bool,
    /// Bounded descriptors in native ABI order, with stable unsigned IDs.
    pub inputs: Vec<ClapNotePortDescriptor>,
    /// Bounded output descriptors in native ABI order.
    pub outputs: Vec<ClapNotePortDescriptor>,
    /// The host does not advertise or implement note input dialects.
    pub host_supported_dialects: u32,
    /// Metadata does not admit input event delivery.
    pub input_execution: ClapNoteExecution,
    /// Metadata does not admit output event consumption.
    pub output_execution: ClapNoteExecution,
}

pub(super) fn state_digest(state: Option<&[u8]>) -> Option<[u8; 32]> {
    state.map(|bytes| Sha256::digest(bytes).into())
}

pub(super) fn validate_request(
    plugin_id: &str,
    state: Option<&[u8]>,
) -> Result<(), AudioProcessorHostError> {
    if plugin_id.is_empty() || plugin_id.len() > 256 || plugin_id.contains('\0') {
        return Err(invalid("CLAP note metadata plugin ID is invalid"));
    }
    if state.is_some_and(|bytes| bytes.len() > MAX_STATE_BYTES) {
        return Err(invalid("CLAP note metadata state exceeds the limit"));
    }
    Ok(())
}

pub(super) fn validate_response(
    metadata: &ClapNotePortMetadata,
    plugin_id: &str,
    binary_sha256: [u8; 32],
    state_sha256: Option<[u8; 32]>,
) -> Result<(), AudioProcessorHostError> {
    if metadata.schema_version != SCHEMA_VERSION
        || metadata.plugin_id != plugin_id
        || metadata.binary_sha256 != binary_sha256
        || metadata.state_sha256 != state_sha256
    {
        return Err(invalid(
            "CLAP note metadata response changed version or identity",
        ));
    }
    if metadata.host_supported_dialects != 0
        || metadata.input_execution != ClapNoteExecution::Unsupported
        || metadata.output_execution != ClapNoteExecution::Unsupported
        || (!metadata.extension_present
            && !(metadata.inputs.is_empty() && metadata.outputs.is_empty()))
    {
        return Err(invalid(
            "CLAP note metadata response has unsupported capabilities",
        ));
    }
    validate_ports(&metadata.inputs, NotePortDirection::Input)?;
    validate_ports(&metadata.outputs, NotePortDirection::Output)
}

fn validate_ports(
    ports: &[ClapNotePortDescriptor],
    direction: NotePortDirection,
) -> Result<(), AudioProcessorHostError> {
    if ports.len() > direction.limit() {
        return Err(invalid("CLAP note metadata count exceeds the limit"));
    }
    let mut ids = BTreeSet::new();
    for (index, port) in ports.iter().enumerate() {
        if port.port_index != index as u32
            || port.id == u32::MAX
            || !ids.insert(port.id)
            || port.name_bytes.len() > MAX_NAME_BYTES
            || port.name_bytes.contains(&0)
        {
            return Err(invalid("CLAP note metadata port descriptor is invalid"));
        }
    }
    Ok(())
}

fn inspect_ports(
    handle: &PluginMainThreadHandle<'_>,
    shared: &ClapHostShared,
    direction: NotePortDirection,
) -> Result<(bool, Vec<ClapNotePortDescriptor>), AudioProcessorHostError> {
    let mut ports = Vec::new();
    let count = visit_ports(
        handle,
        direction,
        || !shared.restart_requested(),
        |index, count, port, name| {
            if index == 0 {
                ports.reserve_exact(count as usize);
            }
            ports.push(ClapNotePortDescriptor {
                port_index: index,
                id: port.id,
                name_bytes: name.iter().map(|byte| *byte as u8).collect(),
                supported_dialects: port.supported,
                preferred_dialect: port.preferred,
            });
        },
    )?;
    Ok((count.is_some(), ports))
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct NotePortFingerprint {
    pub(super) id: u32,
    pub(super) supported: u32,
    pub(super) preferred: u32,
}

/// Walk a bounded native census. A consumer must treat its partial results
/// as local scratch until the complete scan succeeds.
pub(super) fn visit_ports(
    handle: &PluginMainThreadHandle<'_>,
    direction: NotePortDirection,
    restart_is_current: impl Fn() -> bool,
    mut visit: impl FnMut(u32, u32, NotePortFingerprint, &[std::ffi::c_char]),
) -> Result<Option<usize>, AudioProcessorHostError> {
    let Some(extension) = handle.get_extension::<PluginNotePorts>() else {
        return Ok(None);
    };
    let input = matches!(direction, NotePortDirection::Input);
    let count = extension
        .count_raw(handle, input)
        .ok_or_else(|| invalid("CLAP note metadata count function is missing"))?;
    if !restart_is_current() {
        return Err(unavailable("CLAP note metadata changed during count query"));
    }
    if count as usize > direction.limit() {
        return Err(invalid("CLAP note metadata count exceeds the limit"));
    }
    if !extension.has_get(handle) {
        return Err(invalid("CLAP note metadata get function is missing"));
    }
    let mut ids = [0; if MAX_INPUTS > MAX_OUTPUTS {
        MAX_INPUTS
    } else {
        MAX_OUTPUTS
    }];
    for index in 0..count {
        let raw = extension
            .get_raw(handle, index, input)
            .ok_or_else(|| invalid("CLAP note metadata get function is missing or failed"))?;
        if !restart_is_current() {
            return Err(unavailable("CLAP note metadata changed during port query"));
        }
        let slot = index as usize;
        if raw.id == u32::MAX || ids[..slot].contains(&raw.id) {
            return Err(invalid(
                "CLAP note metadata port IDs are invalid or duplicated",
            ));
        }
        let end = raw
            .name
            .iter()
            .position(|byte| *byte == 0)
            .ok_or_else(|| invalid("CLAP note metadata name is not terminated"))?;
        ids[slot] = raw.id;
        visit(
            index,
            count,
            NotePortFingerprint {
                id: raw.id,
                supported: raw.supported_dialects,
                preferred: raw.preferred_dialect,
            },
            &raw.name[..end],
        );
    }
    Ok(Some(count as usize))
}

pub(super) fn validate_factory_plugin_id(
    factory: &clack_host::factory::plugin::PluginFactory<'_>,
    plugin_id: &std::ffi::CStr,
) -> Result<(), AudioProcessorHostError> {
    // Clack caches the factory's single count callback in this iterator.
    // len() reads that original slot extent without another native call; it
    // must be checked before next(), which can skip many null descriptors.
    let descriptors = factory.plugin_descriptors();
    if descriptors.len() > super::clap_discovery::MAX_DESCRIPTORS {
        return Err(invalid("CLAP library exceeds descriptor capacity"));
    }
    if descriptors
        .filter(|descriptor| descriptor.id() == Some(plugin_id))
        .take(2)
        .count()
        != 1
    {
        return Err(unavailable(
            "CLAP note metadata plugin ID is missing or duplicated",
        ));
    }
    Ok(())
}

pub(super) fn inspect_loaded(
    entry: &PluginEntry,
    plugin_id: &str,
    binary_sha256: [u8; 32],
    state: Option<&[u8]>,
) -> Result<ClapNotePortMetadata, AudioProcessorHostError> {
    validate_request(plugin_id, state)?;
    let plugin_c_id = CString::new(plugin_id)
        .map_err(|_| invalid("CLAP note metadata plugin ID contains NUL"))?;
    let factory = entry
        .get_plugin_factory()
        .ok_or_else(|| unavailable("CLAP library has no plugin factory"))?;
    validate_factory_plugin_id(&factory, plugin_c_id.as_c_str())?;
    let info = HostInfo::new(
        "Mondrian",
        "Mondrian",
        "https://github.com/shaloong/mondrian",
        env!("CARGO_PKG_VERSION"),
    )
    .map_err(|error| invalid(format!("invalid CLAP host identity: {error}")))?;
    let shared = ClapHostShared::new();
    let native_shared = shared.clone().with_native_logs()?;
    let mut instance = PluginInstance::<ClapHost>::new(
        |_| native_shared,
        |shared| super::clap_main_services::ClapHostMainThread::new(shared),
        entry,
        plugin_c_id.as_c_str(),
        &info,
    )
    .map_err(|error| unavailable(format!("CLAP note metadata instance failed: {error}")))?;
    shared.service_callbacks(&mut instance)?;
    if shared.restart_requested() {
        return Err(unavailable(
            "CLAP note metadata requires reprepare after restart",
        ));
    }
    if let Some(bytes) = state {
        let handle = instance.plugin_handle();
        let extension = ClapProjectState::query(&handle)
            .ok_or_else(|| unavailable("CLAP plugin does not support state restoration"))?;
        let mut reader = bytes;
        extension.load(&handle, &mut reader).map_err(|error| {
            unavailable(format!("CLAP note metadata state restore failed: {error}"))
        })?;
        shared.service_callbacks(&mut instance)?;
    }
    if shared.restart_requested() {
        return Err(unavailable(
            "CLAP note metadata requires reprepare after state load",
        ));
    }
    if !shared.is_main_thread() || shared.is_audio_thread() {
        return Err(invalid(
            "CLAP note metadata requires the inactive main role",
        ));
    }
    // This instance has never been activated. Its main handle and host identity
    // stay on this worker's single main thread; no symbolic audio role is entered.
    let handle = instance.plugin_handle();
    let (extension_present, inputs) = inspect_ports(&handle, &shared, NotePortDirection::Input)?;
    let (output_extension_present, outputs) =
        inspect_ports(&handle, &shared, NotePortDirection::Output)?;
    if extension_present != output_extension_present {
        return Err(invalid(
            "CLAP Note port extension changed during inspection",
        ));
    }
    shared.service_callbacks(&mut instance)?;
    if shared.restart_requested() {
        return Err(unavailable("CLAP note metadata changed during inspection"));
    }
    let metadata = ClapNotePortMetadata {
        schema_version: SCHEMA_VERSION,
        plugin_id: plugin_id.to_owned(),
        binary_sha256,
        state_sha256: state_digest(state),
        extension_present,
        inputs,
        outputs,
        host_supported_dialects: 0,
        input_execution: ClapNoteExecution::Unsupported,
        output_execution: ClapNoteExecution::Unsupported,
    };
    validate_response(&metadata, plugin_id, binary_sha256, state_digest(state))?;
    // Drop destroys this inactive native instance before the worker publishes.
    drop(instance);
    Ok(metadata)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Original in-process ABI fixture; no dynamic library or plugin instance.
    // Only count/get are consumed. Owned descriptors and factory outlive every
    // borrowed handle; immutable descriptors and atomic counters stay valid.
    #[repr(C)]
    struct FactoryFixture {
        raw: clap_sys::factory::plugin_factory::clap_plugin_factory,
        advertised: u32,
        count_calls: std::sync::atomic::AtomicUsize,
        get_calls: std::sync::atomic::AtomicUsize,
        matching_indices: Option<(u32, u32)>,
        descriptor: clack_host::plugin::PluginDescriptor,
    }

    impl FactoryFixture {
        fn new(advertised: u32, matching_indices: Option<(u32, u32)>) -> Self {
            Self {
                raw: clap_sys::factory::plugin_factory::clap_plugin_factory {
                    get_plugin_count: Some(Self::count),
                    get_plugin_descriptor: Some(Self::get),
                    create_plugin: None,
                },
                advertised,
                count_calls: std::sync::atomic::AtomicUsize::new(0),
                get_calls: std::sync::atomic::AtomicUsize::new(0),
                matching_indices,
                descriptor: clack_host::plugin::PluginDescriptor::new("fixture", "Fixture"),
            }
        }

        unsafe extern "C" fn count(
            raw: *const clap_sys::factory::plugin_factory::clap_plugin_factory,
        ) -> u32 {
            // SAFETY: repr(C)'s first field is raw; from_raw below borrows self
            // for the handle's full lifetime. No callback mutates the raw ABI.
            let fixture = unsafe { &*raw.cast::<Self>() };
            fixture.count_calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            fixture.advertised
        }

        unsafe extern "C" fn get(
            raw: *const clap_sys::factory::plugin_factory::clap_plugin_factory,
            index: u32,
        ) -> *const clap_sys::plugin::clap_plugin_descriptor {
            // SAFETY: same owned, single-threaded lifetime as count().
            let fixture = unsafe { &*raw.cast::<Self>() };
            fixture.get_calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if fixture
                .matching_indices
                .is_none_or(|(first, second)| index == first || index == second)
            {
                fixture.descriptor.as_raw()
            } else {
                std::ptr::null()
            }
        }

        fn check(&self, id: &std::ffi::CStr) -> Result<(), AudioProcessorHostError> {
            use clack_host::factory::{plugin::PluginFactory, Factory, RawFactoryPointer};
            // SAFETY: immutable owned ABI callbacks/descriptor stay valid for
            // this borrowed factory. We never call its absent create_plugin.
            let factory = unsafe { PluginFactory::from_raw(RawFactoryPointer::new(&self.raw)) };
            validate_factory_plugin_id(&factory, id)
        }
    }

    #[test]
    fn note_metadata_factory_oversize_count_is_rejected_before_any_descriptor_get() {
        assert_eq!(super::super::clap_discovery::MAX_DESCRIPTORS, 4096);
        for advertised in [4097, u32::MAX] {
            // Returning matches at every index makes the historical uncapped
            // code fail quickly, rather than hang this regression for 2^32 slots.
            let fixture = FactoryFixture::new(advertised, None);
            assert!(matches!(
                fixture.check(c"fixture"),
                Err(AudioProcessorHostError::InvalidContract(_))
            ));
            assert_eq!(
                fixture.count_calls.load(std::sync::atomic::Ordering::Relaxed),
                1
            );
            assert_eq!(
                fixture.get_calls.load(std::sync::atomic::Ordering::Relaxed),
                0
            );
        }
    }

    #[test]
    fn note_metadata_factory_exact_capacity_scans_cached_count_and_null_slots() {
        let fixture = FactoryFixture::new(4096, Some((4095, u32::MAX)));
        assert!(fixture.check(c"fixture").is_ok());
        assert_eq!(
            fixture.count_calls.load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert_eq!(
            fixture.get_calls.load(std::sync::atomic::Ordering::Relaxed),
            4096
        );
    }

    #[test]
    fn note_metadata_factory_empty_missing_and_duplicate_id_remain_refused() {
        for (advertised, matches, id, expected_gets) in [
            (0, None, c"fixture", 0),
            (16, Some((u32::MAX, u32::MAX)), c"fixture", 16),
            (16, Some((15, u32::MAX)), c"other", 16),
            (4096, Some((0, 1)), c"fixture", 2),
        ] {
            let fixture = FactoryFixture::new(advertised, matches);
            assert!(matches!(
                fixture.check(id),
                Err(AudioProcessorHostError::Unavailable(_))
            ));
            assert_eq!(
                fixture.count_calls.load(std::sync::atomic::Ordering::Relaxed),
                1
            );
            assert_eq!(
                fixture.get_calls.load(std::sync::atomic::Ordering::Relaxed),
                expected_gets
            );
        }
    }

    fn result(present: bool, ids: &[u32]) -> ClapNotePortMetadata {
        ClapNotePortMetadata {
            schema_version: 1,
            plugin_id: "fixture".to_owned(),
            binary_sha256: [7; 32],
            state_sha256: None,
            extension_present: present,
            inputs: ids
                .iter()
                .enumerate()
                .map(|(index, id)| ClapNotePortDescriptor {
                    port_index: index as u32,
                    id: *id,
                    name_bytes: Vec::new(),
                    supported_dialects: 0x8000_0003,
                    preferred_dialect: 0x8000_0000,
                })
                .collect(),
            outputs: Vec::new(),
            host_supported_dialects: 0,
            input_execution: ClapNoteExecution::Unsupported,
            output_execution: ClapNoteExecution::Unsupported,
        }
    }

    fn validate(value: &ClapNotePortMetadata) -> Result<(), AudioProcessorHostError> {
        validate_response(value, "fixture", [7; 32], None)
    }

    #[test]
    fn note_metadata_absent_present_zero_and_unsigned_raw_facts_are_distinct() {
        let absent = result(false, &[]);
        let zero = result(true, &[]);
        assert_ne!(absent, zero);
        assert!(validate(&absent).is_ok());
        assert!(validate(&zero).is_ok());
        let value = result(true, &[u32::MAX - 1, 0]);
        assert!(validate(&value).is_ok());
        let bytes = serde_json::to_vec(&value).unwrap();
        assert_eq!(
            serde_json::from_slice::<ClapNotePortMetadata>(&bytes).unwrap(),
            value
        );
        assert_eq!(value.inputs[0].supported_dialects, 0x8000_0003);
        assert_eq!(
            value.inputs[0].preferred_dialect_status(),
            ClapNotePreferredDialectStatus::Unknown
        );
    }

    #[test]
    fn note_metadata_rejects_reserved_duplicate_index_and_absent_with_ports() {
        for value in [
            result(true, &[u32::MAX]),
            result(true, &[7, 7]),
            result(false, &[0]),
        ] {
            assert!(matches!(
                validate(&value),
                Err(AudioProcessorHostError::InvalidContract(_))
            ));
        }
        let mut reordered = result(true, &[9, 3]);
        reordered.inputs.swap(0, 1);
        assert!(validate(&reordered).is_err());
    }

    #[test]
    fn output_ids_are_validated_in_their_own_direction() {
        let mut value = result(true, &[12, 5]);
        value.outputs = value.inputs.clone();
        assert!(
            validate(&value).is_ok(),
            "an ID can occur in both directions"
        );
        value.outputs[1].id = value.outputs[0].id;
        assert!(
            validate(&value).is_err(),
            "duplicate output IDs are refused"
        );
        let mut absent = result(false, &[]);
        absent.outputs.push(value.outputs[0].clone());
        assert!(validate(&absent).is_err(), "outputs require the extension");
    }

    #[test]
    fn note_metadata_port_and_name_bounds_are_exact() {
        assert!(validate(&result(true, &(0..32).collect::<Vec<_>>())).is_ok());
        assert!(validate(&result(true, &(0..33).collect::<Vec<_>>())).is_err());
        let mut value = result(true, &[0]);
        value.inputs[0].name_bytes = vec![255; 255];
        assert!(validate(&value).is_ok());
        value.inputs[0].name_bytes.push(1);
        assert!(validate(&value).is_err());
        value.inputs[0].name_bytes = vec![b'a', 0, b'b'];
        assert!(validate(&value).is_err());
    }

    #[test]
    fn note_metadata_checks_all_identity_fields_and_never_advertises_input_support() {
        let value = result(true, &[0]);
        for mutate in 0..5 {
            let mut changed = value.clone();
            match mutate {
                0 => changed.schema_version = 2,
                1 => changed.plugin_id.push('x'),
                2 => changed.binary_sha256[0] ^= 1,
                3 => changed.state_sha256 = state_digest(Some(&[])),
                _ => changed.host_supported_dialects = 1,
            }
            assert!(validate(&changed).is_err());
        }
    }

    #[test]
    fn note_metadata_strict_versioned_decoder_refuses_legacy_missing_and_unknown_fields() {
        let value = result(true, &[]);
        let mut json = serde_json::to_value(value).unwrap();
        json.as_object_mut().unwrap().remove("schema_version");
        assert!(serde_json::from_value::<ClapNotePortMetadata>(json).is_err());
        let mut json = serde_json::to_value(result(true, &[])).unwrap();
        json["extra"] = serde_json::json!(true);
        assert!(serde_json::from_value::<ClapNotePortMetadata>(json).is_err());
        let mut json = serde_json::to_value(result(true, &[])).unwrap();
        json["input_execution"] = serde_json::json!("supported");
        assert!(serde_json::from_value::<ClapNotePortMetadata>(json).is_err());
        assert!(
            serde_json::from_str::<ClapNotePortMetadata>(r#"{"descriptors":[],"probe":null}"#)
                .is_err()
        );
    }

    #[test]
    fn note_metadata_preferred_policy_preserves_each_original_numeric_value() {
        let mut input = result(true, &[0]).inputs.remove(0);
        input.supported_dialects = 1;
        for (raw, expected) in [
            (0, ClapNotePreferredDialectStatus::Unspecified),
            (1, ClapNotePreferredDialectStatus::KnownSupported),
            (2, ClapNotePreferredDialectStatus::KnownUnsupported),
            (3, ClapNotePreferredDialectStatus::InvalidKnownCombination),
            (0x8000_0000, ClapNotePreferredDialectStatus::Unknown),
        ] {
            input.preferred_dialect = raw;
            assert_eq!(input.preferred_dialect_status(), expected);
            assert_eq!(input.preferred_dialect, raw);
        }
    }

    #[test]
    fn note_metadata_state_none_empty_and_capacity_are_not_normalized() {
        assert_ne!(state_digest(None), state_digest(Some(&[])));
        assert_ne!(state_digest(Some(&[])), state_digest(Some(&[0])));
        assert!(validate_request("fixture", Some(&vec![0; MAX_STATE_BYTES])).is_ok());
        assert!(validate_request("fixture", Some(&vec![0; MAX_STATE_BYTES + 1])).is_err());
        for id in ["", "a\0b"] {
            assert!(validate_request(id, None).is_err());
        }
        assert!(validate_request(&"a".repeat(257), None).is_err());
    }
}
