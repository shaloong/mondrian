//! Typed negotiation of one concrete realtime audio output contract.

use cpal::traits::{DeviceTrait, HostTrait};
use mondrian_core::AudioChannelLayout;
#[cfg(target_os = "windows")]
use mondrian_core::AudioChannelPosition;
use serde::{Deserialize, Deserializer, Serialize};
use std::str::FromStr;

const MAX_SERIALIZED_AUDIO_DEVICE_ID_BYTES: usize = 4_096;

/// Stable cross-process identity of one physical or virtual audio device.
///
/// The value is an opaque CPAL `host:backend-id` string. It belongs to user
/// preferences and runtime selection, never to Project or Sequence authoring.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct RealtimeAudioOutputDeviceId(String);

impl RealtimeAudioOutputDeviceId {
    /// Validate one serialized CPAL device identity without requiring that the
    /// originating host or device be present on this machine.
    pub fn new(value: impl Into<String>) -> Result<Self, RealtimeAudioOutputDeviceIdError> {
        let value = value.into();
        if value.is_empty() {
            return Err(RealtimeAudioOutputDeviceIdError::Empty);
        }
        if value.len() > MAX_SERIALIZED_AUDIO_DEVICE_ID_BYTES {
            return Err(RealtimeAudioOutputDeviceIdError::TooLong);
        }
        let Some((host, device)) = value.split_once(':') else {
            return Err(RealtimeAudioOutputDeviceIdError::MissingHostSeparator);
        };
        if host.is_empty() || device.is_empty() {
            return Err(RealtimeAudioOutputDeviceIdError::EmptyComponent);
        }
        if value.chars().any(char::is_control) {
            return Err(RealtimeAudioOutputDeviceIdError::ControlCharacter);
        }
        Ok(Self(value))
    }

    /// Borrow the opaque serialized identity.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    fn from_cpal(value: cpal::DeviceId) -> Result<Self, RealtimeAudioOutputDeviceIdError> {
        Self::new(value.to_string())
    }

    fn to_cpal(&self) -> Result<cpal::DeviceId, cpal::Error> {
        cpal::DeviceId::from_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for RealtimeAudioOutputDeviceId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// Invalid serialized audio-device identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RealtimeAudioOutputDeviceIdError {
    /// The serialized value is empty.
    #[error("audio output device identity is empty")]
    Empty,
    /// The value exceeds the bounded preference payload.
    #[error("audio output device identity exceeds the supported length")]
    TooLong,
    /// The stable identity must contain CPAL's host separator.
    #[error("audio output device identity has no host separator")]
    MissingHostSeparator,
    /// Either the host or backend-specific identity is empty.
    #[error("audio output device identity contains an empty component")]
    EmptyComponent,
    /// Control characters are never valid preference payload.
    #[error("audio output device identity contains a control character")]
    ControlCharacter,
}

/// User/runtime intent for selecting a realtime output device.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum RealtimeAudioOutputDeviceSelection {
    /// Follow the operating system's current default output device.
    #[default]
    SystemDefault,
    /// Reopen only the exact stable device identity; never silently fall back.
    Specific {
        device_id: RealtimeAudioOutputDeviceId,
    },
    /// Follow the operating system's current default output device and require
    /// an exact-format WASAPI exclusive stream.
    SystemDefaultExclusive,
    /// Reopen only the exact stable device identity and require an exact-format
    /// WASAPI exclusive stream.
    SpecificExclusive {
        device_id: RealtimeAudioOutputDeviceId,
    },
    /// Prefer an exact-format exclusive stream on the current default device,
    /// falling back to shared mode only with structured evidence.
    SystemDefaultPreferExclusive,
    /// Prefer an exact-format exclusive stream on the selected device, falling
    /// back to shared mode only with structured evidence.
    SpecificPreferExclusive {
        device_id: RealtimeAudioOutputDeviceId,
    },
}

/// User/runtime policy for endpoint sharing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RealtimeAudioOutputAccessPolicy {
    /// Open through the operating-system audio engine.
    #[default]
    Shared,
    /// Try exact-format exclusive mode, then fall back to shared with evidence.
    PreferExclusive,
    /// Require exact-format exclusive mode and fail closed when unavailable.
    RequireExclusive,
}

/// Physical sharing contract selected by the realtime audio backend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RealtimeAudioOutputShareMode {
    /// The operating-system audio engine may mix and convert the stream.
    #[default]
    Shared,
    /// The application owns the endpoint and the device must accept the exact
    /// authored format without engine conversion.
    Exclusive,
}

impl RealtimeAudioOutputDeviceSelection {
    /// Requested endpoint sharing policy.
    pub const fn access_policy(&self) -> RealtimeAudioOutputAccessPolicy {
        match self {
            Self::SystemDefault | Self::Specific { .. } => RealtimeAudioOutputAccessPolicy::Shared,
            Self::SystemDefaultPreferExclusive | Self::SpecificPreferExclusive { .. } => {
                RealtimeAudioOutputAccessPolicy::PreferExclusive
            }
            Self::SystemDefaultExclusive | Self::SpecificExclusive { .. } => {
                RealtimeAudioOutputAccessPolicy::RequireExclusive
            }
        }
    }

    fn requested_device_id(&self) -> Option<&RealtimeAudioOutputDeviceId> {
        match self {
            Self::SystemDefault
            | Self::SystemDefaultExclusive
            | Self::SystemDefaultPreferExclusive => None,
            Self::Specific { device_id }
            | Self::SpecificExclusive { device_id }
            | Self::SpecificPreferExclusive { device_id } => Some(device_id),
        }
    }
}

/// One output device visible to the current default CPAL host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealtimeAudioOutputDeviceDescriptor {
    /// Stable selectable identity, absent only when the backend identity query failed.
    pub device_id: Option<RealtimeAudioOutputDeviceId>,
    /// User-facing backend description.
    pub display_name: String,
    /// Whether this exact device is the current system default.
    pub is_system_default: bool,
    /// Identity-query failure retained for an unselectable catalog row.
    pub device_id_error: Option<String>,
    /// Structured-description failure; `display_name` still contains CPAL's fallback text.
    pub description_error: Option<String>,
}

/// Immutable output-device catalog from one concrete CPAL host observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealtimeAudioOutputDeviceCatalog {
    /// CPAL host Adapter used for enumeration.
    pub host_name: String,
    /// Output-capable devices in backend enumeration order.
    pub devices: Vec<RealtimeAudioOutputDeviceDescriptor>,
}

