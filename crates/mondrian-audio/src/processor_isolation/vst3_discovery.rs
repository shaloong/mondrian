//! Deadline-bound inspection of a user-selected VST3 binary.

use super::protocol::{
    auxiliary_from_wire, auxiliary_to_wire, outputs_from_wire, outputs_to_wire, AuxiliaryBusWire,
};
use super::vst3_worker::{
    fingerprint, parameter_descriptors, prepare_audio_buses, validate_audio_output_contract,
    visit_parameter_inventory, vst3_processing_buffer_bounds, PreparedAudioBuses, MAX_STATE_BYTES,
};
use super::{
    Vst3EventBusContractV1, Vst3MainAudioInput, Vst3ParameterDescriptor, Vst3PluginRegistration,
};
use crate::{
    AudioProcessingMode, AudioProcessorAuxiliaryInputContract, AudioProcessorExecutionContract,
    AudioProcessorHostError, AudioProcessorPortName, AudioProcessorTail, AudioRenderContract,
};
use mondrian_core::AudioChannelLayout;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use vst3_host::discovery::get_detailed_plugin_info;
use vst3_host::plugin::{Plugin, ProcessMode, RestartFlags};
use vst3_host::Vst3Host;

/// Hidden mode for VST3 class listing and render-contract probing.
pub const VST3_DISCOVERY_WORKER_ARGUMENT: &str = "--internal-vst3-discovery-v1";
const REQUEST_ENV: &str = "MONDRIAN_INTERNAL_VST3_DISCOVERY_REQUEST";
const RESPONSE_ENV: &str = "MONDRIAN_INTERNAL_VST3_DISCOVERY_RESPONSE";
const DEADLINE: Duration = Duration::from_secs(10);
const MAX_REQUEST_BYTES: u64 = 512 * 1024;
const MAX_RESPONSE_BYTES: u64 = 512 * 1024;
const MAX_DESCRIPTORS: usize = 4096;
// v10 carries canonical author scalars. Only the loaded controller knows
// the step counts needed to produce normalized native coordinates.
const DISCOVERY_VERSION: u32 = 10;

