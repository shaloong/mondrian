//! Cold render-context negotiation, before native state restoration.
//!
//! A known Main mismatch may use an exact port request or one unique
//! matching preset that preserves the Main input role. The full scanner admits
//! the installed topology, including after state restoration.
use super::clap_discovery::{MAX_INPUT_PORTS, MAX_OUTPUT_PORTS};
use super::clap_speaker_layout::{
    encode_surround_order, layout_port_type, read_surround_order, MAX_SURROUND_CHANNELS,
};
use super::ClapMainAudioInput;
use crate::AudioProcessorHostError;
use clack_extensions::audio_ports::{
    AudioPortFlags, AudioPortInfo, AudioPortInfoBuffer, AudioPortType, PluginAudioPorts,
};
use clack_extensions::audio_ports_config::{
    AudioPortsConfigBuffer, AudioPortsConfiguration, MainPortInfo, PluginAudioPortsConfig,
    PluginAudioPortsConfigInfo,
};
use clack_extensions::configurable_audio_ports::{
    AudioPortRequest, AudioPortRequestDetails, PluginConfigurableAudioPorts,
};
use clack_extensions::surround::PluginSurround;
use clack_host::plugin::InactivePluginMainThreadHandle;
use clack_host::prelude::ClapId;
use mondrian_core::AudioChannelLayout;

// Cold-query resource bound, unrelated to project or plugin defaults.
const MAX_CONFIGURATIONS: usize = 128;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PresetMetadata {
    pub(super) id: u32,
    pub(super) name: Option<String>,
    pub(super) main_input: ClapMainAudioInput,
    pub(super) input_ports: u32,
    pub(super) output_ports: u32,
}

pub(super) fn list_presets(
    handle: &InactivePluginMainThreadHandle<'_>,
    layout: AudioChannelLayout,
) -> Result<Vec<PresetMetadata>, AudioProcessorHostError> {
    let Some(configs) = handle.get_extension::<PluginAudioPortsConfig>() else {
        return Ok(Vec::new());
    };
    let Some(expected_type) = layout_port_type(layout) else {
        return Ok(Vec::new());
    };
    let mut presets = Vec::new();
    visit_presets(handle, configs, |config| {
        if let Some(main_input) = match_main_layouts(config, layout, expected_type, true) {
            let name = std::str::from_utf8(config.name)
                .ok()
                .map(str::trim)
                .filter(|value| !value.is_empty() && !value.chars().any(char::is_control))
                .map(str::to_owned);
            presets.push(PresetMetadata {
                id: config.id.get(),
                name,
                main_input,
                input_ports: config.input_port_count,
                output_ports: config.output_port_count,
            });
        }
    })?;
    if !presets.is_empty() {
        require_surround_mapping(handle, expected_type)?;
    }
    Ok(presets)
}

pub(super) fn validate_presets(
    presets: &[PresetMetadata],
    layout: AudioChannelLayout,
) -> Result<(), AudioProcessorHostError> {
    if presets.len() > MAX_CONFIGURATIONS {
        return Err(invalid(
            "CLAP audio configuration response exceeds capacity",
        ));
    }
    let mut ids = [0; MAX_CONFIGURATIONS];
    for (index, preset) in presets.iter().enumerate() {
        if preset.id == u32::MAX
            || ids[..index].contains(&preset.id)
            || preset.input_ports < preset.main_input.port_offset() as u32
            || preset.input_ports > MAX_INPUT_PORTS
            || preset.main_input.layout(layout).is_some_and(|input| {
                ClapMainAudioInput::from_layout(layout, input) != Some(preset.main_input)
            })
            || !(1..=MAX_OUTPUT_PORTS).contains(&preset.output_ports)
            || preset.name.as_ref().is_some_and(|name| {
                name.is_empty() || name.len() > 256 || name.chars().any(char::is_control)
            })
        {
            return Err(invalid("CLAP audio configuration response is invalid"));
        }
        ids[index] = preset.id;
    }
    Ok(())
}