/// Failure to enumerate the current host's output-device catalog.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("realtime audio output discovery failed on {host_name}: {detail}")]
pub struct RealtimeAudioOutputDiscoveryFailure {
    /// CPAL host Adapter used for this attempt.
    pub host_name: String,
    /// Backend failure detail.
    pub detail: String,
}

/// Scalar sample representation selected for one concrete output stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RealtimeAudioSampleFormat {
    /// Signed 8-bit integer PCM.
    I8,
    /// Signed 16-bit integer PCM.
    I16,
    /// Signed 24-bit integer PCM (packed or in a wider native container).
    I24,
    /// Signed 32-bit integer PCM.
    I32,
    /// Signed 64-bit integer PCM.
    I64,
    /// Unsigned 8-bit integer PCM.
    U8,
    /// Unsigned 16-bit integer PCM.
    U16,
    /// Unsigned 32-bit integer PCM.
    U32,
    /// Unsigned 64-bit integer PCM.
    U64,
    /// 32-bit floating-point PCM.
    F32,
    /// 64-bit floating-point PCM.
    F64,
}

impl RealtimeAudioSampleFormat {
    fn from_cpal(value: cpal::SampleFormat) -> Option<Self> {
        match value {
            cpal::SampleFormat::I8 => Some(Self::I8),
            cpal::SampleFormat::I16 => Some(Self::I16),
            cpal::SampleFormat::I32 => Some(Self::I32),
            cpal::SampleFormat::I64 => Some(Self::I64),
            cpal::SampleFormat::U8 => Some(Self::U8),
            cpal::SampleFormat::U16 => Some(Self::U16),
            cpal::SampleFormat::U32 => Some(Self::U32),
            cpal::SampleFormat::U64 => Some(Self::U64),
            cpal::SampleFormat::F32 => Some(Self::F32),
            cpal::SampleFormat::F64 => Some(Self::F64),
            _ => None,
        }
    }

    const fn preference(self) -> u8 {
        match self {
            Self::F32 => 0,
            Self::F64 => 1,
            Self::I32 => 2,
            Self::I24 => 3,
            Self::I16 => 4,
            Self::I64 => 5,
            Self::U32 => 6,
            Self::U16 => 7,
            Self::U64 => 8,
            Self::I8 => 9,
            Self::U8 => 10,
        }
    }
}

/// Proof that gives one physical channel extent its exact signal semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RealtimeAudioChannelSemantics {
    /// A one-channel device uses Mondrian's versioned layout-independent Mono convention.
    MonoConvention,
    /// A two-channel device uses Mondrian's versioned front-left/front-right convention.
    StereoConvention,
    /// The target is explicitly ordinal and claims no speaker positions.
    OrdinalDiscrete,
    /// Windows WASAPI initialized the stream with the exact mask derived from
    /// the contract's named [`AudioChannelLayout`].
    WindowsWasapiSpeakerMask,
    /// ALSA verified the named positions on the configured playback stream.
    LinuxAlsaSpeakerMap,
    /// The selected AUHAL confirmed a destination-to-source map for its named outputs.
    MacCoreAudioSpeakerMap,
}

/// Buffer extent advertised by the selected CPAL configuration range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RealtimeAudioSupportedBufferSize {
    /// The backend cannot expose a supported range before stream creation.
    Unknown,
    /// Inclusive frame-count range advertised by the backend.
    Range { min_frames: u32, max_frames: u32 },
}

/// Counts proving how one selected candidate was narrowed from device evidence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct RealtimeAudioCandidateCounts {
    /// All output configuration ranges returned by the device.
    pub enumerated: u32,
    /// Ranges with the exact requested channel count.
    pub matching_channels: u32,
    /// Channel-compatible ranges containing the selected device rate
    /// (the requested rate when negotiation fails).
    pub matching_sample_rate: u32,
    /// Rate-compatible ranges whose scalar format Mondrian can execute.
    pub executable: u32,
}

/// Immutable Program-facing output contract selected before stream creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RealtimeAudioOutputContract {
    /// Exact Program sample rate accepted at the enqueue boundary.
    pub sample_rate: u32,
    /// Exact semantic target layout. Channel count is derived from this value.
    pub channel_layout: AudioChannelLayout,
    /// Concrete callback scalar representation.
    pub sample_format: RealtimeAudioSampleFormat,
    /// Proof used to interpret the selected physical stream's channels.
    pub channel_semantics: RealtimeAudioChannelSemantics,
    /// Supported buffer range behind the selected stream.
    pub supported_buffer_size: RealtimeAudioSupportedBufferSize,
    /// Candidate narrowing evidence from the same device enumeration.
    pub candidates: RealtimeAudioCandidateCounts,
}

impl RealtimeAudioOutputContract {
    /// Exact interleaved channel extent derived from the semantic layout.
    pub const fn channels(self) -> u8 {
        self.channel_layout.channel_count_u8()
    }
}

/// Low-frequency identity and configuration evidence for one selected device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealtimeAudioOutputDeviceEvidence {
    /// CPAL host Adapter selected on this platform.
    pub host_name: String,
    /// Stable identity used to reopen this exact device.
    pub device_id: RealtimeAudioOutputDeviceId,
    /// Selection intent resolved by this open attempt.
    pub selection: RealtimeAudioOutputDeviceSelection,
    /// Policy that governed exclusive negotiation and fallback.
    pub access_policy: RealtimeAudioOutputAccessPolicy,
    /// Sharing contract actually opened by the backend.
    pub share_mode: RealtimeAudioOutputShareMode,
    /// Exact reason preferred-exclusive negotiation fell back to shared mode.
    pub exclusive_fallback_reason: Option<String>,
    /// Scalar container width of the physical endpoint stream format.
    pub stream_container_bits: Option<u16>,
    /// Valid signal bits within the physical endpoint stream container.
    pub stream_valid_bits: Option<u16>,
    /// Physical endpoint sample rate. This differs from the application-facing
    /// contract only when a backend performs an explicit output-rate conversion.
    pub stream_sample_rate: u32,
    /// Negotiated endpoint buffer size in sample frames.
    pub buffer_frames: Option<u32>,
    /// Negotiated endpoint period in 100-nanosecond units.
    pub period_100ns: Option<i64>,
    /// Whether the selected device was the system default at open time.
    pub was_system_default: bool,
    /// Human-readable device name, when the backend could provide it.
    pub device_name: Option<String>,
    /// Name-query failure retained without blocking otherwise valid playback.
    pub device_name_error: Option<String>,
    /// Program-facing contract paired with the selected physical stream facts above.
    pub contract: RealtimeAudioOutputContract,
}