/// One audio-effect class exported by an installed VST3 library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vst3PluginDescriptor {
    /// Canonical VST3 class identity.
    pub class_id: String,
    /// Plugin display name.
    pub name: String,
    /// Factory vendor.
    pub vendor: Option<String>,
    /// Plugin version string.
    pub version: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscoveryRequest {
    schema_version: u32,
    binary_path: PathBuf,
    operation: DiscoveryOperation,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum DiscoveryOperation {
    List {},
    Probe {
        class_id: String,
        sample_rate: u32,
        channel_layout: AudioChannelLayout,
        max_block_frames: usize,
        offline: bool,
        #[serde(default, with = "super::native_state_json")]
        state: Option<Vec<u8>>,
        capture_default_state: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        static_author_values: Vec<(u32, f64)>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[expect(
    clippy::large_enum_variant,
    reason = "cold-path bounded metadata stays inline below 1 KiB to avoid another heap owner; this enum never enters DSP"
)]
pub(super) enum DiscoveryResponse {
    #[serde(rename = "list_v10")]
    List {
        schema_version: u32,
        descriptors: Vec<Vst3PluginDescriptor>,
    },
    #[serde(rename = "probe_v10")]
    Probe {
        schema_version: u32,
        main_audio_input: Vst3MainAudioInput,
        auxiliary_outputs: Vec<AuxiliaryBusWire>,
        main_audio_output_count: u8,
        event_bus_contract: Vst3EventBusContractV1,
        tuning_channels: super::vst3_tuning::TuningChannels,
        class_id: String,
        vendor: Option<String>,
        latency_frames: u32,
        tail_frames: u32,
        parameters: Vec<Vst3ParameterDescriptor>,
        current_values: Vec<(u32, f64)>,
        #[serde(default, with = "super::native_state_json")]
        captured_state: Option<Vec<u8>>,
        auxiliary_buses: Vec<AuxiliaryBusWire>,
        input_names: Vec<AudioProcessorPortName>,
    },
}

/// List only audio-effect classes from a selected binary in a deadline-bound child.
pub fn scan_vst3_binary_descriptors(
    helper_executable: &Path,
    binary_path: &Path,
) -> Result<Vec<Vst3PluginDescriptor>, AudioProcessorHostError> {
    scan_vst3_binary_descriptors_cancellable(helper_executable, binary_path, None)
}

pub(super) fn scan_vst3_binary_descriptors_cancellable(
    helper_executable: &Path,
    binary_path: &Path,
    cancellation: Option<&mondrian_core::ExecutionCancellationToken>,
) -> Result<Vec<Vst3PluginDescriptor>, AudioProcessorHostError> {
    let (path, before) = canonical_binary(binary_path)?;
    let response = request(
        helper_executable,
        &path,
        DiscoveryOperation::List {},
        None,
        cancellation,
    )?;
    if fingerprint(&path)? != before {
        return Err(unavailable(
            "VST3 binary changed during descriptor discovery",
        ));
    }
    let DiscoveryResponse::List { descriptors, .. } = response else {
        return Err(invalid("VST3 discovery returned the wrong response type"));
    };
    if descriptors.len() > MAX_DESCRIPTORS {
        return Err(invalid("VST3 library exceeds descriptor capacity"));
    }
    let mut ids = std::collections::BTreeSet::new();
    for descriptor in &descriptors {
        if descriptor.class_id.len() != 32
            || !descriptor.class_id.bytes().all(|byte| byte.is_ascii_hexdigit())
            || descriptor.name.is_empty()
            || descriptor.name.len() > 256
            || !ids.insert(&descriptor.class_id)
        {
            return Err(invalid("VST3 class descriptor is invalid or duplicated"));
        }
    }
    Ok(descriptors)
}

/// Probe one exact class, render mode, and optional state in an isolated child.
pub fn probe_vst3_plugin_registration(
    helper_executable: &Path,
    binary_path: &Path,
    class_id: &str,
    render: AudioRenderContract,
    state: Option<&[u8]>,
) -> Result<Vst3PluginRegistration, AudioProcessorHostError> {
    probe_vst3_plugin_registration_with_state(
        helper_executable,
        binary_path,
        class_id,
        render,
        state,
        false,
    )
    .map(|probe| probe.registration)
}

pub(super) struct Vst3Probe {
    pub(super) registration: Vst3PluginRegistration,
    pub(super) input_names: Vec<AudioProcessorPortName>,
    pub(super) current_values: Vec<(u32, f64)>,
    pub(super) captured_state: Option<Vec<u8>>,
}

pub(super) fn probe_vst3_plugin_registration_with_state(
    helper_executable: &Path,
    binary_path: &Path,
    class_id: &str,
    render: AudioRenderContract,
    state: Option<&[u8]>,
    capture_default_state: bool,
) -> Result<Vst3Probe, AudioProcessorHostError> {
    probe_vst3_plugin_registration_with_state_and_settlement(
        helper_executable,
        binary_path,
        class_id,
        render,
        state,
        capture_default_state,
        Vec::new(),
        None,
    )
}

pub(super) fn probe_vst3_plugin_registration_with_state_and_settlement(
    helper_executable: &Path,
    binary_path: &Path,
    class_id: &str,
    render: AudioRenderContract,
    state: Option<&[u8]>,
    capture_default_state: bool,
    static_author_values: Vec<(u32, f64)>,
    native_child_settlement: Option<&mondrian_core::NativeChildSettlementRegistrar>,
) -> Result<Vst3Probe, AudioProcessorHostError> {
    if class_id.len() != 32 || !class_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(invalid("VST3 class ID must be 32 hexadecimal characters"));
    }
    if state.is_some_and(|state| state.len() > MAX_STATE_BYTES) {
        return Err(invalid("VST3 state exceeds the admitted limit"));
    }
    let permit_capture = capture_default_state || !static_author_values.is_empty();
    let (path, before) = canonical_binary(binary_path)?;
    let response = request(
        helper_executable,
        &path,
        DiscoveryOperation::Probe {
            class_id: class_id.to_owned(),
            sample_rate: render.sample_rate,
            channel_layout: render.channel_layout,
            max_block_frames: render.max_block_frames,
            offline: render.processing_mode == AudioProcessingMode::Offline,
            state: state.map(ToOwned::to_owned),
            capture_default_state,
            static_author_values,
        },
        native_child_settlement,
        None,
    )?;
    if fingerprint(&path)? != before {
        return Err(unavailable("VST3 binary changed during contract probing"));
    }
    let DiscoveryResponse::Probe {
        class_id: actual_id,
        vendor,
        latency_frames,
        tail_frames,
        parameters,
        current_values,
        captured_state,
        auxiliary_buses,
        input_names,
        event_bus_contract,
        tuning_channels,
        main_audio_input,
        auxiliary_outputs,
        main_audio_output_count,
        ..
    } = response
    else {
        return Err(invalid("VST3 probe returned the wrong response type"));
    };
    if actual_id != class_id
        || captured_state
            .as_ref()
            .is_some_and(|state| state.len() > MAX_STATE_BYTES || !permit_capture)
        || current_values.len() != parameters.len()
        || current_values.iter().zip(&parameters).any(|((id, value), parameter)| {
            *id != parameter.id || !value.is_finite() || !(0.0..=1.0).contains(value)
        })
    {
        return Err(invalid(
            "VST3 probe identity, state, or parameter values are invalid",
        ));
    }
    let tail = match tail_frames {
        0 => AudioProcessorTail::None,
        u32::MAX => AudioProcessorTail::Infinite,
        frames => AudioProcessorTail::Finite(frames as usize),
    };
    let contract = AudioProcessorExecutionContract::new(
        latency_frames as usize,
        tail,
        true,
        render.processing_mode == AudioProcessingMode::Realtime,
        render.processing_mode == AudioProcessingMode::Offline,
        0,
    )?;
    let auxiliary_inputs = decode_probe_inputs(auxiliary_buses, &input_names)?;
    main_audio_input.validate_auxiliary(&auxiliary_inputs)?;
    let registration = Vst3PluginRegistration {
        class_id: actual_id,
        vendor,
        binary_path: path,
        binary_sha256: before,
        execution_contract: contract,
        main_audio_input,
        auxiliary_outputs: outputs_from_wire(auxiliary_outputs),
        main_audio_output_count,
        auxiliary_inputs,
        parameters,
        event_bus_contract,
        tuning_channels,
    };
    Ok(Vst3Probe {
        registration,
        input_names,
        current_values,
        captured_state,
    })
}

// Names are an optional presentation snapshot keyed by the admitted buses. Their
// transport order is not a second routing identity; preserve the actual snapshot.
fn decode_probe_inputs(
    auxiliary_buses: Vec<AuxiliaryBusWire>,
    input_names: &[AudioProcessorPortName],
) -> Result<AudioProcessorAuxiliaryInputContract, AudioProcessorHostError> {
    if auxiliary_buses.len() > 31 {
        return Err(invalid("VST3 probe returned excessive auxiliary ports"));
    }
    let auxiliary_inputs = auxiliary_from_wire(auxiliary_buses);
    auxiliary_inputs.validate_keys()?;
    crate::validate_auxiliary_input_names(input_names, &auxiliary_inputs)?;
    Ok(auxiliary_inputs)
}

/// Execute VST3 discovery before application or device initialization.
pub fn run_vst3_discovery_worker() -> Result<(), AudioProcessorHostError> {
    let mut args = std::env::args_os();
    let _executable = args.next();
    if args.next().as_deref() != Some(OsStr::new(VST3_DISCOVERY_WORKER_ARGUMENT))
        || args.next().is_some()
    {
        return Err(invalid("invalid VST3 discovery worker arguments"));
    }
    let request_path = std::env::var_os(REQUEST_ENV)
        .map(PathBuf::from)
        .ok_or_else(|| invalid("VST3 discovery request path is missing"))?;
    let response_path = std::env::var_os(RESPONSE_ENV)
        .map(PathBuf::from)
        .ok_or_else(|| invalid("VST3 discovery response path is missing"))?;
    let bytes = read_bounded(&request_path, MAX_REQUEST_BYTES)?;
    let request = decode_request(&bytes)?;
    let path = fs::canonicalize(&request.binary_path)
        .map_err(|error| unavailable(format!("VST3 binary is unavailable: {error}")))?;
    if !path.is_file() || path != request.binary_path {
        return Err(invalid(
            "VST3 discovery requires an exact canonical binary path",
        ));
    }
    let response = match request.operation {
        DiscoveryOperation::List {} => list_loaded(&path)?,
        DiscoveryOperation::Probe {
            class_id,
            sample_rate,
            channel_layout,
            max_block_frames,
            offline,
            state,
            capture_default_state,
            static_author_values,
        } => probe_loaded(
            &path,
            &class_id,
            sample_rate,
            channel_layout,
            max_block_frames,
            offline,
            state.as_deref(),
            capture_default_state,
            static_author_values,
        )?,
    };
    let bytes = super::encode_native_configuration_payload(&response)
        .map_err(|error| invalid(format!("VST3 discovery response encoding failed: {error}")))?;
    if bytes.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(invalid(
            "VST3 discovery response exceeds the metadata limit",
        ));
    }
    fs::write(response_path, bytes)
        .map_err(|error| unavailable(format!("VST3 discovery response write failed: {error}")))
}

fn list_loaded(path: &Path) -> Result<DiscoveryResponse, AudioProcessorHostError> {
    let detailed = get_detailed_plugin_info(path)
        .map_err(|error| unavailable(format!("VST3 class inspection failed: {error}")))?;
    let vendor = (!detailed.factory.vendor.is_empty()).then_some(detailed.factory.vendor);
    let descriptors = detailed
        .classes
        .into_iter()
        .filter(|class| class.category.contains("Audio Module Class"))
        .map(|class| Vst3PluginDescriptor {
            class_id: class.class_id,
            name: class.name,
            vendor: vendor.clone(),
            version: (!class.version.is_empty()).then_some(class.version),
        })
        .collect();
    Ok(DiscoveryResponse::List { schema_version: DISCOVERY_VERSION, descriptors })
}

#[allow(clippy::too_many_arguments)]
fn probe_loaded(
    path: &Path,
    class_id: &str,
    sample_rate: u32,
    layout: AudioChannelLayout,
    max_block_frames: usize,
    offline: bool,
    state: Option<&[u8]>,
    capture_default_state: bool,
    static_author_values: Vec<(u32, f64)>,
) -> Result<DiscoveryResponse, AudioProcessorHostError> {
    let channels = super::vst3_speaker_layout::arrangement(layout)
        .ok_or_else(|| invalid("VST3 probe channel layout is unsupported"))?
        .channel_count();
    if sample_rate == 0 || max_block_frames == 0 || max_block_frames > i32::MAX as usize {
        return Err(invalid("VST3 probe render extent is invalid"));
    }
    if state.is_some_and(|state| state.len() > MAX_STATE_BYTES) {
        return Err(invalid("VST3 probe state exceeds the limit"));
    }
    let mode = if offline {
        ProcessMode::Offline
    } else {
        ProcessMode::Realtime
    };
    let mut host = Vst3Host::builder()
        .plugin_interfaces(super::vst3_worker::product_plugin_interfaces())
        .load_preparation(vst3_host::host::PluginLoadPreparation::Deferred)
        // Auxiliary arrangements are unknown until the native census.
        .processing_resource_bounds(vst3_processing_buffer_bounds(
            max_block_frames,
            super::vst3_speaker_layout::MAX_CHANNELS,
        )?)
        .initial_process_mode(mode)
        .sample_rate(f64::from(sample_rate))
        .block_size(max_block_frames)
        .input_channels(channels)
        .output_channels(channels)
        .build()
        .map_err(|error| unavailable(format!("VST3 probe host creation failed: {error}")))?;
    let mut load = |state: Option<&[u8]>| {
        let mut plugin = host
            .load_plugin_class(path, class_id)
            .map_err(|error| unavailable(format!("VST3 probe class load failed: {error}")))?;
        if plugin.info().uid != class_id {
            return Err(invalid("VST3 probe loaded a different class"));
        }
        if let Some(state) = state {
            plugin.load_state(state).map_err(|error| {
                unavailable(format!("VST3 probe state restore failed: {error}"))
            })?;
        }
        let buses = prepare_audio_buses(&mut plugin, layout)?;
        plugin
            .reactivate_configuration_stopped()
            .map_err(|error| unavailable(format!("VST3 probe activation failed: {error}")))?;
        Ok((plugin, buses))
    };
    let (mut plugin, buses) = load(state)?;
    let event_bus_contract = Vst3EventBusContractV1::observe(&plugin)?;
    let mut tuning_channels =
        super::vst3_tuning::PreparedTuning::observe(&plugin, &event_bus_contract)?.channels();
    let parameters = parameter_descriptors(&plugin)?;
    let static_parameters = normalize_static_parameters(&parameters, static_author_values)?;
    let current_values = probe_parameter_values(&plugin)?;
    let (latency_frames, tail_frames) = (plugin.latency_samples(), plugin.tail_samples());
    let mut execution = (latency_frames, tail_frames);
    let vendor = (!plugin.info().vendor.is_empty()).then(|| plugin.info().vendor.clone());
    let captured_state = if capture_default_state {
        if !static_parameters.is_empty() {
            return Err(invalid(
                "VST3 probe cannot capture both default and prepared state",
            ));
        }
        let state = plugin
            .save_state()
            .map_err(|error| unavailable(format!("VST3 default state capture failed: {error}")))?;
        if state.len() > MAX_STATE_BYTES {
            return Err(invalid("VST3 captured state exceeds the limit"));
        }
        Some(state)
    } else if let Some((seed, measured)) =
        prepare_static_configuration(&mut plugin, &static_parameters, execution, max_block_frames)?
    {
        drop(plugin);
        let (mut restored, restored_buses) = load(Some(&seed))?;
        let restored_values = probe_parameter_values(&restored)?;
        if !same_probe_buses(&buses, &restored_buses)
            || Vst3EventBusContractV1::observe(&restored)? != event_bus_contract
            || parameter_descriptors(&restored)? != parameters
            || restored_values.len() != current_values.len()
            || restored_values
                .iter()
                .zip(&current_values)
                .any(|(&(id, value), &(old_id, old))| {
                    id != old_id
                        || static_parameters
                            .binary_search_by_key(&id, |&(id, _)| id)
                            .map_or(value != old, |index| value != static_parameters[index].1)
                })
            || (restored.latency_samples(), restored.tail_samples()) != measured
        {
            return Err(invalid(
                "VST3 prepared static configuration did not restore exactly",
            ));
        }
        tuning_channels =
            super::vst3_tuning::PreparedTuning::observe(&restored, &event_bus_contract)?.channels();
        restored.start_processing().map_err(static_probe_error)?;
        let started = (restored.latency_samples(), restored.tail_samples());
        restored.stop_processing().map_err(static_probe_error)?;
        if started != measured {
            return Err(invalid(
                "VST3 prepared static execution changed at native start",
            ));
        }
        execution = measured;
        Some(seed)
    } else {
        None
    };
    let PreparedAudioBuses {
        main_input: main_audio_input,
        auxiliary_inputs: audio_inputs,
        auxiliary_outputs,
        main_output_count: main_audio_output_count,
        ..
    } = buses;
    Ok(DiscoveryResponse::Probe {
        schema_version: DISCOVERY_VERSION,
        main_audio_input,
        auxiliary_outputs: outputs_to_wire(&auxiliary_outputs),
        main_audio_output_count,
        event_bus_contract,
        tuning_channels,
        class_id: class_id.to_owned(),
        vendor,
        latency_frames: execution.0,
        tail_frames: execution.1,
        parameters,
        current_values,
        captured_state,
        auxiliary_buses: auxiliary_to_wire(&audio_inputs.contract),
        input_names: audio_inputs.names,
    })
}

fn probe_parameter_values(plugin: &Plugin) -> Result<Vec<(u32, f64)>, AudioProcessorHostError> {
    let mut values = Vec::new();
    visit_parameter_inventory(plugin, &mut |_, parameter| {
        values.push((parameter.id(), parameter.normalized()));
    })
    .map_err(|error| invalid(format!("VST3 probe parameter query failed: {error}")))?;
    Ok(values)
}

fn same_probe_buses(a: &PreparedAudioBuses, b: &PreparedAudioBuses) -> bool {
    a.main_input == b.main_input
        && a.main_output_count == b.main_output_count
        && a.auxiliary_inputs.contract == b.auxiliary_inputs.contract
        && a.auxiliary_inputs.names == b.auxiliary_inputs.names
        && a.auxiliary_outputs == b.auxiliary_outputs
}

type StaticConfiguration = (Vec<u8>, (u32, u32));

fn normalize_static_parameters(
    parameters: &[Vst3ParameterDescriptor],
    mut values: Vec<(u32, f64)>,
) -> Result<Vec<(u32, f64)>, AudioProcessorHostError> {
    if values.is_empty() {
        return Ok(values);
    }
    if values.len() > vst3_host::initial_parameter_input::MAX_INITIAL_PARAMETERS
        || values.windows(2).any(|pair| pair[0].0 >= pair[1].0)
    {
        return Err(invalid("VST3 static preparation parameters are invalid"));
    }
    // Controller enumeration order is unrelated to ParamID. Search the sorted
    // overrides instead of rescanning the full inventory for every override.
    let mut seen = vec![false; values.len()];
    for parameter in parameters {
        if let Ok(index) = values.binary_search_by_key(&parameter.id, |&(id, _)| id) {
            if parameter.read_only || seen[index] {
                return Err(invalid("VST3 static parameter is read-only or ambiguous"));
            }
            values[index].1 = parameter.normalized_from_author_scalar(values[index].1)?;
            seen[index] = true;
        }
    }
    if seen.contains(&false) {
        return Err(invalid(
            "VST3 static parameter is absent from the controller",
        ));
    }
    Ok(values)
}

fn prepare_static_configuration(
    plugin: &mut Plugin,
    values: &[(u32, f64)],
    baseline: (u32, u32),
    max_block_frames: usize,
) -> Result<Option<StaticConfiguration>, AudioProcessorHostError> {
    if values.is_empty() {
        return Ok(None);
    }
    // Restoring the original state can already request a parameter refresh.
    // The cold comparison verifies those values. All new callbacks and other
    // outstanding requests belong to the existing runtime restart path.
    let original_cohort = plugin.pending_restart_cohort();
    if original_cohort.is_some_and(|cohort| {
        cohort.pending()
            && (cohort.exhausted() || cohort.flags().bits() != RestartFlags::PARAM_VALUES_CHANGED)
    }) {
        return Ok(None);
    }
    // A disposable instance owns the probe. No PCM or DSP history crosses
    // from this scope into the execution graph.
    plugin.start_processing().map_err(static_probe_error)?;
    let probe = (|| {
        for &(id, value) in values {
            plugin.set_parameter_at(id, value, 0).map_err(static_probe_error)?;
        }
        let mut buffers = plugin
            .create_bus_audio_buffers(max_block_frames.min(128))
            .map_err(static_probe_error)?;
        let mut split = plugin.split_editor_processing().map_err(static_probe_error)?;
        std::thread::scope(|scope| {
            scope.spawn(move || split.processor.process_bus_audio(&mut buffers)).join()
        })
        .map_err(|_| AudioProcessorHostError::AdapterPanicked("VST3 static probe DSP"))?
        .map_err(static_probe_error)
    })();
    let measured = (plugin.latency_samples(), plugin.tail_samples());
    let stopped = plugin.stop_processing().map_err(static_probe_error);
    probe?;
    stopped?;
    // A standard callback remains owned by the existing runtime restart path.
    if measured == baseline || plugin.pending_restart_cohort() != original_cohort {
        return Ok(None);
    }
    let seed = plugin
        .save_state_bounded(MAX_STATE_BYTES, 3 * MAX_STATE_BYTES)
        .map_err(static_probe_error)?
        .into_bytes();
    if plugin.pending_restart_cohort() != original_cohort {
        return Ok(None);
    }
    Ok(Some((seed, measured)))
}

fn static_probe_error(error: impl std::fmt::Display) -> AudioProcessorHostError {
    unavailable(format!("VST3 static execution probe failed: {error}"))
}

pub(super) fn canonical_binary(
    path: &Path,
) -> Result<(PathBuf, [u8; 32]), AudioProcessorHostError> {
    if !path.is_absolute() {
        return Err(invalid("VST3 selection path must be absolute"));
    }
    #[cfg(target_os = "macos")]
    let path = vst3_host::discovery::get_vst3_binary_path(path).map_err(|error| match error {
        vst3_host::Error::IoError(_) => {
            unavailable(format!("VST3 selection is unavailable: {error}"))
        }
        _ => invalid(error.to_string()),
    })?;
    #[cfg(not(target_os = "macos"))]
    let path = canonical_native_binary(path)?;
    let hash = fingerprint(&path)?;
    Ok((path, hash))
}

#[cfg(not(target_os = "macos"))]
fn canonical_native_binary(path: &Path) -> Result<PathBuf, AudioProcessorHostError> {
    let path = fs::canonicalize(path)
        .map_err(|error| unavailable(format!("VST3 selection is unavailable: {error}")))?;
    if path.is_dir() {
        if !path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|extension| extension.eq_ignore_ascii_case("vst3"))
        {
            return Err(invalid("VST3 bundle directory must have a .vst3 extension"));
        }
        let binary = fs::canonicalize(selected_bundle_binary(&path)?)
            .map_err(|error| unavailable(format!("VST3 bundle binary is unavailable: {error}")))?;
        if !binary.starts_with(&path) {
            return Err(invalid("VST3 bundle binary escapes the selected bundle"));
        }
        return Ok(binary);
    }
    if !path.is_file() {
        return Err(invalid("VST3 binary path must name a regular file"));
    }
    Ok(path)
}