// Copy only bounded facts; no native string borrow survives another call.
// None is no Main input, Some(false) is a present ordinal Main input.
struct SelectedSummary {
    id: ClapId,
    inputs: u32,
    outputs: u32,
    main_input: ClapMainAudioInput,
    main_input_named: Option<bool>,
    main_output_named: bool,
}

fn invalid(detail: impl Into<String>) -> AudioProcessorHostError {
    AudioProcessorHostError::InvalidContract(detail.into())
}

pub(super) fn requested_id(value: Option<u32>) -> Result<Option<ClapId>, AudioProcessorHostError> {
    value
        .map(|id| {
            ClapId::from_raw(id).ok_or_else(|| invalid("invalid CLAP audio port configuration ID"))
        })
        .transpose()
}

fn require_surround_mapping(
    handle: &InactivePluginMainThreadHandle<'_>,
    port_type: AudioPortType<'_>,
) -> Result<(), AudioProcessorHostError> {
    if port_type == AudioPortType::SURROUND && handle.get_extension::<PluginSurround>().is_none() {
        return Err(invalid(
            "CLAP surround presets require the Surround extension to identify speakers",
        ));
    }
    Ok(())
}

fn verify_selected_id(
    handle: &InactivePluginMainThreadHandle<'_>,
    selected: ClapId,
) -> Result<(), AudioProcessorHostError> {
    if let Some(info) = handle.get_extension::<PluginAudioPortsConfigInfo>()
        && info.current_config(handle) != Some(selected)
    {
        return Err(invalid(
            "CLAP selected audio configuration ID was not applied",
        ));
    }
    Ok(())
}

/// Preserve the selected routing geometry across cold setup. When the optional
/// configuration-info extension is available, validate the preset ID as well.
pub(super) struct SelectedConfiguration {
    id: ClapId,
    geometry: AudioPortGeometry,
}

#[derive(PartialEq, Eq)]
struct AudioPortGeometry {
    ports: Vec<(bool, ClapId, bool, AudioChannelLayout)>,
    lane_orders: super::clap_speaker_layout::PortLaneOrders,
}

impl SelectedConfiguration {
    pub(super) fn capture(
        handle: &InactivePluginMainThreadHandle<'_>,
        layout: AudioChannelLayout,
        id: Option<ClapId>,
    ) -> Result<Option<Self>, AudioProcessorHostError> {
        let Some(id) = id else { return Ok(None) };
        Ok(Some(Self {
            id,
            geometry: AudioPortGeometry::read(handle, layout)?,
        }))
    }

    pub(super) fn verify(
        &self,
        handle: &InactivePluginMainThreadHandle<'_>,
        layout: AudioChannelLayout,
    ) -> Result<(), AudioProcessorHostError> {
        verify_selected_id(handle, self.id)?;
        if AudioPortGeometry::read(handle, layout)? != self.geometry {
            return Err(invalid(
                "CLAP selected audio configuration geometry changed during cold setup",
            ));
        }
        Ok(())
    }
}

impl AudioPortGeometry {
    fn read(
        handle: &InactivePluginMainThreadHandle<'_>,
        layout: AudioChannelLayout,
    ) -> Result<Self, AudioProcessorHostError> {
        let mut scratch = super::clap_metadata::MetadataScanScratch::new();
        let mut ports = Vec::new();
        let (_, _, _, _, lane_orders) = super::clap_metadata::scan_audio_ports(
            handle,
            layout,
            true,
            &mut scratch,
            |is_input, _, port, layout| {
                ports.push((
                    is_input,
                    port.id,
                    port.flags.contains(AudioPortFlags::IS_MAIN),
                    layout,
                ));
            },
        )?;
        Ok(Self { ports, lane_orders })
    }
}