/// Stable rejection taxonomy for default-device open and negotiation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RealtimeAudioOutputOpenFailureCode {
    /// The selected host currently exposes no default output device.
    NoDefaultDevice,
    /// The requested stable identity is malformed or belongs to another unavailable host.
    InvalidDeviceId,
    /// A specific device identity is well formed but not currently available.
    RequestedDeviceUnavailable,
    /// The selected device could not provide the stable identity required for safe reopen.
    DeviceIdentityUnavailable,
    /// The backend could not enumerate supported output configurations.
    ConfigurationEnumerationFailed,
    /// Channel count alone cannot prove the requested semantic layout.
    ChannelSemanticsUnproven,
    /// No configuration exposes the requested channel extent.
    ChannelCountUnsupported,
    /// No channel-compatible configuration contains the requested rate.
    SampleRateUnsupported,
    /// No exact channel/rate candidate uses an executable scalar format.
    SampleFormatUnsupported,
    /// The bounded realtime PCM queue extent cannot be represented.
    QueueCapacityOverflow,
    /// Every non-zero physical stream-generation identity was issued.
    StreamGenerationExhausted,
    /// The backend rejected creation of the selected stream contract.
    StreamBuildFailed,
    /// The backend created but could not start the selected stream.
    StreamStartFailed,
}

/// Structured failure for one concrete default-output open attempt.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("realtime audio output open failed ({code:?}): {detail}")]
pub struct RealtimeAudioOutputOpenFailure {
    /// Stable machine-readable rejection code.
    pub code: RealtimeAudioOutputOpenFailureCode,
    /// Exact requested sample rate.
    pub requested_sample_rate: u32,
    /// Exact requested semantic target layout.
    pub requested_layout: AudioChannelLayout,
    /// Candidate counts available when failure occurred.
    pub candidates: RealtimeAudioCandidateCounts,
    /// Selected contract when discovery succeeded but stream creation failed.
    pub selected_contract: Option<RealtimeAudioOutputContract>,
    /// Human-readable backend or policy detail.
    pub detail: String,
}