#[cfg(not(target_os = "macos"))]
fn selected_bundle_binary(path: &Path) -> Result<PathBuf, AudioProcessorHostError> {
    let (folder, extension) = bundle_native_layout()?;
    let mut binary = None;
    let entries = fs::read_dir(path.join(folder))
        .map_err(|error| unavailable(format!("VST3 bundle has no native binary: {error}")))?;
    for entry in entries {
        let entry = entry
            .map_err(|error| unavailable(format!("VST3 bundle entry is unreadable: {error}")))?;
        let file_type = entry.file_type().map_err(|error| {
            unavailable(format!("VST3 bundle entry type is unavailable: {error}"))
        })?;
        if !file_type.is_file() {
            continue;
        }
        let entry_path = entry.path();
        if !entry_path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|actual| actual.eq_ignore_ascii_case(extension))
        {
            continue;
        }
        if binary.replace(entry_path).is_some() {
            return Err(invalid("VST3 bundle has multiple native binaries"));
        }
    }
    binary.ok_or_else(|| invalid("VST3 bundle has no native binary for this architecture"))
}

#[cfg(not(target_os = "macos"))]
fn bundle_native_layout() -> Result<(&'static str, &'static str), AudioProcessorHostError> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok(("Contents/x86_64-win", "vst3")),
        ("windows", "aarch64") => Ok(("Contents/arm64-win", "vst3")),
        ("windows", "x86") => Ok(("Contents/x86-win", "vst3")),
        ("linux", "x86_64") => Ok(("Contents/x86_64-linux", "so")),
        ("linux", "aarch64") => Ok(("Contents/aarch64-linux", "so")),
        ("linux", "x86") => Ok(("Contents/i386-linux", "so")),
        _ => Err(invalid("VST3 bundle layout is unsupported on this target")),
    }
}