/// Requires an inactive main-thread borrow. Never call after native load or on
/// a stopped retained instance: those already have an admitted native topology.
pub(super) fn negotiate_initial(
    handle: &mut InactivePluginMainThreadHandle<'_>,
    layout: AudioChannelLayout,
    selected_id: Option<ClapId>,
) -> Result<bool, AudioProcessorHostError> {
    if let Some(id) = selected_id {
        let configs = handle
            .get_extension::<PluginAudioPortsConfig>()
            .ok_or_else(|| invalid("CLAP plugin has no audio port configuration presets"))?;
        return select_preset(handle, configs, layout, PresetSelection::Explicit(id));
    }
    if layout_port_type(layout).is_none() {
        return Ok(false); // Full admission reports unsupported layouts.
    }
    let presets = handle.get_extension::<PluginAudioPortsConfig>();
    let push = handle.get_extension::<PluginConfigurableAudioPorts>();
    if presets.is_none() && push.is_none() {
        return Ok(false);
    }
    let Some(ports) = handle.get_extension::<PluginAudioPorts>() else {
        return Ok(false);
    };
    if !(1..=MAX_OUTPUT_PORTS).contains(&ports.count(handle, false)) {
        return Ok(false);
    }
    // Preserve every already-compatible preset. In particular, do not select
    // between different sidechains/effect modes with identical Main layouts.
    let mut buffer = AudioPortInfoBuffer::new();
    let Some(output) = ports.get(handle, 0, false, &mut buffer) else {
        return Ok(false);
    };
    if !output.flags.contains(AudioPortFlags::IS_MAIN) {
        return Ok(false);
    }
    let Some(output_matches) = main_matches_layout(handle, false, &output, layout) else {
        return Ok(false); // Full admission reports malformed maps.
    };
    let Some(input_count) = ports.count_raw(handle, true) else {
        return Ok(false);
    };
    if input_count > MAX_INPUT_PORTS {
        return Ok(false);
    }
    let (has_main_input, input_matches) = if input_count == 0 {
        (false, None)
    } else {
        let mut buffer = AudioPortInfoBuffer::new();
        let Some(input) = ports.get(handle, 0, true, &mut buffer) else {
            return Ok(false);
        };
        if input.flags.contains(AudioPortFlags::IS_MAIN) {
            (true, main_matches_layout(handle, true, &input, layout))
        } else {
            (false, None)
        }
    };
    if output_matches && input_matches.unwrap_or(true) {
        return Ok(false);
    }
    if let Some(push) = push
        && (!has_main_input || input_matches.is_some())
        && push_main_configuration(handle, push, layout, has_main_input)?
    {
        return Ok(true);
    }
    let Some(configs) = presets else {
        return Ok(false);
    };
    select_preset(
        handle,
        configs,
        layout,
        PresetSelection::Automatic { has_main_input },
    )
}

enum PresetSelection {
    Automatic { has_main_input: bool },
    Explicit(ClapId),
}