impl RealtimeAudioOutputOpenFailure {
    pub(crate) fn before_selection(
        code: RealtimeAudioOutputOpenFailureCode,
        sample_rate: u32,
        channel_layout: AudioChannelLayout,
        candidates: RealtimeAudioCandidateCounts,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            code,
            requested_sample_rate: sample_rate,
            requested_layout: channel_layout,
            candidates,
            selected_contract: None,
            detail: detail.into(),
        }
    }

    pub(crate) fn after_selection(
        code: RealtimeAudioOutputOpenFailureCode,
        contract: RealtimeAudioOutputContract,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            code,
            requested_sample_rate: contract.sample_rate,
            requested_layout: contract.channel_layout,
            candidates: contract.candidates,
            selected_contract: Some(contract),
            detail: detail.into(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct AudioOutputCandidate {
    index: usize,
    channels: u16,
    min_sample_rate: u32,
    max_sample_rate: u32,
    sample_format: Option<RealtimeAudioSampleFormat>,
    supported_buffer_size: RealtimeAudioSupportedBufferSize,
}

#[derive(Debug)]
struct SelectedAudioOutputCandidate {
    index: usize,
    contract: RealtimeAudioOutputContract,
}

pub(crate) enum PreparedRealtimeAudioOutputBackend {
    Cpal {
        device: cpal::Device,
        config: cpal::StreamConfig,
        sample_format: cpal::SampleFormat,
    },
    #[cfg(target_os = "linux")]
    LinuxAlsaNamed { pcm_name: String },
    #[cfg(target_os = "macos")]
    MacCoreAudioNamed { uid: String },
    #[cfg(target_os = "windows")]
    WindowsWasapiNamed {
        endpoint_id: String,
        channel_mask: u32,
        access_policy: RealtimeAudioOutputAccessPolicy,
    },
}

pub(crate) struct PreparedRealtimeAudioOutputDevice {
    pub(crate) backend: PreparedRealtimeAudioOutputBackend,
    pub(crate) evidence: RealtimeAudioOutputDeviceEvidence,
}

/// Enumerate output-capable devices on the current default host.
///
/// This may call platform audio APIs and should run on a domain-owned worker,
/// never inside the realtime callback or UI event handler.
pub fn discover_realtime_audio_output_devices(
) -> Result<RealtimeAudioOutputDeviceCatalog, RealtimeAudioOutputDiscoveryFailure> {
    let host = cpal::default_host();
    let host_name = host.id().name().to_owned();
    let default = host.default_output_device();
    let devices = host
        .output_devices()
        .map_err(|error| RealtimeAudioOutputDiscoveryFailure {
            host_name: host_name.clone(),
            detail: error.to_string(),
        })?
        .map(|device| {
            let is_system_default = default.as_ref().is_some_and(|default| default == &device);
            let fallback_name = device.to_string();
            let (display_name, description_error) = match device.description() {
                Ok(description) => (description.name().to_owned(), None),
                Err(error) => (fallback_name, Some(error.to_string())),
            };
            let (device_id, device_id_error) = match device.id() {
                Ok(device_id) => match RealtimeAudioOutputDeviceId::from_cpal(device_id) {
                    Ok(device_id) => (Some(device_id), None),
                    Err(error) => (None, Some(error.to_string())),
                },
                Err(error) => (None, Some(error.to_string())),
            };
            RealtimeAudioOutputDeviceDescriptor {
                device_id,
                display_name,
                is_system_default,
                device_id_error,
                description_error,
            }
        })
        .collect();
    Ok(RealtimeAudioOutputDeviceCatalog { host_name, devices })
}

pub(crate) fn current_default_realtime_audio_output_device_id(
) -> Result<Option<RealtimeAudioOutputDeviceId>, String> {
    let host = cpal::default_host();
    let Some(device) = host.default_output_device() else {
        return Ok(None);
    };
    let id = device.id().map_err(|error| error.to_string())?;
    RealtimeAudioOutputDeviceId::from_cpal(id)
        .map(Some)
        .map_err(|error| error.to_string())
}

pub(crate) fn prepare_realtime_audio_output(
    selection: &RealtimeAudioOutputDeviceSelection,
    sample_rate: u32,
    channel_layout: AudioChannelLayout,
) -> Result<PreparedRealtimeAudioOutputDevice, RealtimeAudioOutputOpenFailure> {
    let host = cpal::default_host();
    let host_name = host.id().name().to_owned();
    let default = host.default_output_device();
    let device = match selection.requested_device_id() {
        None => default.clone().ok_or_else(|| {
            RealtimeAudioOutputOpenFailure::before_selection(
                RealtimeAudioOutputOpenFailureCode::NoDefaultDevice,
                sample_rate,
                channel_layout,
                RealtimeAudioCandidateCounts::default(),
                "the selected CPAL host reported no default output device",
            )
        })?,
        Some(device_id) => {
            let parsed = device_id.to_cpal().map_err(|error| {
                RealtimeAudioOutputOpenFailure::before_selection(
                    RealtimeAudioOutputOpenFailureCode::InvalidDeviceId,
                    sample_rate,
                    channel_layout,
                    RealtimeAudioCandidateCounts::default(),
                    error.to_string(),
                )
            })?;
            // A host can return a default endpoint that it omits from the
            // enumerated list used for ID lookup. Only the exact same host
            // and device ID can satisfy a pinned selection in that case.
            host.device_by_id(&parsed)
                .or_else(|| {
                    default
                        .as_ref()
                        .filter(|device| device.id().is_ok_and(|id| id == parsed))
                        .cloned()
                })
                .ok_or_else(|| {
                    RealtimeAudioOutputOpenFailure::before_selection(
                        RealtimeAudioOutputOpenFailureCode::RequestedDeviceUnavailable,
                        sample_rate,
                        channel_layout,
                        RealtimeAudioCandidateCounts::default(),
                        format!(
                            "requested audio output device {} is unavailable",
                            device_id.as_str()
                        ),
                    )
                })?
        }
    };
    let was_system_default = default.as_ref().is_some_and(|default| default == &device);
    let cpal_device_id = device.id().map_err(|error| {
        RealtimeAudioOutputOpenFailure::before_selection(
            RealtimeAudioOutputOpenFailureCode::DeviceIdentityUnavailable,
            sample_rate,
            channel_layout,
            RealtimeAudioCandidateCounts::default(),
            error.to_string(),
        )
    })?;
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    let backend_device_id = cpal_device_id.id().to_owned();
    let device_id = RealtimeAudioOutputDeviceId::from_cpal(cpal_device_id).map_err(|error| {
        RealtimeAudioOutputOpenFailure::before_selection(
            RealtimeAudioOutputOpenFailureCode::DeviceIdentityUnavailable,
            sample_rate,
            channel_layout,
            RealtimeAudioCandidateCounts::default(),
            error.to_string(),
        )
    })?;
    let (device_name, device_name_error) = match device.description() {
        Ok(description) => (Some(description.name().to_owned()), None),
        Err(error) => (None, Some(error.to_string())),
    };
    let ranges = device.supported_output_configs().map_err(|error| {
        RealtimeAudioOutputOpenFailure::before_selection(
            RealtimeAudioOutputOpenFailureCode::ConfigurationEnumerationFailed,
            sample_rate,
            channel_layout,
            RealtimeAudioCandidateCounts::default(),
            error.to_string(),
        )
    })?;
    let ranges = ranges.collect::<Vec<_>>();
    let candidates = ranges
        .iter()
        .enumerate()
        .map(|(index, range)| AudioOutputCandidate {
            index,
            channels: range.channels(),
            min_sample_rate: range.min_sample_rate(),
            max_sample_rate: range.max_sample_rate(),
            sample_format: RealtimeAudioSampleFormat::from_cpal(range.sample_format()),
            supported_buffer_size: supported_buffer_size(*range.buffer_size()),
        })
        .collect::<Vec<_>>();
    let channel_semantics =
        prove_channel_semantics(channel_layout, host.id()).map_err(|detail| {
            RealtimeAudioOutputOpenFailure::before_selection(
                RealtimeAudioOutputOpenFailureCode::ChannelSemanticsUnproven,
                sample_rate,
                channel_layout,
                RealtimeAudioCandidateCounts::default(),
                detail,
            )
        })?;
    let negotiate =
        || negotiate_output_rate(sample_rate, channel_layout, channel_semantics, &candidates);
    #[cfg(not(target_os = "macos"))]
    let (selected, stream_rate) = negotiate()?;
    #[cfg(target_os = "macos")]
    let (selected, stream_rate) = if channel_semantics
        == RealtimeAudioChannelSemantics::MacCoreAudioSpeakerMap
    {
        // Keep the device at its current rate. The Program converter owns resampling.
        let failure = |code, detail| {
            RealtimeAudioOutputOpenFailure::before_selection(
                code,
                sample_rate,
                channel_layout,
                RealtimeAudioCandidateCounts::default(),
                detail,
            )
        };
        let rate = device
            .default_output_config()
            .map_err(|error| {
                failure(
                    RealtimeAudioOutputOpenFailureCode::ConfigurationEnumerationFailed,
                    error.to_string(),
                )
            })?
            .sample_rate();
        if rate != sample_rate
            && (!(8_000..=192_000).contains(&rate) || !(8_000..=192_000).contains(&sample_rate))
        {
            return Err(failure(
                RealtimeAudioOutputOpenFailureCode::SampleRateUnsupported,
                format!("unsupported CoreAudio output conversion {sample_rate} → {rate} Hz"),
            ));
        }
        let mut selected =
            select_audio_output_candidate(rate, channel_layout, channel_semantics, &candidates)?;
        selected.contract.sample_rate = sample_rate;
        (selected, rate)
    } else {
        negotiate()?
    };
    let range = ranges.get(selected.index).ok_or_else(|| {
        RealtimeAudioOutputOpenFailure::before_selection(
            RealtimeAudioOutputOpenFailureCode::ConfigurationEnumerationFailed,
            sample_rate,
            channel_layout,
            selected.contract.candidates,
            "selected CPAL output candidate disappeared before stream configuration",
        )
    })?;
    let supported = range.try_with_sample_rate(stream_rate).ok_or_else(|| {
        RealtimeAudioOutputOpenFailure::before_selection(
            RealtimeAudioOutputOpenFailureCode::SampleRateUnsupported,
            sample_rate,
            channel_layout,
            selected.contract.candidates,
            "selected CPAL range no longer contains the negotiated stream rate",
        )
    })?;
    #[cfg(target_os = "macos")]
    let mut config = supported.config();
    #[cfg(not(target_os = "macos"))]
    let config = supported.config();
    #[cfg(target_os = "macos")]
    let fixed_buffer_frames = preferred_macos_buffer_frames(stream_rate, *range.buffer_size());
    #[cfg(target_os = "macos")]
    if let Some(frames) = fixed_buffer_frames {
        config.buffer_size = cpal::BufferSize::Fixed(frames);
    }
    #[cfg(not(target_os = "macos"))]
    let fixed_buffer_frames = None;
    let backend = match channel_semantics {
        #[cfg(target_os = "macos")]
        RealtimeAudioChannelSemantics::MacCoreAudioSpeakerMap => {
            PreparedRealtimeAudioOutputBackend::MacCoreAudioNamed { uid: backend_device_id }
        }
        #[cfg(target_os = "linux")]
        RealtimeAudioChannelSemantics::LinuxAlsaSpeakerMap => {
            PreparedRealtimeAudioOutputBackend::LinuxAlsaNamed { pcm_name: backend_device_id }
        }
        #[cfg(target_os = "windows")]
        RealtimeAudioChannelSemantics::WindowsWasapiSpeakerMask => {
            let channel_mask = windows_speaker_mask(channel_layout).ok_or_else(|| {
                RealtimeAudioOutputOpenFailure::before_selection(
                    RealtimeAudioOutputOpenFailureCode::ChannelSemanticsUnproven,
                    sample_rate,
                    channel_layout,
                    selected.contract.candidates,
                    "the proven Windows speaker mask disappeared before stream preparation",
                )
            })?;
            PreparedRealtimeAudioOutputBackend::WindowsWasapiNamed {
                endpoint_id: backend_device_id,
                channel_mask,
                access_policy: selection.access_policy(),
            }
        }
        _ => PreparedRealtimeAudioOutputBackend::Cpal {
            device,
            config,
            sample_format: supported.sample_format(),
        },
    };
    let exclusive_backend_available = match &backend {
        #[cfg(target_os = "windows")]
        PreparedRealtimeAudioOutputBackend::WindowsWasapiNamed { .. } => true,
        _ => false,
    };
    let exclusive_fallback_reason = if exclusive_backend_available {
        None
    } else {
        match selection.access_policy() {
            RealtimeAudioOutputAccessPolicy::Shared => None,
            RealtimeAudioOutputAccessPolicy::PreferExclusive => Some(
                "exclusive output is unavailable for this platform/channel-semantics backend"
                    .to_owned(),
            ),
            RealtimeAudioOutputAccessPolicy::RequireExclusive => {
                return Err(RealtimeAudioOutputOpenFailure::after_selection(
                    RealtimeAudioOutputOpenFailureCode::StreamBuildFailed,
                    selected.contract,
                    "exclusive output is unavailable for this platform/channel-semantics backend",
                ));
            }
        }
    };
    Ok(PreparedRealtimeAudioOutputDevice {
        backend,
        evidence: RealtimeAudioOutputDeviceEvidence {
            host_name,
            device_id,
            selection: selection.clone(),
            access_policy: selection.access_policy(),
            share_mode: RealtimeAudioOutputShareMode::Shared,
            exclusive_fallback_reason,
            stream_container_bits: None,
            stream_valid_bits: None,
            stream_sample_rate: stream_rate,
            buffer_frames: fixed_buffer_frames,
            period_100ns: None,
            was_system_default,
            device_name,
            device_name_error,
            contract: selected.contract,
        },
    })
}

pub(crate) fn output_sample_rate_candidates(requested: u32) -> Vec<u32> {
    const STANDARD_RATES: [u32; 11] = [
        8_000, 11_025, 16_000, 22_050, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000,
    ];
    let mut rates = STANDARD_RATES.to_vec();
    if !rates.contains(&requested) {
        rates.push(requested);
    }
    rates.sort_unstable_by_key(|rate| (rate.abs_diff(requested), *rate));
    rates
}

// Conversion is owned by the output queue producer. Never retime the graph,
// negotiate a different layout, or select a different endpoint to make it fit.
fn negotiate_output_rate(
    program_rate: u32,
    layout: AudioChannelLayout,
    semantics: RealtimeAudioChannelSemantics,
    candidates: &[AudioOutputCandidate],
) -> Result<(SelectedAudioOutputCandidate, u32), RealtimeAudioOutputOpenFailure> {
    let select = |rate| select_audio_output_candidate(rate, layout, semantics, candidates);
    let rejection = match select(program_rate) {
        Ok(selected) => return Ok((selected, program_rate)),
        Err(error) => error,
    };
    if rejection.code != RealtimeAudioOutputOpenFailureCode::SampleRateUnsupported
        || !(8_000..=192_000).contains(&program_rate)
    {
        return Err(rejection);
    }
    // Use the same nearest-first rates as exclusive WASAPI. Preserve the
    // original refusal if no executable range exists for this channel map.
    for rate in output_sample_rate_candidates(program_rate).into_iter().skip(1) {
        if let Ok(mut selected) = select(rate) {
            selected.contract.sample_rate = program_rate;
            return Ok((selected, rate));
        }
    }
    Err(rejection)
}

fn select_audio_output_candidate(
    sample_rate: u32,
    channel_layout: AudioChannelLayout,
    channel_semantics: RealtimeAudioChannelSemantics,
    candidates: &[AudioOutputCandidate],
) -> Result<SelectedAudioOutputCandidate, RealtimeAudioOutputOpenFailure> {
    let mut counts = RealtimeAudioCandidateCounts {
        enumerated: bounded_count(candidates.len()),
        ..RealtimeAudioCandidateCounts::default()
    };
    let requested_channels = u16::from(channel_layout.channel_count_u8());
    let mut executable = Vec::new();
    for candidate in candidates {
        if candidate.channels != requested_channels {
            continue;
        }
        counts.matching_channels = counts.matching_channels.saturating_add(1);
        if sample_rate < candidate.min_sample_rate || sample_rate > candidate.max_sample_rate {
            continue;
        }
        counts.matching_sample_rate = counts.matching_sample_rate.saturating_add(1);
        let Some(sample_format) = candidate.sample_format else {
            continue;
        };
        if matches!(
            channel_semantics,
            RealtimeAudioChannelSemantics::WindowsWasapiSpeakerMask
                | RealtimeAudioChannelSemantics::MacCoreAudioSpeakerMap
        ) && sample_format != RealtimeAudioSampleFormat::F32
        {
            continue;
        }
        counts.executable = counts.executable.saturating_add(1);
        executable.push((*candidate, sample_format));
    }
    if counts.matching_channels == 0 {
        return Err(RealtimeAudioOutputOpenFailure::before_selection(
            RealtimeAudioOutputOpenFailureCode::ChannelCountUnsupported,
            sample_rate,
            channel_layout,
            counts,
            format!("device exposes no {requested_channels}-channel output configuration"),
        ));
    }
    if counts.matching_sample_rate == 0 {
        return Err(RealtimeAudioOutputOpenFailure::before_selection(
            RealtimeAudioOutputOpenFailureCode::SampleRateUnsupported,
            sample_rate,
            channel_layout,
            counts,
            format!("no {requested_channels}-channel range contains {sample_rate} Hz"),
        ));
    }
    let Some((candidate, sample_format)) = executable
        .into_iter()
        .min_by_key(|(candidate, format)| (format.preference(), candidate.index))
    else {
        return Err(RealtimeAudioOutputOpenFailure::before_selection(
            RealtimeAudioOutputOpenFailureCode::SampleFormatUnsupported,
            sample_rate,
            channel_layout,
            counts,
            "all exact channel/rate candidates use unsupported scalar sample formats",
        ));
    };
    Ok(SelectedAudioOutputCandidate {
        index: candidate.index,
        contract: RealtimeAudioOutputContract {
            sample_rate,
            channel_layout,
            sample_format,
            channel_semantics,
            supported_buffer_size: candidate.supported_buffer_size,
            candidates: counts,
        },
    })
}

fn prove_channel_semantics(
    channel_layout: AudioChannelLayout,
    host_id: cpal::HostId,
) -> Result<RealtimeAudioChannelSemantics, &'static str> {
    match channel_layout {
        AudioChannelLayout::Mono => Ok(RealtimeAudioChannelSemantics::MonoConvention),
        AudioChannelLayout::Stereo => {
            #[cfg(target_os = "windows")]
            if host_id == cpal::HostId::Wasapi {
                return Ok(RealtimeAudioChannelSemantics::WindowsWasapiSpeakerMask);
            }
            Ok(RealtimeAudioChannelSemantics::StereoConvention)
        }
        AudioChannelLayout::Discrete(_) => Ok(RealtimeAudioChannelSemantics::OrdinalDiscrete),
        AudioChannelLayout::Speakers(_) => named_speaker_semantics(channel_layout, host_id),
    }
}

#[cfg(target_os = "windows")]
fn named_speaker_semantics(
    channel_layout: AudioChannelLayout,
    host_id: cpal::HostId,
) -> Result<RealtimeAudioChannelSemantics, &'static str> {
    if host_id != cpal::HostId::Wasapi {
        return Err("named speaker output requires the Windows WASAPI Adapter");
    }
    if windows_speaker_mask(channel_layout).is_none() {
        return Err(
            "the named layout contains positions that WAVEFORMATEXTENSIBLE cannot represent",
        );
    }
    Ok(RealtimeAudioChannelSemantics::WindowsWasapiSpeakerMask)
}