fn request(
    helper_executable: &Path,
    binary_path: &Path,
    operation: DiscoveryOperation,
    native_child_settlement: Option<&mondrian_core::NativeChildSettlementRegistrar>,
    cancellation: Option<&mondrian_core::ExecutionCancellationToken>,
) -> Result<DiscoveryResponse, AudioProcessorHostError> {
    if cancellation.is_some_and(|token| token.is_canceled()) {
        return Err(unavailable("VST3 discovery canceled"));
    }
    if !helper_executable.is_absolute() {
        return Err(invalid("VST3 discovery helper path must be absolute"));
    }
    let temp = tempfile::tempdir()
        .map_err(|error| unavailable(format!("VST3 discovery staging failed: {error}")))?;
    let request_path = temp.path().join("request.json");
    let response_path = temp.path().join("response.json");
    let bytes = super::encode_native_configuration_payload(&DiscoveryRequest {
        schema_version: DISCOVERY_VERSION,
        binary_path: binary_path.to_path_buf(),
        operation,
    })
    .map_err(|error| invalid(format!("VST3 discovery request encoding failed: {error}")))?;
    if bytes.len() as u64 > MAX_REQUEST_BYTES {
        return Err(invalid("VST3 discovery request exceeds the metadata limit"));
    }
    fs::write(&request_path, bytes)
        .map_err(|error| unavailable(format!("VST3 discovery request write failed: {error}")))?;
    let mut process = {
        let mut command = Command::new(helper_executable);
        command
            .arg(VST3_DISCOVERY_WORKER_ARGUMENT)
            .env(REQUEST_ENV, &request_path)
            .env(RESPONSE_ENV, &response_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        super::supervisor::configure_background_worker_start(&mut command);
        // Own Child and its staging immediately. No fallible post-spawn step may
        // release a bare child or delete files while termination is unconfirmed.
        super::supervisor::ProcessOwner::with_staging(
            mondrian_core::native_child_launch::ordinary(|| command.spawn()).map_err(|error| {
                unavailable(format!("VST3 discovery worker failed to start: {error}"))
            })?,
            temp,
        )
    };
    if let Some(registrar) = native_child_settlement {
        // Observation failure is sticky in this domain, never a new discovery
        // refusal. The same original owner retains Child and staging throughout.
        let _ = process.bind_native_child_settlement(registrar);
    }
    finish_discovery_request(process, &response_path, cancellation)
}

// One real production consumer and the owned-child controls share this exact
// wait/read/decode scope. The owner retains staging until complete response use.
pub(super) fn finish_discovery_request(
    mut process: super::supervisor::ProcessOwner,
    response_path: &Path,
    cancellation: Option<&mondrian_core::ExecutionCancellationToken>,
) -> Result<DiscoveryResponse, AudioProcessorHostError> {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if cancellation.is_some_and(|token| token.is_canceled()) {
            return Err(retire_discovery_failure(
                &mut process,
                unavailable("VST3 discovery canceled"),
            ));
        }
        match process.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(status)) => {
                return Err(unavailable(format!(
                    "VST3 discovery worker failed: {status}"
                )))
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                return Err(retire_discovery_failure(
                    &mut process,
                    AudioProcessorHostError::WorkerDeadlineExceeded { operation: "VST3 discovery" },
                ));
            }
            Err(error) => {
                return Err(retire_discovery_failure(
                    &mut process,
                    unavailable(format!("VST3 discovery worker wait failed: {error}")),
                ));
            }
        }
    }
    let bytes = read_bounded(response_path, MAX_RESPONSE_BYTES)?;
    decode_response(&bytes)
}

fn decode_request(bytes: &[u8]) -> Result<DiscoveryRequest, AudioProcessorHostError> {
    if bytes.len() as u64 > MAX_REQUEST_BYTES {
        return Err(invalid("VST3 discovery request exceeds the metadata limit"));
    }
    let request: DiscoveryRequest = serde_json::from_slice(bytes)
        .map_err(|error| invalid(format!("VST3 discovery request is invalid: {error}")))?;
    if request.schema_version != DISCOVERY_VERSION {
        return Err(invalid("unsupported VST3 discovery request version"));
    }
    Ok(request)
}

fn decode_response(bytes: &[u8]) -> Result<DiscoveryResponse, AudioProcessorHostError> {
    if bytes.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(invalid(
            "VST3 discovery response exceeds the metadata limit",
        ));
    }
    let response: DiscoveryResponse = serde_json::from_slice(bytes)
        .map_err(|error| invalid(format!("VST3 discovery response is invalid: {error}")))?;
    let version = match &response {
        DiscoveryResponse::List { schema_version, .. }
        | DiscoveryResponse::Probe { schema_version, .. } => *schema_version,
    };
    if version != DISCOVERY_VERSION {
        return Err(invalid("unsupported VST3 discovery response version"));
    }
    if let DiscoveryResponse::Probe {
        auxiliary_outputs,
        main_audio_output_count,
        event_bus_contract,
        tuning_channels,
        ..
    } = &response
    {
        validate_audio_output_contract(
            &outputs_from_wire(auxiliary_outputs.clone()),
            *main_audio_output_count,
        )?;
        super::vst3_tuning::validate_channels(event_bus_contract, tuning_channels)?;
    }
    Ok(response)
}