fn visit_presets(
    handle: &InactivePluginMainThreadHandle<'_>,
    configs: PluginAudioPortsConfig,
    mut visit: impl FnMut(&AudioPortsConfiguration<'_>),
) -> Result<(), AudioProcessorHostError> {
    let count = configs.count(handle) as usize;
    if count > MAX_CONFIGURATIONS {
        return Err(invalid(
            "CLAP audio configuration list exceeds cold-query capacity",
        ));
    }
    let mut ids = [0; MAX_CONFIGURATIONS];
    let mut buffer = AudioPortsConfigBuffer::new();
    for index in 0..count {
        let config = configs
            .get(handle, index as u32, &mut buffer)
            .ok_or_else(|| invalid("CLAP audio configuration metadata is unavailable"))?;
        if ids[..index].contains(&config.id.get()) {
            return Err(invalid("CLAP audio configuration IDs are duplicated"));
        }
        ids[index] = config.id.get();
        if (config.main_input.is_some() && config.input_port_count == 0)
            || (config.main_output.is_some() && config.output_port_count == 0)
        {
            return Err(invalid(
                "CLAP audio configuration Main counts are contradictory",
            ));
        }
        visit(&config);
    }
    Ok(())
}

pub(super) fn named_mono_or_stereo(
    kind: Option<AudioPortType<'_>>,
    channels: u32,
) -> Option<AudioChannelLayout> {
    match channels {
        1 if kind == Some(AudioPortType::MONO) => Some(AudioChannelLayout::Mono),
        2 if kind == Some(AudioPortType::STEREO) => Some(AudioChannelLayout::Stereo),
        _ => None,
    }
}

fn match_main_layouts(
    config: &AudioPortsConfiguration<'_>,
    layout: AudioChannelLayout,
    expected_type: AudioPortType<'_>,
    allow_conversion: bool,
) -> Option<ClapMainAudioInput> {
    let matches = |main: MainPortInfo<'_>| {
        main.channel_count as usize == layout.channel_count()
            && (main.port_type == Some(expected_type)
                || (main.port_type.is_none() && expected_type != AudioPortType::SURROUND))
    };
    if config.input_port_count > MAX_INPUT_PORTS
        || !(1..=MAX_OUTPUT_PORTS).contains(&config.output_port_count)
        || !config.main_output.is_some_and(matches)
    {
        return None;
    }

    match config.main_input {
        None => Some(ClapMainAudioInput::Absent),
        Some(_) if config.input_port_count == 0 => None,
        Some(input) if matches(input) => Some(ClapMainAudioInput::Present),
        Some(input) if allow_conversion => ClapMainAudioInput::from_layout(
            layout,
            named_mono_or_stereo(input.port_type, input.channel_count)?,
        ),
        Some(_) => None,
    }
}

fn select_preset(
    handle: &mut InactivePluginMainThreadHandle<'_>,
    configs: PluginAudioPortsConfig,
    layout: AudioChannelLayout,
    selection: PresetSelection,
) -> Result<bool, AudioProcessorHostError> {
    let expected_type =
        layout_port_type(layout).ok_or_else(|| invalid("CLAP Main layout is unsupported"))?;
    let mut candidate = None;
    let mut ambiguous = false;
    visit_presets(handle, configs, |config| {
        let eligible = match selection {
            PresetSelection::Automatic { has_main_input } => {
                config.main_input.is_some() == has_main_input
            }
            PresetSelection::Explicit(id) => config.id == id,
        };
        if eligible
            && let Some(main_input) = match_main_layouts(
                config,
                layout,
                expected_type,
                matches!(selection, PresetSelection::Explicit(_)),
            )
        {
            ambiguous |= candidate.is_some();
            candidate = Some(SelectedSummary {
                id: config.id,
                inputs: config.input_port_count,
                outputs: config.output_port_count,
                main_input,
                main_input_named: config.main_input.map(|main| main.port_type.is_some()),
                main_output_named: config.main_output.is_some_and(|main| main.port_type.is_some()),
            });
        }
    })?;
    if candidate.is_some() {
        require_surround_mapping(handle, expected_type)?;
    }
    if ambiguous {
        return Err(invalid(
            "CLAP audio configuration requires an explicit choice: multiple matching Main layouts",
        ));
    }
    let Some(selected) = candidate else {
        return match selection {
            PresetSelection::Automatic { .. } => Ok(false),
            PresetSelection::Explicit(id) => Err(invalid(format!(
                "CLAP audio port configuration {} is unavailable for the requested Main layout",
                id.get(),
            ))),
        };
    };
    configs.select(handle, selected.id).map_err(|error| {
        AudioProcessorHostError::Unavailable(format!(
            "CLAP audio configuration select failed: {error}"
        ))
    })?;
    verify_selected_id(handle, selected.id)?;
    // A summary cannot establish Aux/output layouts, IDs or roles. Always use
    // the existing full scanner; do not activate based on the summary alone.
    let mut scratch = super::clap_metadata::MetadataScanScratch::new();
    let mut main_input_named = None;
    let mut main_output_named = None;
    let (main, output, auxiliary_inputs, auxiliary_outputs, _) =
        super::clap_metadata::scan_audio_ports(
            handle,
            layout,
            matches!(selection, PresetSelection::Explicit(_)),
            &mut scratch,
            |is_input, index, port, _| {
                if is_input && port.flags.contains(AudioPortFlags::IS_MAIN) {
                    main_input_named = Some(port.port_type.is_some());
                } else if !is_input && index == 0 {
                    main_output_named = Some(port.port_type.is_some());
                }
            },
        )?;
    let actual_inputs = auxiliary_inputs + main.port_offset();
    if actual_inputs != selected.inputs as usize
        || auxiliary_outputs + usize::from(output.is_some()) != selected.outputs as usize
    {
        return Err(invalid(
            "CLAP selected audio configuration port counts disagree with its summary",
        ));
    }
    if main != selected.main_input
        || main_input_named != selected.main_input_named
        || main_output_named != Some(selected.main_output_named)
    {
        return Err(invalid(
            "CLAP selected audio configuration Main roles or types disagree with its summary",
        ));
    }
    Ok(true)
}