#[cfg(target_os = "linux")]
fn named_speaker_semantics(
    _channel_layout: AudioChannelLayout,
    host_id: cpal::HostId,
) -> Result<RealtimeAudioChannelSemantics, &'static str> {
    if host_id != cpal::HostId::Alsa {
        return Err("named speaker output requires the Linux ALSA Adapter");
    }
    Ok(RealtimeAudioChannelSemantics::LinuxAlsaSpeakerMap)
}

#[cfg(target_os = "macos")]
fn named_speaker_semantics(
    _channel_layout: AudioChannelLayout,
    host_id: cpal::HostId,
) -> Result<RealtimeAudioChannelSemantics, &'static str> {
    if host_id != cpal::HostId::CoreAudio {
        return Err("named speaker output requires a CoreAudio endpoint");
    }
    Ok(RealtimeAudioChannelSemantics::MacCoreAudioSpeakerMap)
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn named_speaker_semantics(
    _channel_layout: AudioChannelLayout,
    _host_id: cpal::HostId,
) -> Result<RealtimeAudioChannelSemantics, &'static str> {
    Err(
        "CPAL reports only channel count; this named speaker layout needs a platform Adapter that proves channel positions",
    )
}

#[cfg(target_os = "windows")]
fn windows_speaker_mask(channel_layout: AudioChannelLayout) -> Option<u32> {
    let speakers = channel_layout.speaker_set()?;
    speakers.positions().try_fold(0_u32, |mask, position| {
        windows_speaker_position_bit(position).map(|bit| mask | bit)
    })
}