pub(super) fn retire_discovery_failure(
    process: &mut super::supervisor::ProcessOwner,
    primary: AudioProcessorHostError,
) -> AudioProcessorHostError {
    process.terminate_reported("VST3 discovery failure");
    primary
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, AudioProcessorHostError> {
    let metadata = fs::metadata(path)
        .map_err(|error| unavailable(format!("VST3 discovery file is unavailable: {error}")))?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(invalid("VST3 discovery file exceeds its limit"));
    }
    let bytes = fs::read(path)
        .map_err(|error| unavailable(format!("VST3 discovery file read failed: {error}")))?;
    if bytes.len() as u64 > limit {
        return Err(invalid("VST3 discovery file grew beyond its limit"));
    }
    Ok(bytes)
}

fn invalid(detail: impl Into<String>) -> AudioProcessorHostError {
    AudioProcessorHostError::InvalidContract(detail.into())
}

fn unavailable(detail: impl Into<String>) -> AudioProcessorHostError {
    AudioProcessorHostError::Unavailable(detail.into())
}

#[cfg(test)]
mod published_static_configuration {
    use super::*;

    #[test]
    fn static_overrides_use_controller_domains_and_param_ids() {
        let mut parameters = [
            Vst3ParameterDescriptor {
                id: 42,
                name: "Mode".into(),
                default_normalized: 0.0,
                step_count: 2,
                can_automate: true,
                read_only: false,
                flags: 1,
            },
            Vst3ParameterDescriptor {
                id: 7,
                name: "Gain".into(),
                default_normalized: 0.5,
                step_count: 0,
                can_automate: true,
                read_only: false,
                flags: 1,
            },
        ];
        let gain = 0.5 + f64::EPSILON;
        for (index, normalized) in [(0.0, 0.0), (1.0, 0.5), (2.0, 1.0)] {
            assert_eq!(
                normalize_static_parameters(&parameters, vec![(7, gain), (42, index)]).unwrap(),
                vec![(7, gain), (42, normalized)]
            );
        }
        for invalid in [
            vec![(42, 0.5)],
            vec![(42, 3.0)],
            vec![(7, f64::NAN)],
            vec![(7, 2.0)],
            vec![(8, 1.0)],
            vec![(42, 1.0), (7, gain)],
            vec![(42, 1.0), (42, 2.0)],
        ] {
            assert!(normalize_static_parameters(&parameters, invalid).is_err());
        }
        parameters[1].id = 42;
        assert!(normalize_static_parameters(&parameters, vec![(42, 1.0)]).is_err());
        parameters[1].id = 7;
        parameters[1].read_only = true;
        assert!(normalize_static_parameters(&parameters, vec![(7, gain)]).is_err());
    }

    #[test]
    #[ignore = "matching Product helper and published Dusk Audio 4K EQ 2 VST3 required"]
    fn static_oversampling_is_verified_before_worker_start() {
        let helper = PathBuf::from(std::env::var_os("MONDRIAN_VST3_TEST_HELPER").unwrap());
        let binary = PathBuf::from(std::env::var_os("MONDRIAN_DUSK_EQ_VST3").unwrap());
        let descriptors = scan_vst3_binary_descriptors(&helper, &binary).unwrap();
        let plugin = descriptors.iter().find(|plugin| plugin.name == "4K EQ 2").unwrap();
        for mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
            let render = AudioRenderContract {
                sample_rate: 48_000,
                channel_layout: AudioChannelLayout::Stereo,
                max_block_frames: 128,
                processing_mode: mode,
                processor_session_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
                public_output_lookahead_budget_frames:
                    AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
                compensation_delay_scratch_budget_bytes:
                    AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
            };
            let baseline = probe_vst3_plugin_registration_with_state(
                &helper,
                &binary,
                &plugin.class_id,
                render,
                None,
                true,
            )
            .unwrap();
            let descriptor = baseline
                .registration
                .parameters
                .iter()
                .find(|parameter| parameter.name == "Oversampling")
                .unwrap();
            let oversampling = descriptor.id;
            let original =
                baseline.current_values.iter().find(|&&(id, _)| id == oversampling).unwrap().1;
            assert!(original > 0.0);
            let baseline_latency =
                baseline.registration.execution_contract.algorithmic_latency_frames();
            assert!(baseline_latency > 0);
            let mut state = baseline.captured_state.unwrap();
            for (target, latency) in [(0.0, 0), (original, baseline_latency)] {
                let prepared = probe_vst3_plugin_registration_with_state_and_settlement(
                    &helper,
                    &binary,
                    &plugin.class_id,
                    render,
                    Some(&state),
                    false,
                    vec![(
                        oversampling,
                        descriptor.author_scalar_from_normalized(target).unwrap(),
                    )],
                    None,
                )
                .unwrap();
                assert_eq!(
                    prepared.registration.execution_contract.algorithmic_latency_frames(),
                    latency
                );
                state = prepared.captured_state.expect("verified execution seed");
                let cold = probe_vst3_plugin_registration(
                    &helper,
                    &binary,
                    &plugin.class_id,
                    render,
                    Some(&state),
                )
                .unwrap();
                assert_eq!(
                    cold.execution_contract,
                    prepared.registration.execution_contract
                );
            }
        }
    }
}

#[cfg(test)]
mod bundle_tests {
    use super::*;

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn selected_bundle_resolves_one_native_binary_and_rejects_ambiguous_layout() {
        let temp = tempfile::tempdir().expect("bundle fixture");
        let root = temp.path().join("Example.vst3");
        let (folder, extension) = bundle_native_layout().expect("supported test target");
        let native = root.join(folder);
        fs::create_dir_all(&native).expect("native bundle directory");
        let first = native.join(format!("processor.{extension}"));
        fs::write(&first, b"reference binary").expect("first native binary");
        let (resolved, hash) = canonical_binary(&root).expect("resolve bundle");
        assert_eq!(resolved, first.canonicalize().expect("canonical binary"));
        assert_eq!(hash, fingerprint(&first).expect("fingerprint"));

        let second = native.join(format!("alternate.{extension}"));
        fs::write(second, b"ambiguous").expect("second native binary");
        assert!(matches!(
            canonical_binary(&root),
            Err(AudioProcessorHostError::InvalidContract(message))
                if message.contains("multiple native binaries")
        ));
    }