/// An arbitrary or extension-defined layout can be replaced before activation.
fn main_matches_layout(
    handle: &InactivePluginMainThreadHandle<'_>,
    is_input: bool,
    port: &AudioPortInfo<'_>,
    requested: AudioChannelLayout,
) -> Option<bool> {
    match (port.channel_count, port.port_type) {
        (0, _) => None,
        (1, kind) if kind.is_none_or(|kind| kind == AudioPortType::MONO) => {
            Some(requested == AudioChannelLayout::Mono)
        }
        (2, kind) if kind.is_none_or(|kind| kind == AudioPortType::STEREO) => {
            Some(requested == AudioChannelLayout::Stereo)
        }
        (width, Some(kind)) if kind == AudioPortType::SURROUND => {
            read_surround_order(handle, is_input, 0, width as usize)
                .map(|(layout, _)| layout == requested)
        }
        (_, Some(kind)) if kind == AudioPortType::MONO || kind == AudioPortType::STEREO => None,
        _ => Some(false),
    }
}

fn push_main_configuration(
    handle: &mut InactivePluginMainThreadHandle<'_>,
    config: PluginConfigurableAudioPorts,
    layout: AudioChannelLayout,
    has_main_input: bool,
) -> Result<bool, AudioProcessorHostError> {
    let mut raw = [0; MAX_SURROUND_CHANNELS];
    let details = match layout {
        AudioChannelLayout::Mono => AudioPortRequestDetails::mono(),
        AudioChannelLayout::Stereo => AudioPortRequestDetails::stereo(),
        _ => match encode_surround_order(layout, &mut raw) {
            Some(map) => map.into(),
            None => return Ok(false),
        },
    };
    // A Main effect pair is submitted atomically. For a generator, index zero
    // on the input side is either absent or an auxiliary and is never requested.
    let requests = [
        AudioPortRequest::new(false, 0, details),
        AudioPortRequest::new(true, 0, details),
    ];
    let requests = &requests[..1 + usize::from(has_main_input)];
    if !config.can_apply_configuration(handle, requests) {
        return Ok(false);
    }
    if !config.apply_configuration(handle, requests) {
        return Err(invalid(
            "CLAP refused its accepted Main port configuration request",
        ));
    }
    let mut scratch = super::clap_metadata::MetadataScanScratch::new();
    let (main, output, _, _, _) = super::clap_metadata::scan_audio_ports(
        handle,
        layout,
        false,
        &mut scratch,
        |_, _, _, _| {},
    )?;
    if (main == super::ClapMainAudioInput::Present) != has_main_input || output.is_none() {
        return Err(invalid("CLAP configuration changed its Main port roles"));
    }
    Ok(true)
}