#[cfg(target_os = "windows")]
const fn windows_speaker_position_bit(position: AudioChannelPosition) -> Option<u32> {
    match position {
        AudioChannelPosition::FrontLeft => Some(1 << 0),
        AudioChannelPosition::FrontRight => Some(1 << 1),
        AudioChannelPosition::FrontCenter => Some(1 << 2),
        AudioChannelPosition::LowFrequencyEffects => Some(1 << 3),
        AudioChannelPosition::BackLeft => Some(1 << 4),
        AudioChannelPosition::BackRight => Some(1 << 5),
        AudioChannelPosition::FrontLeftOfCenter => Some(1 << 6),
        AudioChannelPosition::FrontRightOfCenter => Some(1 << 7),
        AudioChannelPosition::BackCenter => Some(1 << 8),
        AudioChannelPosition::SideLeft => Some(1 << 9),
        AudioChannelPosition::SideRight => Some(1 << 10),
        AudioChannelPosition::TopCenter => Some(1 << 11),
        AudioChannelPosition::TopFrontLeft => Some(1 << 12),
        AudioChannelPosition::TopFrontCenter => Some(1 << 13),
        AudioChannelPosition::TopFrontRight => Some(1 << 14),
        AudioChannelPosition::TopBackLeft => Some(1 << 15),
        AudioChannelPosition::TopBackCenter => Some(1 << 16),
        AudioChannelPosition::TopBackRight => Some(1 << 17),
        AudioChannelPosition::Mono
        | AudioChannelPosition::WideLeft
        | AudioChannelPosition::WideRight
        | AudioChannelPosition::TopSideLeft
        | AudioChannelPosition::TopSideRight
        | AudioChannelPosition::LowFrequencyEffects2 => None,
    }
}

const fn supported_buffer_size(
    value: cpal::SupportedBufferSize,
) -> RealtimeAudioSupportedBufferSize {
    match value {
        cpal::SupportedBufferSize::Unknown => RealtimeAudioSupportedBufferSize::Unknown,
        cpal::SupportedBufferSize::Range { min, max } => {
            RealtimeAudioSupportedBufferSize::Range { min_frames: min, max_frames: max }
        }
    }
}