    #[cfg(target_os = "macos")]
    fn make_macos_bundle(bundle: &Path, executable: &str) -> PathBuf {
        let folder = bundle.join("Contents/MacOS");
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            bundle.join("Contents/Info.plist"),
            format!(
                r#"<?xml version="1.0"?>
<plist version="1.0"><dict><key>CFBundlePackageType</key><string>BNDL</string>
<key>CFBundleExecutable</key><string>{executable}</string></dict></plist>"#
            ),
        )
        .unwrap();
        folder
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn declared_bundle_executable_owns_the_module_fingerprint() {
        let temp = tempfile::tempdir().unwrap();
        let bundle = temp.path().join("Instrument.VST3");
        let folder = make_macos_bundle(&bundle, "Audio Module.vst3");
        let helper = folder.join("Helper");
        let main = folder.join("Audio Module.vst3");
        fs::write(&helper, b"helper").unwrap();
        fs::write(&main, b"module").unwrap();

        let expected = (main.canonicalize().unwrap(), fingerprint(&main).unwrap());
        assert_eq!(canonical_binary(&bundle).unwrap(), expected);
        assert_eq!(canonical_binary(&main).unwrap(), expected);
        assert!(matches!(
            canonical_binary(&helper),
            Err(AudioProcessorHostError::InvalidContract(message))
                if message.contains("differs from the bundle executable")
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn unusable_bundle_executable_does_not_select_a_sibling_or_external_file() {
        let temp = tempfile::tempdir().unwrap();
        let bundle = temp.path().join("Missing.vst3");
        let folder = make_macos_bundle(&bundle, "Absent");
        fs::write(folder.join("Helper"), b"helper").unwrap();
        assert!(canonical_binary(&bundle).is_err());

        let outside = temp.path().join("Example.vst3");
        let outside_main = make_macos_bundle(&outside, "Foreign").join("Foreign");
        fs::write(&outside_main, b"external module").unwrap();

        let bundle = temp.path().join("Escaping.vst3");
        let main = make_macos_bundle(&bundle, "Module").join("Module");
        std::os::unix::fs::symlink(&outside_main, &main).unwrap();
        assert!(canonical_binary(&bundle).is_err());
        assert!(canonical_binary(&main).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires the current product worker and an official SDK MDA bundle"]
    fn mda_bundle_and_binary_discover_the_same_native_classes() {
        let helper = PathBuf::from(std::env::var_os("MONDRIAN_VST3_TEST_HELPER").unwrap());
        let bundle = PathBuf::from(std::env::var_os("MONDRIAN_VST3_MDA_BUNDLE").unwrap());
        let (executable, fingerprint) = canonical_binary(&bundle).unwrap();
        let from_bundle = scan_vst3_binary_descriptors(&helper, &bundle).unwrap();
        let from_binary = scan_vst3_binary_descriptors(&helper, &executable).unwrap();
        assert_eq!(
            from_bundle
                .iter()
                .map(|descriptor| (&descriptor.class_id, &descriptor.name))
                .collect::<Vec<_>>(),
            from_binary
                .iter()
                .map(|descriptor| (&descriptor.class_id, &descriptor.name))
                .collect::<Vec<_>>(),
        );
        let dx10 = from_bundle
            .iter()
            .find(|descriptor| descriptor.name.contains("DX10"))
            .expect("SDK instrument class");
        let render = AudioRenderContract {
            sample_rate: 48_000,
            channel_layout: AudioChannelLayout::Stereo,
            max_block_frames: 128,
            processing_mode: AudioProcessingMode::Offline,
            processor_session_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
            public_output_lookahead_budget_frames:
                AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
            compensation_delay_scratch_budget_bytes:
                AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
        };
        let registration =
            probe_vst3_plugin_registration(&helper, &bundle, &dx10.class_id, render, None).unwrap();
        assert_eq!(registration.binary_path, executable);
        assert_eq!(registration.binary_sha256, fingerprint);
        assert!(!registration.parameters.is_empty());
    }

    #[test]
    fn selected_bundle_rejects_wrong_extension_and_missing_native_architecture() {
        let temp = tempfile::tempdir().expect("bundle fixture");
        let ordinary = temp.path().join("Example");
        fs::create_dir_all(&ordinary).expect("ordinary directory");
        assert!(matches!(
            canonical_binary(&ordinary),
            Err(AudioProcessorHostError::InvalidContract(message))
                if message.contains(".vst3")
        ));
        let bundle = temp.path().join("Missing.vst3");
        fs::create_dir_all(&bundle).expect("empty bundle");
        assert!(canonical_binary(&bundle).is_err());
    }
}

#[cfg(test)]
mod version_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn discovery_state_bytes_use_bounded_base64_in_both_directions() {
        for state in [
            None,
            Some(vec![]),
            Some(vec![0, 255, 128]),
            Some(vec![255; MAX_STATE_BYTES]),
        ] {
            let request = DiscoveryRequest {
                schema_version: DISCOVERY_VERSION,
                binary_path: PathBuf::from("never-opened.vst3"),
                operation: DiscoveryOperation::Probe {
                    class_id: "0123456789ABCDEF0123456789ABCDEF".into(),
                    sample_rate: 48_000,
                    channel_layout: AudioChannelLayout::Stereo,
                    max_block_frames: 256,
                    offline: true,
                    state: state.clone(),
                    capture_default_state: false,
                    static_author_values: Vec::new(),
                },
            };
            let bytes = super::super::encode_native_configuration_payload(&request).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let wire = &value["operation"]["state"];
            match state.as_deref() {
                None => assert!(wire.is_null()),
                Some([]) => assert_eq!(wire, ""),
                Some([0, 255, 128]) => assert_eq!(wire, "AP+A"),
                Some(_) => {
                    let encoded = wire.as_str().expect("bounded state is a base64 string");
                    assert_eq!(encoded.len(), 174_764);
                    assert!(encoded.ends_with("//8="));
                }
            }
            for invalid in [
                json!([0, 255, 128]),
                json!("AB=="),
                json!("AA"),
                json!({"base64":"AP+A"}),
            ] {
                let mut bad = value.clone();
                bad["operation"]["state"] = invalid;
                assert!(decode_request(&serde_json::to_vec(&bad).unwrap()).is_err());
            }
            let DiscoveryOperation::Probe { state: decoded, .. } =
                decode_request(&bytes).unwrap().operation
            else {
                panic!("probe round trip changed operation");
            };
            assert_eq!(decoded, state);
            let response = DiscoveryResponse::Probe {
                schema_version: DISCOVERY_VERSION,
                main_audio_input: Vst3MainAudioInput::Present,
                auxiliary_outputs: Vec::new(),
                main_audio_output_count: 1,
                event_bus_contract: Vst3EventBusContractV1::empty(),
                tuning_channels: [0; crate::AUDIO_NOTE_INPUT_PORTS],
                class_id: "0123456789ABCDEF0123456789ABCDEF".into(),
                vendor: None,
                latency_frames: 0,
                tail_frames: 0,
                parameters: vec![],
                current_values: vec![],
                captured_state: state.clone(),
                auxiliary_buses: vec![],
                input_names: vec![],
            };
            let bytes = super::super::encode_native_configuration_payload(&response).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(&value["captured_state"], wire);
            let DiscoveryResponse::Probe { captured_state, .. } = decode_response(&bytes).unwrap()
            else {
                panic!("probe round trip changed response");
            };
            assert_eq!(captured_state, state);
            for invalid in [
                json!([0, 255, 128]),
                json!("AP+A="),
                json!("AP-A"),
                json!("AB=="),
                json!("AA"),
                json!(false),
                json!({"base64":"AP+A"}),
            ] {
                let mut bad = value.clone();
                bad["captured_state"] = invalid;
                assert!(decode_response(&serde_json::to_vec(&bad).unwrap()).is_err());
            }
        }
    }
    #[test]
    fn discovery_complete_packet_limit_is_measured_before_output_allocation() {
        let request = DiscoveryRequest {
            schema_version: DISCOVERY_VERSION,
            binary_path: PathBuf::from("x".repeat(MAX_REQUEST_BYTES as usize)),
            operation: DiscoveryOperation::List {},
        };
        let mut allocated = false;
        assert!(
            super::super::encode_native_configuration_payload_observed(&request, &mut |_| {
                allocated = true
            })
            .is_err()
        );
        assert!(!allocated);
        let mut response = DiscoveryResponse::Probe {
            schema_version: DISCOVERY_VERSION,
            main_audio_input: Vst3MainAudioInput::Present,
            auxiliary_outputs: Vec::new(),
            main_audio_output_count: 1,
            event_bus_contract: Vst3EventBusContractV1::empty(),
            tuning_channels: [0; crate::AUDIO_NOTE_INPUT_PORTS],
            class_id: "0123456789ABCDEF0123456789ABCDEF".into(),
            vendor: Some(String::new()),
            latency_frames: 0,
            tail_frames: 0,
            parameters: vec![],
            current_values: vec![],
            captured_state: Some(vec![255; MAX_STATE_BYTES]),
            auxiliary_buses: vec![],
            input_names: vec![],
        };
        let base = super::super::encode_native_configuration_payload(&response).unwrap().len();
        if let DiscoveryResponse::Probe { vendor, .. } = &mut response {
            *vendor = Some("x".repeat(MAX_RESPONSE_BYTES as usize - base));
        }
        let exact =
            super::super::encode_native_configuration_payload_observed(&response, &mut |_| {
                allocated = true
            })
            .unwrap();
        assert!(allocated);
        assert_eq!(exact.len(), MAX_RESPONSE_BYTES as usize);
        assert!(decode_response(&exact).is_ok());
        drop(exact);
        if let DiscoveryResponse::Probe { vendor, .. } = &mut response {
            vendor.as_mut().unwrap().push('x');
        }
        allocated = false;
        assert!(
            super::super::encode_native_configuration_payload_observed(&response, &mut |_| {
                allocated = true
            })
            .is_err()
        );
        assert!(!allocated, "one extra byte is refused during measurement");
        let oversized = vec![b' '; MAX_RESPONSE_BYTES as usize + 1];
        assert!(decode_request(&oversized).err().unwrap().to_string().contains("metadata limit"));
        assert!(decode_response(&oversized)
            .err()
            .unwrap()
            .to_string()
            .contains("metadata limit"));
    }
    #[test]
    fn discovery_refuses_legacy_missing_unknown_and_wrong_versions_in_both_directions() {
        // Frozen legacy request/response discriminators: the old request denied
        // unknown fields and the old response only recognized list/probe.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct LegacyRequest {
            binary_path: PathBuf,
            operation: DiscoveryOperation,
        }
        #[derive(Deserialize)]
        #[serde(tag = "kind")]
        enum LegacyResponse {
            #[serde(rename = "list")]
            List {},
            #[serde(rename = "probe")]
            Probe {},
        }
        #[derive(Deserialize)]
        #[serde(tag = "kind")]
        enum PreviousResponse {
            #[serde(rename = "list_v2")]
            List {},
            #[serde(rename = "probe_v2")]
            Probe {},
        }
        #[derive(Deserialize)]
        #[serde(tag = "kind")]
        enum PreviousV3Response {
            #[serde(rename = "list_v3")]
            List {},
            #[serde(rename = "probe_v3")]
            Probe {},
        }
        #[derive(Deserialize)]
        #[serde(tag = "kind")]
        enum PreviousV4Response {
            #[serde(rename = "list_v4")]
            List {},
            #[serde(rename = "probe_v4")]
            Probe {},
        }
        let legacy_request = json!({"binary_path":"legacy.vst3", "operation":{"kind":"list"}});
        let old: LegacyRequest = serde_json::from_value(legacy_request.clone()).unwrap();
        assert_eq!(old.binary_path, PathBuf::from("legacy.vst3"));
        assert!(matches!(old.operation, DiscoveryOperation::List {}));
        assert!(decode_request(&serde_json::to_vec(&legacy_request).unwrap()).is_err());
        let request = serde_json::to_value(DiscoveryRequest {
            schema_version: DISCOVERY_VERSION,
            binary_path: PathBuf::from("current.vst3"),
            operation: DiscoveryOperation::List {},
        })
        .unwrap();
        assert!(decode_request(&serde_json::to_vec(&request).unwrap()).is_ok());
        assert!(serde_json::from_value::<LegacyRequest>(request.clone()).is_err());
        for (field, value) in [
            ("schema_version", json!(1)),
            ("schema_version", json!(2)),
            ("schema_version", json!(3)),
            ("schema_version", json!(4)),
            ("schema_version", json!(5)),
            ("schema_version", json!(6)),
            ("schema_version", json!(7)),
            ("schema_version", json!(8)),
            ("schema_version", json!(9)),
            ("unexpected", json!(true)),
        ] {
            let mut bad = request.clone();
            bad[field] = value;
            assert!(decode_request(&serde_json::to_vec(&bad).unwrap()).is_err());
        }
        let mut bad = request.clone();
        bad["operation"]["unexpected"] = json!(true);
        assert!(decode_request(&serde_json::to_vec(&bad).unwrap()).is_err());
        for old_kind in ["list", "probe"] {
            let new_kind = format!("{old_kind}_v{DISCOVERY_VERSION}");
            let mut current = if old_kind == "list" {
                json!({"kind":new_kind,"schema_version":DISCOVERY_VERSION,"descriptors":[]})
            } else {
                json!({"kind":new_kind,"schema_version":DISCOVERY_VERSION,"class_id":"0123456789ABCDEF0123456789ABCDEF","vendor":null,"latency_frames":0,"tail_frames":0,"parameters":[],"current_values":[],"captured_state":null,"auxiliary_buses":[],"input_names":[],"main_audio_input":"present","auxiliary_outputs":[],"main_audio_output_count":1,"event_bus_contract":{"schema_version":1,"inputs":[],"outputs":[]},"tuning_channels":([0_u16; crate::AUDIO_NOTE_INPUT_PORTS])})
            };
            assert!(decode_response(&serde_json::to_vec(&current).unwrap()).is_ok());
            assert!(serde_json::from_value::<LegacyResponse>(current.clone()).is_err());
            assert!(serde_json::from_value::<PreviousResponse>(current.clone()).is_err());
            assert!(serde_json::from_value::<PreviousV3Response>(current.clone()).is_err());
            assert!(serde_json::from_value::<PreviousV4Response>(current.clone()).is_err());
            let mut previous_v7 = current.clone();
            previous_v7["kind"] = json!(format!("{old_kind}_v7"));
            previous_v7["schema_version"] = json!(7);
            if old_kind == "probe" {
                previous_v7.as_object_mut().unwrap().remove("auxiliary_outputs");
                previous_v7["audio_output_count"] = json!(1);
            }
            assert!(decode_response(&serde_json::to_vec(&previous_v7).unwrap()).is_err());
            let mut previous_v6 = current.clone();
            previous_v6["kind"] = json!(format!("{old_kind}_v6"));
            previous_v6["schema_version"] = json!(6);
            assert!(decode_response(&serde_json::to_vec(&previous_v6).unwrap()).is_err());
            let mut previous_v5 = current.clone();
            previous_v5["kind"] = json!(format!("{old_kind}_v5"));
            previous_v5["schema_version"] = json!(5);
            previous_v5.as_object_mut().unwrap().remove("main_audio_output_count");
            assert!(decode_response(&serde_json::to_vec(&previous_v5).unwrap()).is_err());
            let mut previous_v4 = current.clone();
            previous_v4.as_object_mut().unwrap().remove("main_audio_output_count");
            previous_v4["kind"] = json!(format!("{old_kind}_v4"));
            previous_v4["schema_version"] = json!(4);
            previous_v4.as_object_mut().unwrap().remove("audio_output_count");
            assert!(serde_json::from_value::<PreviousV4Response>(previous_v4.clone()).is_ok());
            assert!(decode_response(&serde_json::to_vec(&previous_v4).unwrap()).is_err());
            let mut previous_v3 = current.clone();
            previous_v3["kind"] = json!(format!("{old_kind}_v3"));
            previous_v3["schema_version"] = json!(3);
            previous_v3.as_object_mut().unwrap().remove("main_audio_input");
            assert!(serde_json::from_value::<PreviousV3Response>(previous_v3.clone()).is_ok());
            assert!(decode_response(&serde_json::to_vec(&previous_v3).unwrap()).is_err());
            let mut previous = current.clone();
            previous["kind"] = json!(format!("{old_kind}_v2"));
            previous["schema_version"] = json!(2);
            previous.as_object_mut().unwrap().remove("input_names");
            assert!(serde_json::from_value::<PreviousResponse>(previous.clone()).is_ok());
            assert!(decode_response(&serde_json::to_vec(&previous).unwrap()).is_err());
            let mut legacy = current.clone();
            legacy["kind"] = json!(old_kind);
            legacy.as_object_mut().unwrap().remove("schema_version");
            legacy.as_object_mut().unwrap().remove("event_bus_contract");
            assert!(serde_json::from_value::<LegacyResponse>(legacy.clone()).is_ok());
            assert!(decode_response(&serde_json::to_vec(&legacy).unwrap()).is_err());
            for (field, value) in [
                ("schema_version", json!(1)),
                ("schema_version", json!(2)),
                ("schema_version", json!(3)),
                ("schema_version", json!(4)),
                ("schema_version", json!(5)),
                ("schema_version", json!(6)),
                ("schema_version", json!(7)),
                ("schema_version", json!(8)),
                ("schema_version", json!(9)),
                ("unexpected", json!(true)),
            ] {
                let mut bad = current.clone();
                bad[field] = value;
                assert!(decode_response(&serde_json::to_vec(&bad).unwrap()).is_err());
            }
            if old_kind == "probe" {
                for field in [
                    "event_bus_contract",
                    "input_names",
                    "main_audio_input",
                    "auxiliary_outputs",
                    "main_audio_output_count",
                ] {
                    let mut missing = current.clone();
                    missing.as_object_mut().unwrap().remove(field);
                    assert!(decode_response(&serde_json::to_vec(&missing).unwrap()).is_err());
                }
                let buses = |count| {
                    json!((1..count).map(|index| {
                        json!({"bus_key":format!("vst3.audio-output.{index}"), "channel_layout":"Mono"})
                    }).collect::<Vec<_>>())
                };
                for outputs in [
                    json!(0),
                    json!(null),
                    buses(33),
                    json!([{"bus_key":"vst3.audio-output.2","channel_layout":"Mono"}]),
                ] {
                    let mut bad = current.clone();
                    bad["auxiliary_outputs"] = outputs;
                    assert!(decode_response(&serde_json::to_vec(&bad).unwrap()).is_err());
                }
                for count in [1, 3, 32] {
                    let mut valid = current.clone();
                    valid["auxiliary_outputs"] = buses(count);
                    assert!(decode_response(&serde_json::to_vec(&valid).unwrap()).is_ok());
                }
                for prefix in [
                    json!(0),
                    json!(2),
                    json!(33),
                    json!(256),
                    json!(null),
                    json!("1"),
                ] {
                    let mut bad = current.clone();
                    bad["main_audio_output_count"] = prefix;
                    assert!(decode_response(&serde_json::to_vec(&bad).unwrap()).is_err());
                }
                for (total, main) in [(1, 1), (3, 1), (3, 2), (3, 3), (32, 32)] {
                    let mut valid = current.clone();
                    valid["auxiliary_outputs"] = buses(total);
                    valid["main_audio_output_count"] = json!(main);
                    assert!(decode_response(&serde_json::to_vec(&valid).unwrap()).is_ok());
                }
                for shape in [json!(null), json!(false), json!("unknown")] {
                    let mut bad = current.clone();
                    bad["main_audio_input"] = shape;
                    assert!(decode_response(&serde_json::to_vec(&bad).unwrap()).is_err());
                }
                let mut null_names = current.clone();
                null_names["input_names"] = serde_json::Value::Null;
                assert!(decode_response(&serde_json::to_vec(&null_names).unwrap()).is_err());
                let mut unknown_name_field = current.clone();
                unknown_name_field["input_names"] = json!([{
                    "bus_key":"vst3.audio-input.1", "name":"Sidechain", "unexpected":true
                }]);
                assert!(
                    decode_response(&serde_json::to_vec(&unknown_name_field).unwrap()).is_err()
                );
            }
            current.as_object_mut().unwrap().remove("schema_version");
            assert!(decode_response(&serde_json::to_vec(&current).unwrap()).is_err());
        }
    }

    #[test]
    fn probe_input_names_accept_empty_and_reordered_snapshots_without_changing_bus_identity() {
        let buses = || {
            ["vst3.audio-input.1", "vst3.audio-input.2"]
                .map(|bus_key| AuxiliaryBusWire {
                    bus_key: bus_key.to_owned(),
                    channel_layout: AudioChannelLayout::Stereo,
                })
                .to_vec()
        };
        let expected = auxiliary_from_wire(buses());
        assert_eq!(decode_probe_inputs(buses(), &[]).unwrap(), expected);
        let names = vec![
            AudioProcessorPortName {
                bus_key: "vst3.audio-input.2".to_owned(),
                name: "Second native input".to_owned(),
            },
            AudioProcessorPortName {
                bus_key: "vst3.audio-input.1".to_owned(),
                name: "First native input".to_owned(),
            },
        ];
        let snapshot = serde_json::to_value(&names).unwrap();
        assert_eq!(decode_probe_inputs(buses(), &names).unwrap(), expected);
        assert_eq!(serde_json::to_value(&names).unwrap(), snapshot);
    }

    #[test]
    fn probe_input_metadata_accepts_31_auxiliary_ports_and_refuses_32_before_conversion() {
        let buses = |count| {
            (1..=count)
                .map(|index| AuxiliaryBusWire {
                    bus_key: format!("vst3.audio-input.{index}"),
                    channel_layout: AudioChannelLayout::Stereo,
                })
                .collect()
        };
        let contract = decode_probe_inputs(buses(31), &[]).expect("31 admitted auxiliary ports");
        assert_eq!(contract.buses.len(), 31);
        assert!(matches!(
            decode_probe_inputs(buses(32), &[]),
            Err(AudioProcessorHostError::InvalidContract(detail))
                if detail == "VST3 probe returned excessive auxiliary ports"
        ));
    }

    #[test]
    fn probe_input_names_refuse_duplicate_unknown_keys_and_invalid_native_text() {
        let buses = || {
            ["vst3.audio-input.1", "vst3.audio-input.2"]
                .map(|bus_key| AuxiliaryBusWire {
                    bus_key: bus_key.to_owned(),
                    channel_layout: AudioChannelLayout::Stereo,
                })
                .to_vec()
        };
        let name = |bus_key: &str, text: &str| AudioProcessorPortName {
            bus_key: bus_key.to_owned(),
            name: text.to_owned(),
        };
        for names in [
            vec![
                name("vst3.audio-input.1", "A"),
                name("vst3.audio-input.1", "B"),
            ],
            vec![name("vst3.audio-input.3", "Unknown")],
            vec![name("vst3.audio-input.1", "")],
            vec![name("vst3.audio-input.1", "line\nbreak")],
            vec![name("vst3.audio-input.1", &"x".repeat(1025))],
        ] {
            assert!(matches!(
                decode_probe_inputs(buses(), &names),
                Err(AudioProcessorHostError::InvalidContract(_))
            ));
        }
    }
}

#[cfg(all(test, windows))]
mod cold_settlement_probe_controls {
    use super::super::clap_discovery::cold_settlement_probe_controls::Recorder;
    use super::*;

    #[test]
    #[ignore = "current normal Product and the existing owned stateful VST3 Gain DLL"]
    fn observed_vst3_fresh_probe_reports_original_child_settled() {
        let helper = PathBuf::from(
            std::env::var_os("MONDRIAN_VST3_TEST_HELPER").expect("current normal Product helper"),
        );
        let plugin = PathBuf::from(
            std::env::var_os("MONDRIAN_VST3_STATEFUL_TEST_PLUGIN")
                .expect("existing owned stateful VST3 Gain DLL"),
        );
        assert!(helper.is_absolute() && fs::metadata(&helper).unwrap().is_file());
        let render = AudioRenderContract {
            sample_rate: 48_000,
            channel_layout: AudioChannelLayout::Stereo,
            max_block_frames: 4,
            processing_mode: AudioProcessingMode::Realtime,
            processor_session_scratch_budget_bytes: 1024 * 1024,
            public_output_lookahead_budget_frames: 1024,
            compensation_delay_scratch_budget_bytes: 1024 * 1024,
        };
        let mut component = Vec::from(*b"MSG1");
        component.extend_from_slice(&1_u32.to_le_bytes());
        component.extend_from_slice(&0.5_f64.to_le_bytes());
        let mut state = Vec::from(*b"VST3HOST_STATE\0\0");
        state.extend_from_slice(&1_u32.to_le_bytes());
        state.extend_from_slice(&(component.len() as u32).to_le_bytes());
        state.extend_from_slice(&(component.len() as u32).to_le_bytes());
        state.extend_from_slice(&component);
        state.extend_from_slice(&component);
        let (recorder, registrar) = Recorder::registrar(false);
        let probe = probe_vst3_plugin_registration_with_state_and_settlement(
            &helper,
            &plugin,
            "AE4C8B1910234F819CA26D315F8702A1",
            render,
            Some(&state),
            true,
            Vec::new(),
            Some(&registrar),
        )
        .expect("actual observed Discovery4 fresh probe");
        assert_eq!(
            probe.registration.class_id,
            "AE4C8B1910234F819CA26D315F8702A1"
        );
        assert_eq!(
            probe.registration.binary_sha256,
            fingerprint(&plugin).unwrap()
        );
        assert_eq!(
            probe.registration.main_audio_input,
            Vst3MainAudioInput::Present
        );
        assert!(probe.registration.auxiliary_inputs.buses.is_empty());
        assert!(probe.input_names.is_empty());
        assert_eq!(probe.captured_state.as_deref(), Some(state.as_slice()));
        assert_eq!(probe.current_values, [(0, 0.5)]);
        assert_eq!(probe.registration.parameters.len(), 1);
        let parameter = &probe.registration.parameters[0];
        assert_eq!((parameter.id, parameter.name.as_str()), (0, "Gain"));
        assert_eq!(parameter.default_normalized, 1.0);
        assert_eq!(parameter.step_count, 0);
        assert!(parameter.can_automate && !parameter.read_only);
        assert_eq!(
            probe.registration.execution_contract.algorithmic_latency_frames(),
            0
        );
        assert_eq!(
            probe.registration.execution_contract.tail(),
            AudioProcessorTail::None
        );
        assert!(probe.registration.execution_contract.realtime_capable());
        drop(registrar);
        recorder.assert_finished(false);
    }
}