#[cfg(target_os = "macos")]
fn preferred_macos_buffer_frames(
    sample_rate: u32,
    value: cpal::SupportedBufferSize,
) -> Option<u32> {
    // A 256-frame callback bounds the conservative callback-span contribution
    // to 5.33 ms at the qualified 48 kHz rate. Other rates keep the device
    // default until their physical callback behavior has been measured.
    const FRAMES: u32 = 256;
    if sample_rate != 48_000 {
        return None;
    }
    match value {
        cpal::SupportedBufferSize::Range { min, max } if min <= FRAMES && FRAMES <= max => {
            Some(FRAMES)
        }
        _ => None,
    }
}

fn bounded_count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_callback_period_is_requested_only_within_device_range() {
        assert_eq!(
            preferred_macos_buffer_frames(
                48_000,
                cpal::SupportedBufferSize::Range { min: 15, max: 4096 }
            ),
            Some(256)
        );
        assert_eq!(
            preferred_macos_buffer_frames(
                48_000,
                cpal::SupportedBufferSize::Range { min: 512, max: 4096 }
            ),
            None
        );
        assert_eq!(
            preferred_macos_buffer_frames(48_000, cpal::SupportedBufferSize::Unknown),
            None
        );
        assert_eq!(
            preferred_macos_buffer_frames(
                96_000,
                cpal::SupportedBufferSize::Range { min: 15, max: 4096 }
            ),
            None
        );
    }

    #[test]
    #[ignore = "requires an unlisted default output supporting 48 kHz stereo"]
    fn unlisted_default_reopens_only_by_its_exact_id() {
        use RealtimeAudioOutputDeviceSelection::{Specific, SystemDefault};
        let prepare = |selection| {
            prepare_realtime_audio_output(&selection, 48_000, AudioChannelLayout::Stereo)
        };
        let id = prepare(SystemDefault).unwrap().evidence.device_id;
        let parsed = id.to_cpal().unwrap();
        assert!(cpal::default_host().device_by_id(&parsed).is_none());
        let selection = Specific { device_id: id.clone() };
        let pinned = prepare(selection.clone()).unwrap().evidence;
        assert_eq!(pinned.device_id, id);
        assert_eq!(pinned.selection, selection);
        let missing = cpal::DeviceId::new(parsed.host(), "mondrian-missing-output");
        let failure = prepare(Specific {
            device_id: RealtimeAudioOutputDeviceId::from_cpal(missing).unwrap(),
        })
        .err()
        .expect("a missing endpoint must not bind to the default");
        assert_eq!(
            failure.code,
            RealtimeAudioOutputOpenFailureCode::RequestedDeviceUnavailable
        );
    }

    #[test]
    fn stable_device_identity_roundtrips_without_requiring_local_hardware() {
        let id = RealtimeAudioOutputDeviceId::new("wasapi:{device-guid}")
            .expect("well-formed opaque identity");
        let encoded = serde_json::to_string(&id).expect("serialize identity");
        let decoded: RealtimeAudioOutputDeviceId =
            serde_json::from_str(&encoded).expect("deserialize identity");
        assert_eq!(decoded, id);
        assert_eq!(decoded.as_str(), "wasapi:{device-guid}");
    }

    #[test]
    fn device_identity_rejects_ambiguous_or_unbounded_preference_payloads() {
        assert_eq!(
            RealtimeAudioOutputDeviceId::new("device-without-host").expect_err("missing host"),
            RealtimeAudioOutputDeviceIdError::MissingHostSeparator
        );
        assert_eq!(
            RealtimeAudioOutputDeviceId::new("wasapi:").expect_err("missing backend id"),
            RealtimeAudioOutputDeviceIdError::EmptyComponent
        );
        assert_eq!(
            RealtimeAudioOutputDeviceId::new("wasapi:device\nname").expect_err("control character"),
            RealtimeAudioOutputDeviceIdError::ControlCharacter
        );
    }

    #[test]
    fn device_selection_serialization_preserves_default_and_specific_intent() {
        let device_id =
            RealtimeAudioOutputDeviceId::new("coreaudio:42").expect("specific identity");
        let selections = [
            RealtimeAudioOutputDeviceSelection::SystemDefault,
            RealtimeAudioOutputDeviceSelection::Specific { device_id: device_id.clone() },
            RealtimeAudioOutputDeviceSelection::SystemDefaultPreferExclusive,
            RealtimeAudioOutputDeviceSelection::SpecificPreferExclusive {
                device_id: device_id.clone(),
            },
            RealtimeAudioOutputDeviceSelection::SystemDefaultExclusive,
            RealtimeAudioOutputDeviceSelection::SpecificExclusive { device_id },
        ];
        for selection in selections {
            let encoded = serde_json::to_vec(&selection).expect("serialize selection");
            let decoded: RealtimeAudioOutputDeviceSelection =
                serde_json::from_slice(&encoded).expect("deserialize selection");
            assert_eq!(decoded, selection);
        }
    }

    fn candidate(
        index: usize,
        channels: u16,
        min_sample_rate: u32,
        max_sample_rate: u32,
        sample_format: Option<RealtimeAudioSampleFormat>,
    ) -> AudioOutputCandidate {
        AudioOutputCandidate {
            index,
            channels,
            min_sample_rate,
            max_sample_rate,
            sample_format,
            supported_buffer_size: RealtimeAudioSupportedBufferSize::Range {
                min_frames: 64,
                max_frames: 2_048,
            },
        }
    }

    #[test]
    fn exact_candidate_selection_prefers_float_and_retains_narrowing_evidence() {
        let candidates = [
            candidate(0, 2, 44_100, 48_000, Some(RealtimeAudioSampleFormat::I16)),
            candidate(1, 1, 48_000, 48_000, Some(RealtimeAudioSampleFormat::F32)),
            candidate(2, 2, 48_000, 96_000, Some(RealtimeAudioSampleFormat::F32)),
        ];
        let selected = select_audio_output_candidate(
            48_000,
            AudioChannelLayout::Stereo,
            RealtimeAudioChannelSemantics::StereoConvention,
            &candidates,
        )
        .expect("exact stereo candidate");
        assert_eq!(selected.index, 2);
        assert_eq!(
            selected.contract.sample_format,
            RealtimeAudioSampleFormat::F32
        );
        assert_eq!(
            selected.contract.candidates,
            RealtimeAudioCandidateCounts {
                enumerated: 3,
                matching_channels: 2,
                matching_sample_rate: 2,
                executable: 2,
            }
        );
    }

    #[test]
    fn output_rate_negotiation_preserves_program_time_and_layout() {
        use RealtimeAudioSampleFormat::{F32, I16};
        let candidates = [
            candidate(0, 2, 96_000, 96_000, Some(F32)),
            candidate(1, 1, 48_000, 48_000, Some(F32)),
            candidate(2, 2, 44_100, 44_100, Some(I16)),
            candidate(3, 2, 44_100, 44_100, Some(F32)),
            candidate(4, 2, 48_000, 48_000, Some(I16)),
        ];
        let select = |rate, ranges: &[AudioOutputCandidate]| {
            negotiate_output_rate(
                rate,
                AudioChannelLayout::Stereo,
                RealtimeAudioChannelSemantics::StereoConvention,
                ranges,
            )
        };
        let (exact, rate) = select(48_000, &candidates).unwrap();
        assert_eq!((exact.index, rate), (4, 48_000));
        for (program, ranges, expected, index) in [
            (48_000, &candidates[..4], 44_100, 3),
            (44_100, &candidates[4..], 48_000, 4),
        ] {
            let (selected, device_rate) = select(program, ranges).unwrap();
            assert_eq!((selected.index, device_rate), (index, expected));
            assert_eq!(selected.contract.sample_rate, program);
            assert_eq!(selected.contract.channel_layout, AudioChannelLayout::Stereo);
            assert_eq!(
                selected.contract.sample_format,
                candidates[index].sample_format.unwrap()
            );
            assert_eq!(
                selected.contract.candidates.enumerated as usize,
                ranges.len()
            );
        }
        for (ranges, code) in [
            (
                &candidates[1..2],
                RealtimeAudioOutputOpenFailureCode::ChannelCountUnsupported,
            ),
            (
                &candidates[..0],
                RealtimeAudioOutputOpenFailureCode::ChannelCountUnsupported,
            ),
        ] {
            assert_eq!(select(48_000, ranges).unwrap_err().code, code);
        }
        let unsupported = [candidate(0, 2, 44_100, 44_100, None)];
        let failure = select(48_000, &unsupported).unwrap_err();
        assert_eq!(failure.requested_sample_rate, 48_000);
        assert_eq!(
            failure.code,
            RealtimeAudioOutputOpenFailureCode::SampleRateUnsupported
        );
    }

    #[test]
    fn selection_distinguishes_channel_rate_and_format_rejections() {
        let wrong_channels = [candidate(
            0,
            1,
            48_000,
            48_000,
            Some(RealtimeAudioSampleFormat::F32),
        )];
        let error = select_audio_output_candidate(
            48_000,
            AudioChannelLayout::Stereo,
            RealtimeAudioChannelSemantics::StereoConvention,
            &wrong_channels,
        )
        .expect_err("channel count must fail");
        assert_eq!(
            error.code,
            RealtimeAudioOutputOpenFailureCode::ChannelCountUnsupported
        );

        let wrong_rate = [candidate(
            0,
            2,
            44_100,
            44_100,
            Some(RealtimeAudioSampleFormat::F32),
        )];
        let error = select_audio_output_candidate(
            48_000,
            AudioChannelLayout::Stereo,
            RealtimeAudioChannelSemantics::StereoConvention,
            &wrong_rate,
        )
        .expect_err("sample rate must fail");
        assert_eq!(
            error.code,
            RealtimeAudioOutputOpenFailureCode::SampleRateUnsupported
        );

        let unknown_format = [candidate(0, 2, 48_000, 48_000, None)];
        let error = select_audio_output_candidate(
            48_000,
            AudioChannelLayout::Stereo,
            RealtimeAudioChannelSemantics::StereoConvention,
            &unknown_format,
        )
        .expect_err("sample format must fail");
        assert_eq!(
            error.code,
            RealtimeAudioOutputOpenFailureCode::SampleFormatUnsupported
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn wasapi_stereo_uses_the_explicit_windows_speaker_mask_adapter() {
        assert_eq!(
            prove_channel_semantics(AudioChannelLayout::Stereo, cpal::HostId::Wasapi),
            Ok(RealtimeAudioChannelSemantics::WindowsWasapiSpeakerMask)
        );
        assert_eq!(windows_speaker_mask(AudioChannelLayout::Stereo), Some(0x3));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn named_surround_requires_explicit_semantics_and_float_execution() {
        let candidates = [candidate(
            0,
            6,
            48_000,
            48_000,
            Some(RealtimeAudioSampleFormat::F32),
        )];
        let semantics = RealtimeAudioChannelSemantics::WindowsWasapiSpeakerMask;
        let selected = select_audio_output_candidate(
            48_000,
            AudioChannelLayout::Surround51Side,
            semantics,
            &candidates,
        )
        .expect("exact named output candidate");
        assert_eq!(selected.contract.channel_semantics, semantics);

        let integer_only = [candidate(
            0,
            6,
            48_000,
            48_000,
            Some(RealtimeAudioSampleFormat::I32),
        )];
        let error = select_audio_output_candidate(
            48_000,
            AudioChannelLayout::Surround51Side,
            semantics,
            &integer_only,
        )
        .expect_err("the exact-mask Adapter executes only f32");
        assert_eq!(
            error.code,
            RealtimeAudioOutputOpenFailureCode::SampleFormatUnsupported
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_masks_preserve_canonical_named_speaker_order() {
        assert_eq!(windows_speaker_mask(AudioChannelLayout::Stereo), Some(0x3));
        assert_eq!(
            windows_speaker_mask(AudioChannelLayout::Surround51Side),
            Some(0x60f)
        );
        assert_eq!(
            windows_speaker_mask(AudioChannelLayout::Surround51Back),
            Some(0x3f)
        );
        assert_eq!(
            windows_speaker_mask(AudioChannelLayout::Surround71),
            Some(0x63f)
        );
        let unsupported = AudioChannelLayout::speakers([
            AudioChannelPosition::FrontLeft,
            AudioChannelPosition::WideLeft,
        ])
        .expect("valid core speaker layout");
        assert_eq!(windows_speaker_mask(unsupported), None);
    }

    #[test]
    fn discrete_layout_preserves_explicit_ordinal_semantics() {
        let layout = AudioChannelLayout::discrete(8).expect("discrete layout");
        let candidates = [candidate(
            0,
            8,
            48_000,
            48_000,
            Some(RealtimeAudioSampleFormat::I32),
        )];
        let selected = select_audio_output_candidate(
            48_000,
            layout,
            RealtimeAudioChannelSemantics::OrdinalDiscrete,
            &candidates,
        )
        .expect("ordinal device contract");
        assert_eq!(
            selected.contract.channel_semantics,
            RealtimeAudioChannelSemantics::OrdinalDiscrete
        );
    }
}
