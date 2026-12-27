//! Persistent Sequence-owned audio authoring.
//!
//! Timeline placement remains owned by `Track -> Clip`. This module owns only
//! non-placement audio intent: per-placement component edits, shareable
//! processing scopes, mixer state, routing, transitions, and public outputs.

use crate::{clip::Clip, track::Track};
use mondrian_core::{
    AudioChannelLayout, AudioChannelMixMatrix, AudioComponentEditId, AudioNoteId, AudioNoteLaneId,
    AudioProcessingScopeId, AudioProcessorInstanceId, AudioRoleId, AudioRouteId,
    AudioSourceComponentId, AudioTransitionId, AuthoringFootprint, AuthoringFootprintCollector,
    AuthoringFootprintError, AuthoringList, AuthoringMap, AutomationSegmentInterpolation, ClipId,
    ExactAutomationCurve, MixBusId, MusicalTimeline, ParameterCacheImpact, ParameterId,
    ParameterInterpolation, ParameterInvalidValuePolicy, ParameterNumericContract,
    ParameterNumericRange, ParameterSchema, ParameterUnit, ProgramOutputId, PropertyValue,
    PropertyValueType, TimelineTime, TimelineTimeRange, TrackId,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Stable built-in definition identity for a gain processor.
pub const BUILTIN_GAIN_DEFINITION_ID: &str = "mondrian.audio.gain";
/// Stable parameter identity for a gain processor in decibels.
pub const GAIN_DB_PARAMETER_ID: &str = "mondrian.audio.gain.db";
/// Stable built-in definition identity for a causal sample delay.
pub const BUILTIN_SAMPLE_DELAY_DEFINITION_ID: &str = "mondrian.audio.sample_delay";
/// Stable parameter identity for a sample delay's exact delay length.
pub const SAMPLE_DELAY_FRAMES_PARAMETER_ID: &str = "mondrian.audio.sample_delay.frames";
/// Largest authorable delay retained by one built-in Sample Delay instance.
pub const SAMPLE_DELAY_MAX_FRAMES: i64 = 192_000;
/// Stable built-in definition identity for the linked-channel sample-peak limiter.
pub const BUILTIN_LOOKAHEAD_LIMITER_DEFINITION_ID: &str = "mondrian.audio.lookahead_limiter";
/// Stable ceiling parameter identity for the built-in Lookahead Limiter.
pub const LOOKAHEAD_LIMITER_CEILING_DB_PARAMETER_ID: &str =
    "mondrian.audio.lookahead_limiter.ceiling_db";
/// Stable lookahead parameter identity for the built-in Lookahead Limiter.
pub const LOOKAHEAD_LIMITER_LOOKAHEAD_MS_PARAMETER_ID: &str =
    "mondrian.audio.lookahead_limiter.lookahead_ms";
/// Stable release parameter identity for the built-in Lookahead Limiter.
pub const LOOKAHEAD_LIMITER_RELEASE_MS_PARAMETER_ID: &str =
    "mondrian.audio.lookahead_limiter.release_ms";
/// Default sample-peak ceiling in dBFS.
pub const LOOKAHEAD_LIMITER_DEFAULT_CEILING_DB: f64 = -1.0;
/// Default hidden lookahead in milliseconds.
pub const LOOKAHEAD_LIMITER_DEFAULT_LOOKAHEAD_MS: f64 = 5.0;
/// Default gain-release time in milliseconds.
pub const LOOKAHEAD_LIMITER_DEFAULT_RELEASE_MS: f64 = 100.0;
/// Maximum hidden lookahead admitted by the built-in processor.
pub const LOOKAHEAD_LIMITER_MAX_LOOKAHEAD_MS: f64 = 20.0;
/// Stable parameter identity for processing-scope input trim.
pub const INPUT_GAIN_DB_PARAMETER_ID: &str = "mondrian.audio.input_gain.db";
/// Stable parameter identity for placement-local volume.
pub const CLIP_VOLUME_DB_PARAMETER_ID: &str = "mondrian.audio.clip_volume.db";
/// Stable parameter identity for placement-local stereo pan/balance.
pub const CLIP_PAN_PARAMETER_ID: &str = "mondrian.audio.clip_pan";
/// Stable parameter identity for a channel-strip fader in decibels.
pub const FADER_DB_PARAMETER_ID: &str = "mondrian.audio.fader.db";
/// Stable parameter identity for one Route edge's send level.
pub const ROUTE_GAIN_DB_PARAMETER_ID: &str = "mondrian.audio.route_gain.db";
/// Lowest admitted authored gain. Values at this floor remain finite linear PCM.
pub const AUDIO_GAIN_DB_MIN: f64 = -120.0;
/// Highest admitted authored gain. This matches the built-in Gain hard limit.
pub const AUDIO_GAIN_DB_MAX: f64 = 24.0;

/// Definition contract for the built-in gain processor's decibel parameter.
///
/// The hard interval protects DSP execution from non-finite or pathological
/// persisted values. The narrower soft interval is the ordinary editor range;
/// users can still enter the full hard interval explicitly.
pub fn gain_parameter_schema() -> ParameterSchema {
    ParameterSchema::v1(
        ParameterId::new_static(GAIN_DB_PARAMETER_ID),
        PropertyValue::Double(0.0),
    )
    .with_numeric_contract(
        ParameterUnit::Decibels,
        ParameterNumericContract {
            hard_range: ParameterNumericRange { min: AUDIO_GAIN_DB_MIN, max: AUDIO_GAIN_DB_MAX },
            soft_range: ParameterNumericRange { min: -60.0, max: 12.0 },
            step: Some(0.1),
            invalid_value_policy: ParameterInvalidValuePolicy::Reject,
        },
    )
}

/// Definition-backed gain admission under the owning strip/Scope/Component identity.
pub(crate) fn gain_curve_schema(parameter_id: &'static str) -> ParameterSchema {
    let mut schema = gain_parameter_schema();
    schema.parameter_id = ParameterId::new_static(parameter_id);
    schema.message_id = format!("{parameter_id}.label");
    schema
}

/// Definition contract shared by placement pan authoring and curve preview.
pub fn pan_parameter_schema() -> ParameterSchema {
    ParameterSchema::v1(
        ParameterId::new_static(CLIP_PAN_PARAMETER_ID),
        PropertyValue::Double(0.0),
    )
    .with_numeric_contract(
        ParameterUnit::Unitless,
        ParameterNumericContract {
            hard_range: ParameterNumericRange { min: -1.0, max: 1.0 },
            soft_range: ParameterNumericRange { min: -1.0, max: 1.0 },
            step: Some(0.01),
            invalid_value_policy: ParameterInvalidValuePolicy::Reject,
        },
    )
}

/// Definition contract for the built-in Sample Delay's exact delay length.
///
/// The value is a non-negative integer count on the active audio Evaluation
/// Grid. It is deliberately non-animatable because changing it alters retained
/// history, Session storage, audible time behavior, and continuity obligations and
/// therefore requires a newly prepared plan rather than a live parameter event.
pub fn sample_delay_frames_parameter_schema() -> ParameterSchema {
    ParameterSchema::v1(
        ParameterId::new_static(SAMPLE_DELAY_FRAMES_PARAMETER_ID),
        PropertyValue::Int(0),
    )
    .with_numeric_contract(
        ParameterUnit::Samples,
        ParameterNumericContract {
            hard_range: ParameterNumericRange { min: 0.0, max: SAMPLE_DELAY_MAX_FRAMES as f64 },
            soft_range: ParameterNumericRange { min: 0.0, max: 4_800.0 },
            step: Some(1.0),
            invalid_value_policy: ParameterInvalidValuePolicy::Reject,
        },
    )
    .with_animatable(false)
    .with_cache_impact(ParameterCacheImpact::Topology)
}

/// Definition contract for the Lookahead Limiter's linked-channel sample ceiling.
pub fn lookahead_limiter_ceiling_parameter_schema() -> ParameterSchema {
    ParameterSchema::v1(
        ParameterId::new_static(LOOKAHEAD_LIMITER_CEILING_DB_PARAMETER_ID),
        PropertyValue::Double(LOOKAHEAD_LIMITER_DEFAULT_CEILING_DB),
    )
    .with_numeric_contract(
        ParameterUnit::Decibels,
        ParameterNumericContract {
            hard_range: ParameterNumericRange { min: -24.0, max: 0.0 },
            soft_range: ParameterNumericRange { min: -12.0, max: 0.0 },
            step: Some(0.1),
            invalid_value_policy: ParameterInvalidValuePolicy::Reject,
        },
    )
}

/// Definition contract for the Lookahead Limiter's hidden analysis window.
///
/// The author value is sample-rate-independent. Preparation rounds upward to
/// an exact number of frames so the realized window is never shorter than the
/// requested duration. Live automation is forbidden because the value changes
/// algorithmic latency, retained history, and PDC obligations.
pub fn lookahead_limiter_lookahead_parameter_schema() -> ParameterSchema {
    ParameterSchema::v1(
        ParameterId::new_static(LOOKAHEAD_LIMITER_LOOKAHEAD_MS_PARAMETER_ID),
        PropertyValue::Double(LOOKAHEAD_LIMITER_DEFAULT_LOOKAHEAD_MS),
    )
    .with_numeric_contract(
        ParameterUnit::Milliseconds,
        ParameterNumericContract {
            hard_range: ParameterNumericRange { min: 0.0, max: LOOKAHEAD_LIMITER_MAX_LOOKAHEAD_MS },
            soft_range: ParameterNumericRange { min: 0.0, max: 10.0 },
            step: Some(0.1),
            invalid_value_policy: ParameterInvalidValuePolicy::Reject,
        },
    )
    .with_animatable(false)
    .with_cache_impact(ParameterCacheImpact::Topology)
}

/// Definition contract for the Lookahead Limiter's gain-release time.
pub fn lookahead_limiter_release_parameter_schema() -> ParameterSchema {
    ParameterSchema::v1(
        ParameterId::new_static(LOOKAHEAD_LIMITER_RELEASE_MS_PARAMETER_ID),
        PropertyValue::Double(LOOKAHEAD_LIMITER_DEFAULT_RELEASE_MS),
    )
    .with_numeric_contract(
        ParameterUnit::Milliseconds,
        ParameterNumericContract {
            hard_range: ParameterNumericRange { min: 5.0, max: 5_000.0 },
            soft_range: ParameterNumericRange { min: 20.0, max: 1_000.0 },
            step: Some(1.0),
            invalid_value_policy: ParameterInvalidValuePolicy::Reject,
        },
    )
}

/// A CLAP configuration offered by a particular installed binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClapAudioPortConfigurationSelection {
    pub id: u32,
    pub binary_sha256: [u8; 32],
}

/// A persistent reference to one processor definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum AudioProcessorDefinitionRef {
    /// A Mondrian processor with a versioned parameter schema.
    BuiltIn {
        definition_id: String,
        schema_version: u32,
    },
    /// A VST3 audio-effect class. Paths and scan order are not identity.
    Vst3 {
        class_id: String,
        vendor: Option<String>,
        schema_version: u32,
        /// Exact installed binary revision captured when the author inserted it.
        /// An unbound definition uses an explicit `null` until rebind.
        /// The field must be present in every canonical definition.
        #[serde(deserialize_with = "deserialize_native_binary_revision")]
        binary_sha256: Option<[u8; 32]>,
    },
    /// A CLAP audio-effect definition.
    Clap {
        plugin_id: String,
        schema_version: u32,
        /// Inactive audio-ports-config preset, scoped to this exact binary.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        audio_port_config: Option<u32>,
        /// Exact installed binary revision captured when the author inserted it.
        /// An unbound definition uses an explicit `null` until rebind.
        /// The field must be present in every canonical definition.
        #[serde(deserialize_with = "deserialize_native_binary_revision")]
        binary_sha256: Option<[u8; 32]>,
    },
}

// Supplying a custom field decoder without a default makes field presence
// mandatory while preserving the canonical explicit-null unbound state.
fn deserialize_native_binary_revision<'de, D>(deserializer: D) -> Result<Option<[u8; 32]>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<[u8; 32]>::deserialize(deserializer)
}

/// One processor parameter definition snapshot and its exact author-time value.
///
/// The schema remains editable and serializable when a plugin is unavailable.
/// A present curve owns the host unkeyed value and automation keys. An absent
/// curve means that this native parameter has no host automation reference; its
/// schema remains captured, and native state owns the value. There is no parallel
/// static-value field or implicit definition-default write.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioProcessorParameter {
    /// Stable, versioned definition contract captured for this instance.
    pub schema: ParameterSchema,
    /// Exact host-owned curve, or explicit absence of a host automation reference.
    /// `None` retains the parameter definition and emits no host parameter events.
    #[serde(deserialize_with = "deserialize_parameter_automation")]
    pub automation: Option<ExactAutomationCurve>,
    /// Captured plugin UI facts, separate from stable parameter identity and schema.
    pub ui: AudioProcessorParameterUiMetadata,
}

fn deserialize_parameter_automation<'de, D>(
    deserializer: D,
) -> Result<Option<ExactAutomationCurve>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<ExactAutomationCurve>::deserialize(deserializer)
}

/// Display facts captured from a native plugin for offline project inspection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioProcessorParameterUiMetadata {
    /// Plugin-supplied default label, kept separate from stable message IDs.
    pub display_name: Option<String>,
    /// A hidden parameter remains authored and executable but leaves ordinary controls.
    pub hidden: bool,
}

impl AudioProcessorParameterUiMetadata {
    fn validate(&self) -> Result<(), AudioAuthoringError> {
        if self.display_name.as_ref().is_some_and(|name| {
            name.is_empty() || name.len() > 256 || name.chars().any(char::is_control)
        }) {
            return Err(AudioAuthoringError::InvalidProcessorParameterDisplayName);
        }
        Ok(())
    }
}

impl AudioProcessorParameter {
    /// Create an unkeyed parameter from a validated numeric schema.
    pub fn from_schema(schema: ParameterSchema) -> Result<Self, AudioAuthoringError> {
        let default_value = processor_parameter_default_value(&schema.default_value)?;
        let automation = ExactAutomationCurve::new(schema.parameter_id.clone(), default_value)
            .map_err(|error| AudioAuthoringError::InvalidAutomation {
                reason: error.to_string(),
            })?;
        let parameter = Self {
            schema,
            automation: Some(automation),
            ui: AudioProcessorParameterUiMetadata::default(),
        };
        parameter.validate()?;
        Ok(parameter)
    }

    /// Attach validated display facts without changing numeric or automation identity.
    pub fn with_ui_metadata(
        mut self,
        ui: AudioProcessorParameterUiMetadata,
    ) -> Result<Self, AudioAuthoringError> {
        ui.validate()?;
        self.ui = ui;
        Ok(self)
    }

    /// Replace the complete exact-time curve after validating it against the schema.
    pub fn set_automation(
        &mut self,
        automation: ExactAutomationCurve,
    ) -> Result<(), AudioAuthoringError> {
        let candidate = Self {
            schema: self.schema.clone(),
            automation: Some(automation),
            ui: self.ui.clone(),
        };
        candidate.validate()?;
        self.automation = candidate.automation;
        Ok(())
    }

    fn validate(&self) -> Result<(), AudioAuthoringError> {
        self.ui.validate()?;
        validate_numeric_parameter_schema(&self.schema)?;
        if let Some(curve) = &self.automation {
            validate_numeric_automation(&self.schema, curve)?;
        }
        Ok(())
    }
}

/// One persistent processor instance used at every supported insertion point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioProcessorInstance {
    /// Stable identity of this authored instance and its automation.
    pub id: AudioProcessorInstanceId,
    /// Stable processor definition reference.
    pub definition: AudioProcessorDefinitionRef,
    /// Explicit user bypass state.
    pub bypassed: bool,
    /// Definition snapshots and curves keyed by stable parameter identity.
    /// The map detaches only when this processor's parameter state is edited.
    pub parameters: AuthoringMap<ParameterId, AudioProcessorParameter>,
    /// Opaque, versioned plugin state preserved while a dependency is unavailable.
    /// Bytes remain structurally shared across immutable author snapshots.
    pub opaque_state: Option<AuthoringList<u8>>,
}

impl AudioProcessorInstance {
    /// Create a built-in processor instance with its known definition schema.
    pub fn built_in(definition_id: impl Into<String>, schema_version: u32) -> Self {
        let definition_id = definition_id.into();
        let mut parameters = AuthoringMap::new();
        if definition_id == BUILTIN_GAIN_DEFINITION_ID && schema_version == 1 {
            let schema = gain_parameter_schema();
            let parameter_id = schema.parameter_id.clone();
            let automation = ExactAutomationCurve {
                parameter_id: parameter_id.clone(),
                default_value: 0.0,
                keyframes: AuthoringList::new(),
            };
            parameters.insert(
                parameter_id,
                AudioProcessorParameter {
                    schema,
                    automation: Some(automation),
                    ui: AudioProcessorParameterUiMetadata::default(),
                },
            );
        } else if definition_id == BUILTIN_SAMPLE_DELAY_DEFINITION_ID && schema_version == 1 {
            let schema = sample_delay_frames_parameter_schema();
            let parameter_id = schema.parameter_id.clone();
            let automation = ExactAutomationCurve {
                parameter_id: parameter_id.clone(),
                default_value: 0.0,
                keyframes: AuthoringList::new(),
            };
            parameters.insert(
                parameter_id,
                AudioProcessorParameter {
                    schema,
                    automation: Some(automation),
                    ui: AudioProcessorParameterUiMetadata::default(),
                },
            );
        } else if definition_id == BUILTIN_LOOKAHEAD_LIMITER_DEFINITION_ID && schema_version == 1 {
            for (schema, default_value) in [
                (
                    lookahead_limiter_ceiling_parameter_schema(),
                    LOOKAHEAD_LIMITER_DEFAULT_CEILING_DB,
                ),
                (
                    lookahead_limiter_lookahead_parameter_schema(),
                    LOOKAHEAD_LIMITER_DEFAULT_LOOKAHEAD_MS,
                ),
                (
                    lookahead_limiter_release_parameter_schema(),
                    LOOKAHEAD_LIMITER_DEFAULT_RELEASE_MS,
                ),
            ] {
                let parameter_id = schema.parameter_id.clone();
                let automation = ExactAutomationCurve {
                    parameter_id: parameter_id.clone(),
                    default_value,
                    keyframes: AuthoringList::new(),
                };
                parameters.insert(
                    parameter_id,
                    AudioProcessorParameter {
                        schema,
                        automation: Some(automation),
                        ui: AudioProcessorParameterUiMetadata::default(),
                    },
                );
            }
        }
        Self {
            id: AudioProcessorInstanceId::new(),
            definition: AudioProcessorDefinitionRef::BuiltIn { definition_id, schema_version },
            bypassed: false,
            parameters,
            opaque_state: None,
        }
    }

    /// Replace one known parameter curve by exact stable identity.
    pub fn set_parameter_automation(
        &mut self,
        automation: ExactAutomationCurve,
    ) -> Result<(), AudioAuthoringError> {
        let parameter = self
            .parameters
            .get_mut(&automation.parameter_id)
            .ok_or(AudioAuthoringError::UnknownProcessorParameter)?;
        parameter.set_automation(automation)
    }

    fn validate(&self) -> Result<(), AudioAuthoringError> {
        if let AudioProcessorDefinitionRef::Clap {
            audio_port_config: Some(id), binary_sha256, ..
        } = &self.definition
            && (*id == u32::MAX || binary_sha256.is_none())
        {
            return Err(AudioAuthoringError::InvalidClapAudioPortConfiguration);
        }
        if matches!(
            &self.definition,
            AudioProcessorDefinitionRef::Vst3 { binary_sha256: Some(hash), .. }
                | AudioProcessorDefinitionRef::Clap { binary_sha256: Some(hash), .. }
                if *hash == [0; 32]
        ) {
            return Err(AudioAuthoringError::InvalidPluginBinaryRevision);
        }
        for (parameter_id, parameter) in &self.parameters {
            if parameter_id != &parameter.schema.parameter_id
                || parameter
                    .automation
                    .as_ref()
                    .is_some_and(|curve| parameter_id != &curve.parameter_id)
            {
                return Err(AudioAuthoringError::ParameterKeyMismatch);
            }
            parameter.validate()?;
            if matches!(self.definition, AudioProcessorDefinitionRef::BuiltIn { .. })
                && parameter.automation.is_none()
            {
                return Err(AudioAuthoringError::ParameterAutomationRequired);
            }
        }
        Ok(())
    }
}

/// An ordered processor chain. Order is author intent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioProcessorRack {
    /// Processors in signal-flow order, structurally shared until this Rack is edited.
    pub processors: AuthoringList<AudioProcessorInstance>,
}

impl AudioProcessorRack {
    fn validate(&self) -> Result<(), AudioAuthoringError> {
        let mut identities = BTreeSet::new();
        for processor in &self.processors {
            if !identities.insert(processor.id) {
                return Err(AudioAuthoringError::DuplicateProcessorInstance(
                    processor.id,
                ));
            }
            processor.validate()?;
        }
        Ok(())
    }
}

/// Sequence-owned entity whose Channel Strip carries mixer processing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AudioChannelStripOwner {
    /// Mixer channel paired exactly with one Timeline audio Track.
    Track {
        /// Stable Timeline Track identity.
        track_id: TrackId,
    },
    /// User-authored intermediate Mix Bus.
    Bus {
        /// Stable Mix Bus identity.
        bus_id: MixBusId,
    },
    /// Stable public Program Output.
    ProgramOutput {
        /// Stable Program Output identity.
        output_id: ProgramOutputId,
    },
}

/// Shared mixer processing owned by a Track, Bus, or Program Output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioChannelStrip {
    /// Static input trim in dB, applied before the pre-fader rack.
    pub input_trim_db: f64,
    /// Ordered processors before the fader.
    pub pre_fader: AudioProcessorRack,
    /// Static fader value used when no automation curve is present.
    pub fader_db: f64,
    /// Optional Sequence-local fader automation.
    pub fader_automation: Option<ExactAutomationCurve>,
    /// Ordered processors after the fader.
    pub post_fader: AudioProcessorRack,
}

impl Default for AudioChannelStrip {
    fn default() -> Self {
        Self {
            input_trim_db: 0.0,
            pre_fader: AudioProcessorRack::default(),
            fader_db: 0.0,
            fader_automation: None,
            post_fader: AudioProcessorRack::default(),
        }
    }
}

impl AudioChannelStrip {
    fn validate(&self) -> Result<(), AudioAuthoringError> {
        validate_gain_db(self.input_trim_db)?;
        validate_gain_db(self.fader_db)?;
        self.pre_fader.validate()?;
        self.post_fader.validate()?;
        validate_optional_gain_curve(&self.fader_automation, FADER_DB_PARAMETER_ID)
    }
}

/// Source selected by one placement-local audio edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioComponentSource {
    /// A stable audio component of the owning media Clip's Asset.
    Media {
        component_id: AudioSourceComponentId,
    },
    /// A stable public output of the owning nested Sequence Clip.
    NestedOutput { output_id: ProgramOutputId },
}

/// Author intent for mapping one Component signal into its owning Sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AudioComponentChannelMapping {
    /// Resolve Mondrian's versioned, fail-closed standard matrix after the
    /// source dependency's exact semantic layout is known.
    #[default]
    Standard,
    /// Apply this exact authored sparse matrix. Source and destination layouts
    /// are part of the author contract and cannot be inferred from extent.
    Explicit(AudioChannelMixMatrix),
}

/// The deliberately restricted mapping into a non-placement processing scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioProcessingBinding {
    /// Shared author processing definition.
    pub scope_id: AudioProcessingScopeId,
    /// Exact scope-local coordinate corresponding to component-local zero.
    pub scope_in: TimelineTime,
}

/// Curve used by one unary Clip fade.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioFadeCurve {
    /// Linear amplitude ramp.
    ConstantGain,
    /// Sin/cos equal-power ramp.
    EqualPower,
}

/// One exact unary fade at a Clip edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioFade {
    /// Exact component-local fade duration.
    pub duration: TimelineTime,
    /// Versioned curve mathematics.
    pub curve: AudioFadeCurve,
}

/// Independent fade envelopes at the audible Clip edges.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioClipFades {
    /// Optional fade beginning at the Clip in edge.
    pub fade_in: Option<AudioFade>,
    /// Optional fade ending at the Clip out edge.
    pub fade_out: Option<AudioFade>,
}

/// Placement-local audio behavior attached to exactly one Clip.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioComponentEdit {
    /// Stable edit identity used by transitions and diagnostics.
    pub id: AudioComponentEditId,
    /// Media component or nested public output selected from the owning Clip.
    pub source: AudioComponentSource,
    /// Mapping from the selected source layout into the Sequence signal layout.
    pub channel_mapping: AudioComponentChannelMapping,
    /// Optional Sequence-local semantic Role.
    pub role_id: Option<AudioRoleId>,
    /// Whether this component contributes signal.
    pub enabled: bool,
    /// Exact edit-local coordinate corresponding to the owning Clip's in edge.
    /// This is a restricted offset, never an independent speed or placement map.
    pub local_time_in: TimelineTime,
    /// Non-placement processing definition and scope-local origin.
    pub processing: AudioProcessingBinding,
    /// Static post-processing placement volume in dB.
    pub volume_db: f64,
    /// Optional component-local volume automation.
    pub volume_automation: Option<ExactAutomationCurve>,
    /// Static stereo pan/balance in the inclusive range `[-1, 1]`.
    pub pan: f64,
    /// Optional component-local pan automation.
    pub pan_automation: Option<ExactAutomationCurve>,
    /// Unary edge fades evaluated after Clip processing.
    pub fades: AudioClipFades,
}

impl AudioComponentEdit {
    /// Create a default media-component edit using one registered scope.
    pub fn media(component_id: AudioSourceComponentId, scope_id: AudioProcessingScopeId) -> Self {
        Self::new(AudioComponentSource::Media { component_id }, scope_id)
    }

    /// Create a default nested-output edit using one registered scope.
    pub fn nested(output_id: ProgramOutputId, scope_id: AudioProcessingScopeId) -> Self {
        Self::new(AudioComponentSource::NestedOutput { output_id }, scope_id)
    }

    fn new(source: AudioComponentSource, scope_id: AudioProcessingScopeId) -> Self {
        Self {
            id: AudioComponentEditId::new(),
            source,
            channel_mapping: AudioComponentChannelMapping::Standard,
            role_id: None,
            enabled: true,
            local_time_in: TimelineTime::ZERO,
            processing: AudioProcessingBinding { scope_id, scope_in: TimelineTime::ZERO },
            volume_db: 0.0,
            volume_automation: None,
            pan: 0.0,
            pan_automation: None,
            fades: AudioClipFades::default(),
        }
    }

    fn validate(
        &self,
        clip: &Clip,
        sequence_layout: AudioChannelLayout,
    ) -> Result<(), AudioAuthoringError> {
        if self.processing.scope_in.is_negative() || self.local_time_in.is_negative() {
            return Err(AudioAuthoringError::NegativeProcessingScopeIn(self.id));
        }
        validate_gain_db(self.volume_db)?;
        if !self.pan.is_finite() || !(-1.0..=1.0).contains(&self.pan) {
            return Err(AudioAuthoringError::InvalidPan(self.id));
        }
        if let AudioComponentChannelMapping::Explicit(matrix) = &self.channel_mapping
            && matrix.destination_layout() != sequence_layout
        {
            return Err(AudioAuthoringError::ChannelMappingDestinationMismatch(
                self.id,
            ));
        }
        validate_optional_gain_curve(&self.volume_automation, CLIP_VOLUME_DB_PARAMETER_ID)?;
        validate_optional_pan_curve(&self.pan_automation, self.id)?;
        for fade in [self.fades.fade_in, self.fades.fade_out].into_iter().flatten() {
            if fade.duration <= TimelineTime::ZERO || fade.duration > clip.duration {
                return Err(AudioAuthoringError::InvalidFade(self.id));
            }
        }
        Ok(())
    }
}

/// Non-placement Clip processing definition, shared only through explicit bindings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioProcessingScope {
    /// Stable author identity and continuity candidate key.
    pub id: AudioProcessingScopeId,
    /// Static input trim before the processor rack.
    pub input_gain_db: f64,
    /// Optional scope-local input trim automation.
    pub input_gain_automation: Option<ExactAutomationCurve>,
    /// Ordered Clip processor rack.
    pub processors: AudioProcessorRack,
}

impl AudioProcessingScope {
    /// Create an identity processing definition.
    pub fn identity() -> Self {
        Self {
            id: AudioProcessingScopeId::new(),
            input_gain_db: 0.0,
            input_gain_automation: None,
            processors: AudioProcessorRack::default(),
        }
    }

    fn validate(&self) -> Result<(), AudioAuthoringError> {
        validate_gain_db(self.input_gain_db)?;
        validate_optional_gain_curve(&self.input_gain_automation, INPUT_GAIN_DB_PARAMETER_ID)?;
        self.processors.validate()
    }
}

/// Track mixer state keyed by the editorial Track identity.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioTrackMixerChannel {
    /// Common channel-strip processing.
    pub strip: AudioChannelStrip,
}

/// A user-created mix Bus with an independent lifetime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioMixBus {
    /// Stable Bus identity.
    pub id: MixBusId,
    /// User-facing label; not semantic identity.
    pub name: String,
    /// Common channel-strip processing.
    pub strip: AudioChannelStrip,
}

/// Closed choice of how a public output obtains its main signal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProgramOutputMainSource {
    /// Sum only explicit Routes targeting this output.
    RoutedInputs,
    /// Compile a semantic projection rooted at one Sequence-owned Role.
    SemanticProjection { role_id: AudioRoleId },
}

/// A stable public Sequence output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioProgramOutput {
    /// Stable output identity.
    pub id: ProgramOutputId,
    /// User-facing label.
    pub name: String,
    /// Exclusive source contract.
    pub main_source: ProgramOutputMainSource,
    /// Output-local creative processing before publication.
    pub strip: AudioChannelStrip,
}

/// Sequence-owned semantic audio Role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRole {
    /// Stable local Role identity.
    pub id: AudioRoleId,
    /// Optional local parent, forming a closed acyclic hierarchy.
    pub parent_id: Option<AudioRoleId>,
    /// User-facing name.
    pub name: String,
    /// Optional standardized semantic key; never identity.
    pub standard_semantic_key: Option<String>,
}

/// Versioned output port of a Track or Bus channel strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum AudioChannelStripOutputPort {
    /// Signal after input trim and pre-fader processors, before the fader.
    PreFader,
    /// Signal after the fader/post-fader processors but before Track mute.
    PostFaderPreMute,
    /// Signal after the Track mute gate. This is the ordinary main-route port.
    PostMute,
}

/// A raw output immediately after this authored processor has returned.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum AudioProcessorOutputPort {
    /// Snapshot of the in-place Main before any later rack processing.
    Main,
    /// One definition-owned additional output.
    Auxiliary { bus_key: String },
}

/// Typed Route source; generated operations are never routable.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum AudioRouteSource {
    /// One explicit output port of a Track Mixer Channel.
    Track {
        track_id: TrackId,
        port: AudioChannelStripOutputPort,
    },
    /// One explicit output port of an authored Mix Bus.
    Bus {
        bus_id: MixBusId,
        port: AudioChannelStripOutputPort,
    },
    /// Strong reference to a Track/Bus rack instance and one raw output.
    ProcessorOutput {
        processor_id: AudioProcessorInstanceId,
        port: AudioProcessorOutputPort,
    },
}

impl AudioRouteSource {
    pub(crate) fn references_processor(&self, ids: &BTreeSet<AudioProcessorInstanceId>) -> bool {
        matches!(self, Self::ProcessorOutput { processor_id, .. } if ids.contains(processor_id))
    }

    fn track_id(&self) -> Option<TrackId> {
        match self {
            Self::Track { track_id, .. } => Some(*track_id),
            Self::Bus { .. } | Self::ProcessorOutput { .. } => None,
        }
    }

    fn bus_id(&self) -> Option<MixBusId> {
        match self {
            Self::Bus { bus_id, .. } => Some(*bus_id),
            Self::Track { .. } | Self::ProcessorOutput { .. } => None,
        }
    }
}

/// Typed Route destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum AudioRouteDestination {
    /// Main input of one Mix Bus.
    Bus(MixBusId),
    /// Main input of one Program Output.
    Output(ProgramOutputId),
}

/// Explicit signal Route and its Sequence-local edge controls.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioRoute {
    /// Stable Route identity.
    pub id: AudioRouteId,
    /// Typed author source and tap point.
    pub source: AudioRouteSource,
    /// Typed author destination.
    pub destination: AudioRouteDestination,
    /// Whether this edge contributes to the compiled Signal Closure.
    pub enabled: bool,
    /// Static Route/send level used when no automation curve is present.
    pub gain_db: f64,
    /// Optional Sequence-local Route/send-level automation.
    pub gain_automation: Option<ExactAutomationCurve>,
}

impl AudioRoute {
    /// Construct one enabled unity-gain Route edge.
    pub fn new(source: AudioRouteSource, destination: AudioRouteDestination) -> Self {
        Self {
            id: AudioRouteId::new(),
            source,
            destination,
            enabled: true,
            gain_db: 0.0,
            gain_automation: None,
        }
    }

    fn validate(&self) -> Result<(), AudioAuthoringError> {
        validate_gain_db(self.gain_db)?;
        validate_optional_gain_curve(&self.gain_automation, ROUTE_GAIN_DB_PARAMETER_ID)
    }
}

/// Typed auxiliary-input Route targeting one stable processor bus.
///
/// Sidechains are deliberately separate from main summing Routes: their
/// destination is a read-only processor input and can never be interpreted as
/// a Bus or Program Output main input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioProcessorSidechainRoute {
    /// Stable Route identity shared with the Sequence routing namespace.
    pub id: AudioRouteId,
    /// Typed Track/Bus tap supplying the detector or auxiliary signal.
    pub source: AudioRouteSource,
    /// Stable target processor instance.
    pub processor_id: AudioProcessorInstanceId,
    /// Stable definition-owned auxiliary bus key.
    pub bus_key: String,
    /// Whether this Route contributes to the compiled Signal Closure.
    pub enabled: bool,
    /// Static Route level used when no automation curve is present.
    pub gain_db: f64,
    /// Optional Sequence-local sidechain level automation.
    pub gain_automation: Option<ExactAutomationCurve>,
}

impl AudioProcessorSidechainRoute {
    /// Construct one enabled unity-gain processor auxiliary Route.
    pub fn new(
        source: AudioRouteSource,
        processor_id: AudioProcessorInstanceId,
        bus_key: impl Into<String>,
    ) -> Self {
        Self {
            id: AudioRouteId::new(),
            source,
            processor_id,
            bus_key: bus_key.into(),
            enabled: true,
            gain_db: 0.0,
            gain_automation: None,
        }
    }

    fn validate(&self) -> Result<(), AudioAuthoringError> {
        if self.bus_key.trim().is_empty()
            || self.bus_key.len() > 128
            || self.bus_key.chars().any(char::is_control)
        {
            return Err(AudioAuthoringError::InvalidProcessorAuxiliaryBusKey);
        }
        validate_gain_db(self.gain_db)?;
        validate_optional_gain_curve(&self.gain_automation, ROUTE_GAIN_DB_PARAMETER_ID)
    }
}

/// Transition curve contract for a two-input crossfade.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioTransitionCurve {
    /// Linear amplitude ramps whose sum is one.
    ConstantGain,
    /// Sin/cos ramps preserving perceived energy for uncorrelated material.
    EqualPower,
}

/// An explicit crossfade between exactly two placement-local audio edits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioTransition {
    /// Stable Transition identity.
    pub id: AudioTransitionId,
    /// First endpoint.
    pub left: AudioComponentEditId,
    /// Second endpoint.
    pub right: AudioComponentEditId,
    /// Sole authoritative Sequence-time Transition interval.
    pub sequence_range: TimelineTimeRange,
    /// Paired Transition curve policy.
    pub curve: AudioTransitionCurve,
}

/// Strong reference to an existing processor in one owning audio Track rack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioNoteTarget {
    /// Existing editorial audio Track identity.
    pub track_id: TrackId,
    /// Existing author instance in that Track's pre- or post-fader rack.
    pub processor_id: AudioProcessorInstanceId,
    /// Definition-owned input-port key, retained exactly as authored.
    pub input_port_key: String,
}

/// Exact Sequence-local authored note; this does not contain native voice state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioNote {
    /// Stable author identity, preserved by edits and ordinary snapshot clones.
    pub id: AudioNoteId,
    /// Exact Sequence-local start, before sample-grid projection.
    pub start: TimelineTime,
    /// Exact exclusive authored end, strictly after start.
    pub end: TimelineTime,
    /// Zero-based channel in the initial note subset.
    pub channel: u8,
    /// Key in the initial note subset.
    pub key: u8,
    /// Plain note-on velocity in [0, 1]; zero remains a note-on.
    pub on_velocity: f64,
    /// Plain note-off velocity in [0, 1].
    pub off_velocity: f64,
    /// Optional per-voice pressure in [0, 1] applied at each effective onset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_pressure: Option<f64>,
    /// Step changes strictly inside the note, ordered by their note-relative offsets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressure_points: Option<AuthoringList<AudioNoteExpressionPoint>>,
    /// Optional initial tuning relative to the key, in equal-tempered semitones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_tuning: Option<f64>,
    /// Relative tuning changes, measured in semitones, strictly inside the note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tuning_points: Option<AuthoringList<AudioNoteExpressionPoint>>,
    /// Step curves of plain-value deltas, keyed by this note target's parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameter_modulations: Option<AuthoringList<AudioNoteParameterModulation>>,
}

/// The unit and meaning of a per-note expression value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AudioNoteExpressionKind {
    /// Normalized note pressure.
    Pressure,
    /// Equal-tempered semitones relative to the note key.
    Tuning,
}

impl AudioNoteExpressionKind {
    /// Stable expression order for simultaneous values delivered to one voice.
    pub const ALL: [Self; 2] = [Self::Pressure, Self::Tuning];

    /// Validate the finite domain in the kind's own units.
    pub fn accepts(self, value: f64) -> bool {
        match self {
            Self::Pressure => (0.0..=1.0).contains(&value),
            Self::Tuning => (-120.0..=120.0).contains(&value),
        }
    }
}

impl AudioNote {
    /// Initial value and authored steps for one expression.
    pub fn expression(
        &self,
        kind: AudioNoteExpressionKind,
    ) -> (
        Option<f64>,
        Option<&AuthoringList<AudioNoteExpressionPoint>>,
    ) {
        match kind {
            AudioNoteExpressionKind::Pressure => {
                (self.initial_pressure, self.pressure_points.as_ref())
            }
            AudioNoteExpressionKind::Tuning => (self.initial_tuning, self.tuning_points.as_ref()),
        }
    }

    fn expressions_valid(&self) -> bool {
        AudioNoteExpressionKind::ALL.into_iter().all(|kind| {
            let (initial, points) = self.expression(kind);
            initial.is_none_or(|value| kind.accepts(value))
                && points.is_none_or(|points| {
                    let mut previous = TimelineTime::ZERO;
                    points.iter().all(|point| {
                        let valid = previous < point.offset
                            && self
                                .start
                                .checked_add(point.offset)
                                .is_ok_and(|time| time < self.end)
                            && kind.accepts(point.value);
                        previous = point.offset;
                        valid
                    })
                })
        })
    }

    fn parameter_modulations_valid(&self, processor: &AudioProcessorInstance) -> bool {
        let Some(curves) = &self.parameter_modulations else {
            return true;
        };
        let mut targets = BTreeSet::new();
        curves.iter().all(|curve| {
            if !processor.parameters.contains_key(&curve.parameter)
                || !targets.insert(&curve.parameter)
                || curve.points.is_empty()
            {
                return false;
            }
            let mut previous = None;
            curve.points.iter().all(|point| {
                let valid = point.offset >= TimelineTime::ZERO
                    && previous.is_none_or(|offset| offset < point.offset)
                    && self.start.checked_add(point.offset).is_ok_and(|time| time < self.end)
                    && point.value.is_finite();
                previous = Some(point.offset);
                valid
            })
        })
    }
}

/// One note-local curve for a stable parameter of the note's target processor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioNoteParameterModulation {
    /// Canonical parameter identity, resolved to a lane during preparation.
    pub parameter: ParameterId,
    /// Finite, signed plain-value deltas at strictly increasing offsets.
    /// Offset zero is allowed. Before the first point there is no modulation.
    pub points: AuthoringList<AudioNoteExpressionPoint>,
}

impl AuthoringFootprint for AudioNoteParameterModulation {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        collector.collect(&self.parameter)?;
        collector.collect(&self.points)
    }
}

/// One exact value change in the lifetime of its owning note.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioNoteExpressionPoint {
    /// Exact offset measured from the authored note start.
    pub offset: TimelineTime,
    /// Expression value in the owning curve's units.
    pub value: f64,
}

impl AuthoringFootprint for AudioNoteExpressionPoint {
    fn collect_authoring_footprint(
        &self,
        _collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        Ok(())
    }
}

/// Versioned finite score lane retained by the canonical AudioProgram.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioNoteLane {
    /// This author shape currently admits version 1 only.
    pub schema_version: u32,
    /// Stable lane identity.
    pub id: AudioNoteLaneId,
    /// Strong processor reference; an empty lane still retains its target.
    pub target: AudioNoteTarget,
    /// Authored notes; list order is not execution rank.
    pub notes: AuthoringList<AudioNote>,
}

fn note_lanes_are_empty(lanes: &AuthoringList<AudioNoteLane>) -> bool {
    lanes.is_empty()
}

impl AuthoringFootprint for AudioNoteTarget {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self { track_id: _, processor_id: _, input_port_key } = self;
        collector.collect(input_port_key)
    }
}

impl AuthoringFootprint for AudioNote {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self {
            id: _,
            start: _,
            end: _,
            channel: _,
            key: _,
            on_velocity: _,
            off_velocity: _,
            initial_pressure: _,
            pressure_points,
            initial_tuning: _,
            tuning_points,
            parameter_modulations,
        } = self;
        collector.collect(pressure_points)?;
        collector.collect(tuning_points)?;
        collector.collect(parameter_modulations)
    }
}

impl AuthoringFootprint for AudioNoteLane {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self { schema_version: _, id: _, target, notes } = self;
        collector.collect(target)?;
        collector.collect(notes)
    }
}

/// Explicit generated Note connection within the Sequence's Audio DAG.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioProcessorNoteRoute {
    /// Stable identity in the same namespace as audio and sidechain routes.
    pub id: AudioRouteId,
    /// Unique Track or Bus rack processor supplying the events.
    pub source_id: AudioProcessorInstanceId,
    /// Definition-owned output port key.
    pub output_port_key: String,
    /// Unique destination channel-rack processor.
    pub target_id: AudioProcessorInstanceId,
    /// Definition-owned input port key.
    pub input_port_key: String,
    /// Whether the route contributes to execution.
    pub enabled: bool,
}

fn note_routes_are_empty(routes: &AuthoringList<AudioProcessorNoteRoute>) -> bool {
    routes.is_empty()
}

impl AuthoringFootprint for AudioProcessorNoteRoute {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self {
            id: _,
            source_id: _,
            output_port_key,
            target_id: _,
            input_port_key,
            enabled: _,
        } = self;
        collector.collect(output_port_key)?;
        collector.collect(input_port_key)
    }
}

/// Sequence-owned audio author aggregate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioProgram {
    /// Non-placement Clip processing definitions.
    pub processing_scopes: AuthoringList<AudioProcessingScope>,
    /// Explicit two-input Transitions.
    pub transitions: AuthoringList<AudioTransition>,
    /// Mixer state for every and only audio Track in the owning Sequence.
    /// Editing one channel detaches this map without copying unrelated Sequence
    /// collections or immutable plugin payloads below its channel strips.
    pub track_channels: AuthoringMap<TrackId, AudioTrackMixerChannel>,
    /// User-created intermediate Buses.
    pub buses: AuthoringList<AudioMixBus>,
    /// Stable public outputs.
    pub outputs: AuthoringList<AudioProgramOutput>,
    /// Explicit typed Routes.
    pub routes: AuthoringList<AudioRoute>,
    /// Explicit typed processor auxiliary-input Routes.
    #[serde(default)]
    pub sidechain_routes: AuthoringList<AudioProcessorSidechainRoute>,
    /// Generated Note connections between channel-rack processors.
    #[serde(default, skip_serializing_if = "note_routes_are_empty")]
    pub note_routes: AuthoringList<AudioProcessorNoteRoute>,
    /// Exact authored score, preserved even when note execution is unsupported.
    #[serde(default, skip_serializing_if = "note_lanes_are_empty")]
    pub note_lanes: AuthoringList<AudioNoteLane>,
    /// Optional musical timeline in the owning Sequence's seconds domain.
    #[serde(
        default,
        rename = "musical_time_reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub musical_timeline: Option<MusicalTimeline>,
}

impl AudioProgram {
    /// Read the reference of a constant musical timeline.
    pub fn musical_time_reference(&self) -> Option<mondrian_core::MusicalTimeReference> {
        self.musical_timeline.as_ref().and_then(MusicalTimeline::constant_reference)
    }

    /// Replace the complete musical timeline with a constant reference or clear it.
    pub fn set_constant_musical_time_reference(
        &mut self,
        reference: Option<mondrian_core::MusicalTimeReference>,
    ) {
        self.musical_timeline = reference.map(MusicalTimeline::from);
    }
}

impl AuthoringFootprint for AudioProcessorDefinitionRef {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        match self {
            Self::BuiltIn { definition_id, schema_version: _ } => collector.collect(definition_id),
            Self::Vst3 { class_id, vendor, .. } => {
                collector.collect(class_id)?;
                collector.collect(vendor)
            }
            Self::Clap { plugin_id, .. } => collector.collect(plugin_id),
        }
    }
}

impl AuthoringFootprint for AudioProcessorParameter {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self { schema, automation, ui } = self;
        collector.collect(schema)?;
        collector.collect(automation)?;
        collector.collect(&ui.display_name)
    }
}

impl AuthoringFootprint for AudioProcessorInstance {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self {
            id: _,
            definition,
            bypassed: _,
            parameters,
            opaque_state,
        } = self;
        collector.collect(definition)?;
        collector.collect(parameters)?;
        collector.collect(opaque_state)
    }
}

impl AuthoringFootprint for AudioProcessorRack {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self { processors } = self;
        collector.collect(processors)
    }
}

impl AuthoringFootprint for AudioChannelStrip {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self {
            input_trim_db: _,
            pre_fader,
            fader_db: _,
            fader_automation,
            post_fader,
        } = self;
        collector.collect(pre_fader)?;
        collector.collect(fader_automation)?;
        collector.collect(post_fader)
    }
}

impl AuthoringFootprint for AudioComponentSource {
    fn collect_authoring_footprint(
        &self,
        _collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        match self {
            Self::Media { component_id: _ } | Self::NestedOutput { output_id: _ } => Ok(()),
        }
    }
}

impl AuthoringFootprint for AudioComponentChannelMapping {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        match self {
            Self::Standard => Ok(()),
            Self::Explicit(matrix) => collector.collect(matrix),
        }
    }
}

impl AuthoringFootprint for AudioProcessingBinding {
    fn collect_authoring_footprint(
        &self,
        _collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self { scope_id: _, scope_in: _ } = self;
        Ok(())
    }
}

impl AuthoringFootprint for AudioFadeCurve {
    fn collect_authoring_footprint(
        &self,
        _collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        match self {
            Self::ConstantGain | Self::EqualPower => Ok(()),
        }
    }
}

impl AuthoringFootprint for AudioFade {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self { duration: _, curve } = self;
        collector.collect(curve)
    }
}

impl AuthoringFootprint for AudioClipFades {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self { fade_in, fade_out } = self;
        collector.collect(fade_in)?;
        collector.collect(fade_out)
    }
}

impl AuthoringFootprint for AudioComponentEdit {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self {
            id: _,
            source,
            channel_mapping,
            role_id: _,
            enabled: _,
            local_time_in: _,
            processing,
            volume_db: _,
            volume_automation,
            pan: _,
            pan_automation,
            fades,
        } = self;
        collector.collect(source)?;
        collector.collect(channel_mapping)?;
        collector.collect(processing)?;
        collector.collect(volume_automation)?;
        collector.collect(pan_automation)?;
        collector.collect(fades)
    }
}

impl AuthoringFootprint for AudioProcessingScope {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self {
            id: _,
            input_gain_db: _,
            input_gain_automation,
            processors,
        } = self;
        collector.collect(input_gain_automation)?;
        collector.collect(processors)
    }
}

impl AuthoringFootprint for AudioTrackMixerChannel {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self { strip } = self;
        collector.collect(strip)
    }
}

impl AuthoringFootprint for AudioMixBus {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self { id: _, name, strip } = self;
        collector.collect(name)?;
        collector.collect(strip)
    }
}

impl AuthoringFootprint for ProgramOutputMainSource {
    fn collect_authoring_footprint(
        &self,
        _collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        match self {
            Self::RoutedInputs | Self::SemanticProjection { role_id: _ } => Ok(()),
        }
    }
}

impl AuthoringFootprint for AudioProgramOutput {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self { id: _, name, main_source, strip } = self;
        collector.collect(name)?;
        collector.collect(main_source)?;
        collector.collect(strip)
    }
}

impl AuthoringFootprint for AudioRole {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self { id: _, parent_id: _, name, standard_semantic_key } = self;
        collector.collect(name)?;
        collector.collect(standard_semantic_key)
    }
}

impl AuthoringFootprint for AudioChannelStripOutputPort {
    fn collect_authoring_footprint(
        &self,
        _collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        match self {
            Self::PreFader | Self::PostFaderPreMute | Self::PostMute => Ok(()),
        }
    }
}

impl AuthoringFootprint for AudioProcessorOutputPort {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        match self {
            Self::Main => Ok(()),
            Self::Auxiliary { bus_key } => bus_key.collect_authoring_footprint(collector),
        }
    }
}

impl AuthoringFootprint for AudioRouteSource {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        match self {
            Self::Track { track_id: _, port: _ } | Self::Bus { bus_id: _, port: _ } => Ok(()),
            Self::ProcessorOutput { port, .. } => port.collect_authoring_footprint(collector),
        }
    }
}

impl AuthoringFootprint for AudioRouteDestination {
    fn collect_authoring_footprint(
        &self,
        _collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        match self {
            Self::Bus(_) | Self::Output(_) => Ok(()),
        }
    }
}

impl AuthoringFootprint for AudioRoute {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self {
            id: _,
            source,
            destination,
            enabled: _,
            gain_db: _,
            gain_automation,
        } = self;
        collector.collect(source)?;
        collector.collect(destination)?;
        collector.collect(gain_automation)
    }
}

impl AuthoringFootprint for AudioProcessorSidechainRoute {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self {
            id: _,
            source,
            processor_id: _,
            bus_key,
            enabled: _,
            gain_db: _,
            gain_automation,
        } = self;
        collector.collect(source)?;
        collector.collect(bus_key)?;
        collector.collect(gain_automation)
    }
}

impl AuthoringFootprint for AudioTransitionCurve {
    fn collect_authoring_footprint(
        &self,
        _collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        match self {
            Self::ConstantGain | Self::EqualPower => Ok(()),
        }
    }
}

impl AuthoringFootprint for AudioTransition {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self { id: _, left: _, right: _, sequence_range: _, curve } = self;
        collector.collect(curve)
    }
}

impl AuthoringFootprint for AudioProgram {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        let Self {
            processing_scopes,
            transitions,
            track_channels,
            buses,
            outputs,
            routes,
            sidechain_routes,
            note_routes,
            note_lanes,
            musical_timeline,
        } = self;
        collector.collect(processing_scopes)?;
        collector.collect(transitions)?;
        collector.collect(track_channels)?;
        collector.collect(buses)?;
        collector.collect(outputs)?;
        collector.collect(routes)?;
        collector.collect(sidechain_routes)?;
        collector.collect(note_routes)?;
        collector.collect(note_lanes)?;
        collector.collect(musical_timeline)
    }
}

fn audio_transition_fits_edit_ranges(
    transition: &AudioTransition,
    edit_ranges: &BTreeMap<AudioComponentEditId, TimelineTimeRange>,
) -> bool {
    let (Some(left), Some(right)) = (
        edit_ranges.get(&transition.left),
        edit_ranges.get(&transition.right),
    ) else {
        return false;
    };
    let Ok(transition_end) = transition.sequence_range.end() else {
        return false;
    };
    let Ok(left_end) = left.end() else {
        return false;
    };
    let Ok(right_end) = right.end() else {
        return false;
    };
    transition.sequence_range.start >= left.start
        && transition_end <= left_end
        && transition.sequence_range.start >= right.start
        && transition_end <= right_end
}

impl AudioProgram {
    /// Create a routable program for the supplied audio Tracks.
    pub fn for_tracks(track_ids: impl IntoIterator<Item = TrackId>) -> Self {
        let output = AudioProgramOutput {
            id: ProgramOutputId::new(),
            name: "Main".to_owned(),
            main_source: ProgramOutputMainSource::RoutedInputs,
            strip: AudioChannelStrip::default(),
        };
        let mut track_channels = AuthoringMap::new();
        let mut routes = Vec::new();
        for track_id in track_ids {
            track_channels.insert(track_id, AudioTrackMixerChannel::default());
            routes.push(AudioRoute::new(
                AudioRouteSource::Track {
                    track_id,
                    port: AudioChannelStripOutputPort::PostMute,
                },
                AudioRouteDestination::Output(output.id),
            ));
        }
        Self {
            processing_scopes: AuthoringList::new(),
            transitions: AuthoringList::new(),
            track_channels,
            buses: AuthoringList::new(),
            outputs: AuthoringList::from(vec![output]),
            routes: AuthoringList::from(routes),
            sidechain_routes: AuthoringList::new(),
            note_routes: AuthoringList::new(),
            note_lanes: AuthoringList::new(),
            musical_timeline: None,
        }
    }

    /// Resolve a route's producing channel/stage from canonical author identity.
    /// Raw processor taps bypass the owning channel's final mute gate.
    /// Scope and Program Output occurrences are deliberately not routable sources.
    pub fn route_source_channel(
        &self,
        source: &AudioRouteSource,
    ) -> Result<(AudioChannelStripOwner, AudioChannelStripOutputPort), AudioAuthoringError> {
        match source {
            AudioRouteSource::Track { track_id, port } => {
                Ok((AudioChannelStripOwner::Track { track_id: *track_id }, *port))
            }
            AudioRouteSource::Bus { bus_id, port } => {
                Ok((AudioChannelStripOwner::Bus { bus_id: *bus_id }, *port))
            }
            AudioRouteSource::ProcessorOutput { processor_id, port } => {
                if let AudioProcessorOutputPort::Auxiliary { bus_key } = port
                    && (bus_key.trim().is_empty()
                        || bus_key.len() > 128
                        || bus_key.chars().any(char::is_control))
                {
                    return Err(AudioAuthoringError::InvalidProcessorOutputKey);
                }
                self.processor_source_channel(*processor_id).ok_or(
                    AudioAuthoringError::InvalidProcessorOutputSource(*processor_id),
                )
            }
        }
    }

    /// Channel and stage producing a raw event or PCM output of a Track/Bus rack.
    pub fn processor_source_channel(
        &self,
        processor_id: AudioProcessorInstanceId,
    ) -> Option<(AudioChannelStripOwner, AudioChannelStripOutputPort)> {
        for (owner, strip) in self
            .track_channels
            .iter()
            .map(|(id, channel)| {
                (
                    AudioChannelStripOwner::Track { track_id: *id },
                    &channel.strip,
                )
            })
            .chain(
                self.buses
                    .iter()
                    .map(|bus| (AudioChannelStripOwner::Bus { bus_id: bus.id }, &bus.strip)),
            )
        {
            for (rack, tap) in [
                (&strip.pre_fader, AudioChannelStripOutputPort::PreFader),
                (
                    &strip.post_fader,
                    AudioChannelStripOutputPort::PostFaderPreMute,
                ),
            ] {
                if rack.processors.iter().any(|processor| processor.id == processor_id) {
                    return Some((owner, tap));
                }
            }
        }
        None
    }

    /// Register a processing definition and return its stable identity.
    pub fn add_processing_scope(&mut self, scope: AudioProcessingScope) -> AudioProcessingScopeId {
        let id = scope.id;
        self.processing_scopes.push(scope);
        id
    }

    /// Add the mixer channel and default main-output Route for a new Track.
    pub fn add_track(&mut self, track_id: TrackId) {
        self.track_channels.entry(track_id).or_default();
        if let Some(output) = self.outputs.first()
            && !self.routes.iter().any(|route| route.source.track_id() == Some(track_id))
        {
            self.routes.push(AudioRoute::new(
                AudioRouteSource::Track {
                    track_id,
                    port: AudioChannelStripOutputPort::PostMute,
                },
                AudioRouteDestination::Output(output.id),
            ));
        }
    }

    /// Remove a Track's mixer state and Routes. Clip-local authoring is owned by the removed Track.
    pub fn remove_track(&mut self, track_id: TrackId) {
        let removed_processor_ids = self
            .track_channels
            .get(&track_id)
            .into_iter()
            .flat_map(|channel| [&channel.strip.pre_fader, &channel.strip.post_fader])
            .flat_map(|rack| rack.processors.iter().map(|processor| processor.id))
            .collect::<BTreeSet<_>>();
        self.track_channels.remove(&track_id);
        self.note_lanes.retain(|lane| lane.target.track_id != track_id);
        self.note_routes.retain(|route| {
            !removed_processor_ids.contains(&route.source_id)
                && !removed_processor_ids.contains(&route.target_id)
        });
        self.routes.retain(|route| {
            route.source.track_id() != Some(track_id)
                && !route.source.references_processor(&removed_processor_ids)
        });
        self.sidechain_routes.retain(|route| {
            route.source.track_id() != Some(track_id)
                && !route.source.references_processor(&removed_processor_ids)
                && !removed_processor_ids.contains(&route.processor_id)
        });
    }

    /// Validate score scalars and strong targets before compilation or persistence.
    fn validate_note_lanes(&self, audio_tracks: &[Track]) -> Result<(), AudioAuthoringError> {
        let mut lane_ids = BTreeSet::new();
        let mut note_ids = BTreeSet::new();
        for lane in &self.note_lanes {
            if !lane_ids.insert(lane.id) {
                return Err(AudioAuthoringError::DuplicateNoteLane(lane.id));
            }
            if lane.schema_version != 1 {
                return Err(AudioAuthoringError::UnsupportedNoteLaneVersion {
                    lane_id: lane.id,
                    version: lane.schema_version,
                });
            }
            let key = &lane.target.input_port_key;
            if key.trim().is_empty() || key.len() > 128 || key.chars().any(char::is_control) {
                return Err(AudioAuthoringError::InvalidNotePortKey(lane.id));
            }
            let is_audio_track = audio_tracks.iter().any(|track| {
                track.id == lane.target.track_id && track.track_type == crate::TrackType::Audio
            });
            let processor = self.track_channels.get(&lane.target.track_id).and_then(|channel| {
                [&channel.strip.pre_fader, &channel.strip.post_fader]
                    .into_iter()
                    .flat_map(|rack| &rack.processors)
                    .find(|processor| processor.id == lane.target.processor_id)
            });
            let Some(processor) = processor.filter(|_| is_audio_track) else {
                return Err(AudioAuthoringError::InvalidNoteTarget(lane.id));
            };
            for note in &lane.notes {
                if !note_ids.insert(note.id) {
                    return Err(AudioAuthoringError::DuplicateNote(note.id));
                }
                if note.start < TimelineTime::ZERO
                    || note.end <= note.start
                    || note.channel > 15
                    || note.key > 127
                    || !note.on_velocity.is_finite()
                    || !note.off_velocity.is_finite()
                    || !(0.0..=1.0).contains(&note.on_velocity)
                    || !(0.0..=1.0).contains(&note.off_velocity)
                    || !note.expressions_valid()
                    || !note.parameter_modulations_valid(processor)
                {
                    return Err(AudioAuthoringError::InvalidNote {
                        lane_id: lane.id,
                        note_id: note.id,
                    });
                }
            }
        }
        Ok(())
    }

    /// Remove Transitions whose strong endpoint no longer exists and discard unused scopes.
    pub fn compact_for_tracks(&mut self, audio_tracks: &[Track]) {
        let edit_ranges = audio_tracks
            .iter()
            .flat_map(|track| &track.clips)
            .flat_map(|clip| {
                clip.audio_components.iter().map(move |edit| {
                    (
                        edit.id,
                        TimelineTimeRange::new(clip.position, clip.duration),
                    )
                })
            })
            .filter_map(|(edit_id, range)| range.ok().map(|range| (edit_id, range)))
            .collect::<BTreeMap<_, _>>();
        let scope_ids = audio_tracks
            .iter()
            .flat_map(|track| &track.clips)
            .flat_map(|clip| &clip.audio_components)
            .map(|edit| edit.processing.scope_id)
            .collect::<BTreeSet<_>>();
        if self
            .transitions
            .iter()
            .any(|transition| !audio_transition_fits_edit_ranges(transition, &edit_ranges))
        {
            self.transitions
                .retain(|transition| audio_transition_fits_edit_ranges(transition, &edit_ranges));
        }
        if self.processing_scopes.iter().any(|scope| !scope_ids.contains(&scope.id)) {
            self.processing_scopes.retain(|scope| scope_ids.contains(&scope.id));
        }
        let processor_ids = self
            .processing_scopes
            .iter()
            .map(|scope| &scope.processors)
            .chain(
                self.track_channels
                    .values()
                    .flat_map(|channel| [&channel.strip.pre_fader, &channel.strip.post_fader]),
            )
            .chain(self.buses.iter().flat_map(|bus| [&bus.strip.pre_fader, &bus.strip.post_fader]))
            .chain(
                self.outputs
                    .iter()
                    .flat_map(|output| [&output.strip.pre_fader, &output.strip.post_fader]),
            )
            .flat_map(|rack| rack.processors.iter().map(|processor| processor.id))
            .collect::<BTreeSet<_>>();
        self.sidechain_routes
            .retain(|route| processor_ids.contains(&route.processor_id));
    }

    /// Validate the complete Sequence-local author closure against real Track/Clip placement.
    pub fn validate(
        &self,
        audio_tracks: &[Track],
        audio_roles: &[AudioRole],
        sequence_layout: AudioChannelLayout,
    ) -> Result<(), AudioAuthoringError> {
        let expected_tracks = audio_tracks.iter().map(|track| track.id).collect::<BTreeSet<_>>();
        let actual_tracks = self.track_channels.keys().copied().collect::<BTreeSet<_>>();
        if actual_tracks != expected_tracks {
            return Err(AudioAuthoringError::TrackChannelSetMismatch);
        }

        let bus_ids = unique_ids(self.buses.iter().map(|bus| bus.id))
            .ok_or(AudioAuthoringError::DuplicateBus)?;
        let output_ids = unique_ids(self.outputs.iter().map(|output| output.id))
            .ok_or(AudioAuthoringError::DuplicateOutput)?;
        let scope_ids = unique_ids(self.processing_scopes.iter().map(|scope| scope.id))
            .ok_or(AudioAuthoringError::DuplicateProcessingScope)?;
        let role_ids = unique_ids(audio_roles.iter().map(|role| role.id))
            .ok_or(AudioAuthoringError::DuplicateRole)?;
        if self.outputs.is_empty() {
            return Err(AudioAuthoringError::MissingProgramOutput);
        }

        let mut processor_ids = BTreeSet::new();
        for rack in self
            .processing_scopes
            .iter()
            .map(|scope| &scope.processors)
            .chain(
                self.track_channels
                    .values()
                    .flat_map(|channel| [&channel.strip.pre_fader, &channel.strip.post_fader]),
            )
            .chain(self.buses.iter().flat_map(|bus| [&bus.strip.pre_fader, &bus.strip.post_fader]))
            .chain(
                self.outputs
                    .iter()
                    .flat_map(|output| [&output.strip.pre_fader, &output.strip.post_fader]),
            )
        {
            for processor in &rack.processors {
                if !processor_ids.insert(processor.id) {
                    return Err(AudioAuthoringError::DuplicateProcessorInstance(
                        processor.id,
                    ));
                }
            }
        }

        for scope in &self.processing_scopes {
            scope.validate()?;
        }
        for channel in self.track_channels.values() {
            channel.strip.validate()?;
        }
        for bus in &self.buses {
            if bus.name.trim().is_empty() {
                return Err(AudioAuthoringError::EmptyName);
            }
            bus.strip.validate()?;
        }
        for output in &self.outputs {
            if output.name.trim().is_empty() {
                return Err(AudioAuthoringError::EmptyName);
            }
            output.strip.validate()?;
            if let ProgramOutputMainSource::SemanticProjection { role_id } = output.main_source
                && !role_ids.contains(&role_id)
            {
                return Err(AudioAuthoringError::UnknownOutputRole(role_id));
            }
        }
        validate_roles(audio_roles, &role_ids)?;
        self.validate_note_lanes(audio_tracks)?;

        let mut edits = BTreeMap::<AudioComponentEditId, (&Clip, TrackId)>::new();
        for track in audio_tracks {
            for clip in &track.clips {
                if clip.audio_components.is_empty() {
                    return Err(AudioAuthoringError::MissingAudioComponents(clip.id));
                }
                let mut media_source_ids = BTreeSet::new();
                let mut nested_output_ids = BTreeSet::new();
                for edit in &clip.audio_components {
                    if edits.insert(edit.id, (clip, track.id)).is_some() {
                        return Err(AudioAuthoringError::DuplicateComponentEdit);
                    }
                    if !scope_ids.contains(&edit.processing.scope_id) {
                        return Err(AudioAuthoringError::UnknownProcessingScope(edit.id));
                    }
                    if edit.role_id.is_some_and(|role_id| !role_ids.contains(&role_id)) {
                        return Err(AudioAuthoringError::UnknownComponentRole(edit.id));
                    }
                    match edit.source {
                        AudioComponentSource::Media { component_id } => {
                            if clip.is_nested_sequence() || !media_source_ids.insert(component_id) {
                                return Err(AudioAuthoringError::InvalidComponentSource(edit.id));
                            }
                        }
                        AudioComponentSource::NestedOutput { output_id } => {
                            if !clip.is_nested_sequence() || !nested_output_ids.insert(output_id) {
                                return Err(AudioAuthoringError::InvalidComponentSource(edit.id));
                            }
                        }
                    }
                    edit.validate(clip, sequence_layout)?;
                }
            }
        }

        let route_ids = unique_ids(
            self.routes
                .iter()
                .map(|route| route.id)
                .chain(self.sidechain_routes.iter().map(|route| route.id))
                .chain(self.note_routes.iter().map(|route| route.id)),
        )
        .ok_or(AudioAuthoringError::DuplicateRoute)?;
        let _ = route_ids;
        for route in &self.routes {
            route.validate()?;
            self.route_source_channel(&route.source)?;
            if route.source.track_id().is_some_and(|id| !expected_tracks.contains(&id))
                || route.source.bus_id().is_some_and(|id| !bus_ids.contains(&id))
            {
                return Err(AudioAuthoringError::UnknownRouteSource);
            }
            match route.destination {
                AudioRouteDestination::Bus(id) if !bus_ids.contains(&id) => {
                    return Err(AudioAuthoringError::UnknownRouteDestination);
                }
                AudioRouteDestination::Output(id) if !output_ids.contains(&id) => {
                    return Err(AudioAuthoringError::UnknownRouteDestination);
                }
                _ => {}
            }
            if matches!(
                (route.source.bus_id(), route.destination),
                (Some(source), AudioRouteDestination::Bus(destination)) if source == destination
            ) {
                return Err(AudioAuthoringError::RouteCycle);
            }
        }
        for route in &self.sidechain_routes {
            route.validate()?;
            self.route_source_channel(&route.source)?;
            if route.source.track_id().is_some_and(|id| !expected_tracks.contains(&id))
                || route.source.bus_id().is_some_and(|id| !bus_ids.contains(&id))
            {
                return Err(AudioAuthoringError::UnknownRouteSource);
            }
            if !processor_ids.contains(&route.processor_id) {
                return Err(AudioAuthoringError::UnknownSidechainProcessor(
                    route.processor_id,
                ));
            }
        }
        validate_routing_cycles(self, audio_tracks)?;

        let transition_ids = unique_ids(self.transitions.iter().map(|transition| transition.id))
            .ok_or(AudioAuthoringError::DuplicateTransition)?;
        let _ = transition_ids;
        for transition in &self.transitions {
            let Some((left_clip, _)) = edits.get(&transition.left).copied() else {
                return Err(AudioAuthoringError::InvalidTransition(transition.id));
            };
            let Some((right_clip, _)) = edits.get(&transition.right).copied() else {
                return Err(AudioAuthoringError::InvalidTransition(transition.id));
            };
            let transition_end = transition
                .sequence_range
                .end()
                .map_err(|_| AudioAuthoringError::InvalidTransition(transition.id))?;
            let left_end = left_clip
                .end_position()
                .map_err(|_| AudioAuthoringError::InvalidTransition(transition.id))?;
            let right_end = right_clip
                .end_position()
                .map_err(|_| AudioAuthoringError::InvalidTransition(transition.id))?;
            if transition.left == transition.right
                || transition.sequence_range.is_empty()
                || transition.sequence_range.start < left_clip.position
                || transition.sequence_range.start < right_clip.position
                || transition_end > left_end
                || transition_end > right_end
            {
                return Err(AudioAuthoringError::InvalidTransition(transition.id));
            }
        }
        Ok(())
    }
}

fn validate_curve(curve: &ExactAutomationCurve) -> Result<(), AudioAuthoringError> {
    curve
        .validate()
        .map_err(|error| AudioAuthoringError::InvalidAutomation { reason: error.to_string() })
}

/// Prepare an unkeyed curve using the current definition default.
pub(crate) fn default_numeric_automation(
    schema: &ParameterSchema,
) -> Result<ExactAutomationCurve, AudioAuthoringError> {
    let value = match schema.default_value {
        mondrian_core::automation::PropertyValue::Double(value) => value,
        mondrian_core::automation::PropertyValue::Int(value) => value as f64,
        _ => return Err(AudioAuthoringError::UnsupportedProcessorParameterType),
    };
    let curve = ExactAutomationCurve::new(schema.parameter_id.clone(), value)
        .map_err(|error| AudioAuthoringError::InvalidAutomation { reason: error.to_string() })?;
    validate_numeric_automation(schema, &curve)?;
    Ok(curve)
}

fn validate_numeric_parameter_schema(schema: &ParameterSchema) -> Result<(), AudioAuthoringError> {
    schema.validate().map_err(|error| AudioAuthoringError::InvalidParameterSchema {
        reason: error.to_string(),
    })?;
    if !matches!(
        schema.value_type,
        PropertyValueType::Double | PropertyValueType::Int
    ) {
        return Err(AudioAuthoringError::UnsupportedProcessorParameterType);
    }
    validate_parameter_value(
        schema,
        processor_parameter_default_value(&schema.default_value)?,
    )
}

/// Admit an exact audio curve against the same complete definition used by authoring.
pub(crate) fn validate_numeric_automation(
    schema: &ParameterSchema,
    curve: &ExactAutomationCurve,
) -> Result<(), AudioAuthoringError> {
    validate_numeric_parameter_schema(schema)?;
    if schema.parameter_id != curve.parameter_id {
        return Err(AudioAuthoringError::ParameterKeyMismatch);
    }
    validate_curve(curve)?;
    if !schema.is_animatable && !curve.keyframes.is_empty() {
        return Err(AudioAuthoringError::ParameterDoesNotAdmitAutomation);
    }
    validate_parameter_value(schema, curve.default_value)?;
    for keyframe in &curve.keyframes {
        validate_parameter_value(schema, keyframe.value)?;
        if let Some(handle) = keyframe.in_handle {
            validate_parameter_value(schema, keyframe.value + handle.value_offset)?;
        }
        if let Some(handle) = keyframe.out_handle {
            validate_parameter_value(schema, keyframe.value + handle.value_offset)?;
        }
    }
    for keyframe in curve.keyframes.iter().take(curve.keyframes.len().saturating_sub(1)) {
        let interpolation = match keyframe.interpolation_to_next {
            AutomationSegmentInterpolation::Hold => ParameterInterpolation::Hold,
            AutomationSegmentInterpolation::Linear => ParameterInterpolation::Linear,
            AutomationSegmentInterpolation::Bezier => ParameterInterpolation::Bezier,
        };
        if !schema.allowed_interpolations.contains(&interpolation) {
            return Err(AudioAuthoringError::UnsupportedParameterInterpolation);
        }
    }
    Ok(())
}

fn validate_parameter_value(
    schema: &ParameterSchema,
    value: f64,
) -> Result<(), AudioAuthoringError> {
    if !value.is_finite() {
        return Err(AudioAuthoringError::InvalidProcessorParameterValue);
    }
    if schema.value_type == PropertyValueType::Int
        && (value.fract() != 0.0 || value.abs() > 9_007_199_254_740_992.0)
    {
        return Err(AudioAuthoringError::InvalidProcessorParameterValue);
    }
    if schema
        .numeric
        .as_ref()
        .and_then(|contracts| contracts.first())
        .is_some_and(|numeric| value < numeric.hard_range.min || value > numeric.hard_range.max)
    {
        return Err(AudioAuthoringError::InvalidProcessorParameterValue);
    }
    Ok(())
}

pub(crate) fn processor_parameter_default_value(
    value: &PropertyValue,
) -> Result<f64, AudioAuthoringError> {
    match value {
        PropertyValue::Double(value) => Ok(*value),
        PropertyValue::Int(value) if value.unsigned_abs() <= 9_007_199_254_740_992_u64 => {
            Ok(*value as f64)
        }
        PropertyValue::Int(_) => Err(AudioAuthoringError::InvalidProcessorParameterValue),
        _ => Err(AudioAuthoringError::UnsupportedProcessorParameterType),
    }
}

fn validate_optional_gain_curve(
    curve: &Option<ExactAutomationCurve>,
    expected_parameter: &'static str,
) -> Result<(), AudioAuthoringError> {
    if let Some(curve) = curve {
        validate_numeric_automation(&gain_curve_schema(expected_parameter), curve)
            .map_err(gain_curve_error)?;
    }
    Ok(())
}

fn validate_optional_pan_curve(
    curve: &Option<ExactAutomationCurve>,
    edit_id: AudioComponentEditId,
) -> Result<(), AudioAuthoringError> {
    if let Some(curve) = curve {
        validate_numeric_automation(&pan_parameter_schema(), curve)
            .map_err(|error| pan_curve_error(error, edit_id))?;
    }
    Ok(())
}

/// Preserve the gain domain diagnostic when scalar definition admission fails.
pub(crate) fn gain_curve_error(error: AudioAuthoringError) -> AudioAuthoringError {
    match error {
        AudioAuthoringError::InvalidProcessorParameterValue => AudioAuthoringError::InvalidGain,
        other => other,
    }
}

/// Preserve the Component identity when pan definition admission fails.
pub(crate) fn pan_curve_error(
    error: AudioAuthoringError,
    edit_id: AudioComponentEditId,
) -> AudioAuthoringError {
    match error {
        AudioAuthoringError::InvalidProcessorParameterValue => {
            AudioAuthoringError::InvalidPan(edit_id)
        }
        other => other,
    }
}

fn validate_gain_db(value: f64) -> Result<(), AudioAuthoringError> {
    if value.is_finite() && (AUDIO_GAIN_DB_MIN..=AUDIO_GAIN_DB_MAX).contains(&value) {
        Ok(())
    } else {
        Err(AudioAuthoringError::InvalidGain)
    }
}

fn validate_roles(
    roles: &[AudioRole],
    role_ids: &BTreeSet<AudioRoleId>,
) -> Result<(), AudioAuthoringError> {
    for role in roles {
        if role.name.trim().is_empty() {
            return Err(AudioAuthoringError::EmptyName);
        }
        if role.parent_id.is_some_and(|parent| !role_ids.contains(&parent)) {
            return Err(AudioAuthoringError::UnknownRoleParent(role.id));
        }
        let mut seen = BTreeSet::new();
        let mut current = Some(role.id);
        while let Some(id) = current {
            if !seen.insert(id) {
                return Err(AudioAuthoringError::RoleCycle);
            }
            current = roles
                .iter()
                .find(|candidate| candidate.id == id)
                .and_then(|item| item.parent_id);
        }
    }
    Ok(())
}

fn unique_ids<T: Copy + Ord>(values: impl IntoIterator<Item = T>) -> Option<BTreeSet<T>> {
    let mut set = BTreeSet::new();
    for value in values {
        if !set.insert(value) {
            return None;
        }
    }
    Some(set)
}

/// Causal channel execution stages shared by author routing and execution lowering.
/// Scope processing, input summing, trim and the pre-fader rack precede `PreFader`.
/// Fader, post-fader rack and mute complete `PostFader`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AudioChannelSignalStage {
    /// Input and pre-fader processing, producing the pre-fader tap.
    PreFader,
    /// Post-fader processing, producing both final taps.
    PostFader,
}

impl AudioChannelSignalStage {
    /// Stage that must complete before this channel tap is available.
    pub fn producing(port: AudioChannelStripOutputPort) -> Self {
        match port {
            AudioChannelStripOutputPort::PreFader => Self::PreFader,
            AudioChannelStripOutputPort::PostFaderPreMute
            | AudioChannelStripOutputPort::PostMute => Self::PostFader,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum AudioAuthorRoutingNode {
    Track(TrackId, AudioChannelSignalStage),
    Bus(MixBusId, AudioChannelSignalStage),
    Output(ProgramOutputId, AudioChannelSignalStage),
}

fn validate_routing_cycles(
    program: &AudioProgram,
    audio_tracks: &[Track],
) -> Result<(), AudioAuthoringError> {
    fn visit(
        node: AudioAuthorRoutingNode,
        outgoing: &BTreeMap<AudioAuthorRoutingNode, BTreeSet<AudioAuthorRoutingNode>>,
        visiting: &mut BTreeSet<AudioAuthorRoutingNode>,
        visited: &mut BTreeSet<AudioAuthorRoutingNode>,
    ) -> Result<(), AudioAuthoringError> {
        if visited.contains(&node) {
            return Ok(());
        }
        if !visiting.insert(node) {
            return Err(AudioAuthoringError::RouteCycle);
        }
        for destination in outgoing.get(&node).into_iter().flatten() {
            visit(*destination, outgoing, visiting, visited)?;
        }
        visiting.remove(&node);
        visited.insert(node);
        Ok(())
    }

    let graph = author_routing_graph(program, audio_tracks);
    if let Some(error) = graph.note_route_error {
        return Err(error);
    }
    let outgoing = &graph.outgoing;
    let mut visiting = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let nodes = outgoing
        .keys()
        .copied()
        .chain(outgoing.values().flatten().copied())
        .collect::<BTreeSet<_>>();
    for node in nodes {
        visit(node, outgoing, &mut visiting, &mut visited)?;
    }
    Ok(())
}

impl AudioAuthorRoutingNode {
    pub(crate) fn from_source(program: &AudioProgram, source: &AudioRouteSource) -> Option<Self> {
        let (owner, port) = program.route_source_channel(source).ok()?;
        let stage = AudioChannelSignalStage::producing(port);
        Some(match owner {
            AudioChannelStripOwner::Track { track_id } => Self::Track(track_id, stage),
            AudioChannelStripOwner::Bus { bus_id } => Self::Bus(bus_id, stage),
            AudioChannelStripOwner::ProgramOutput { .. } => return None,
        })
    }
}

/// Complete retained graph shared by author validation and menu admission.
pub(crate) struct AudioAuthorRoutingGraph {
    pub(crate) outgoing: BTreeMap<AudioAuthorRoutingNode, BTreeSet<AudioAuthorRoutingNode>>,
    note_route_error: Option<AudioAuthoringError>,
    pub(crate) processor_targets:
        BTreeMap<AudioProcessorInstanceId, BTreeSet<AudioAuthorRoutingNode>>,
}

pub(crate) fn author_routing_graph(
    program: &AudioProgram,
    audio_tracks: &[Track],
) -> AudioAuthorRoutingGraph {
    let mut processor_targets = BTreeMap::<_, BTreeSet<_>>::new();
    let mut channel_processors = BTreeMap::new();
    let need_note_locations = !program.note_routes.is_empty();
    let mut outgoing = BTreeMap::<AudioAuthorRoutingNode, BTreeSet<AudioAuthorRoutingNode>>::new();
    let mut record_rack = |rack: &AudioProcessorRack,
                           targets: &BTreeSet<AudioAuthorRoutingNode>,
                           channel: Option<AudioAuthorRoutingNode>| {
        for (index, processor) in rack.processors.iter().enumerate() {
            if need_note_locations && let Some(stage) = channel {
                channel_processors.insert(processor.id, (stage, index));
            }
            processor_targets
                .entry(processor.id)
                .or_default()
                .extend(targets.iter().copied());
        }
    };
    for (track_id, channel) in &program.track_channels {
        let pre = AudioAuthorRoutingNode::Track(*track_id, AudioChannelSignalStage::PreFader);
        let post = AudioAuthorRoutingNode::Track(*track_id, AudioChannelSignalStage::PostFader);
        outgoing.entry(pre).or_default().insert(post);
        outgoing.entry(post).or_default();
        record_rack(&channel.strip.pre_fader, &BTreeSet::from([pre]), Some(pre));
        record_rack(
            &channel.strip.post_fader,
            &BTreeSet::from([post]),
            Some(post),
        );
    }
    for bus in &program.buses {
        let pre = AudioAuthorRoutingNode::Bus(bus.id, AudioChannelSignalStage::PreFader);
        let post = AudioAuthorRoutingNode::Bus(bus.id, AudioChannelSignalStage::PostFader);
        outgoing.entry(pre).or_default().insert(post);
        outgoing.entry(post).or_default();
        record_rack(&bus.strip.pre_fader, &BTreeSet::from([pre]), Some(pre));
        record_rack(&bus.strip.post_fader, &BTreeSet::from([post]), Some(post));
    }
    for output in &program.outputs {
        let pre = AudioAuthorRoutingNode::Output(output.id, AudioChannelSignalStage::PreFader);
        let post = AudioAuthorRoutingNode::Output(output.id, AudioChannelSignalStage::PostFader);
        outgoing.entry(pre).or_default().insert(post);
        outgoing.entry(post).or_default();
        record_rack(&output.strip.pre_fader, &BTreeSet::from([pre]), Some(pre));
        record_rack(
            &output.strip.post_fader,
            &BTreeSet::from([post]),
            Some(post),
        );
    }
    let mut scope_tracks = BTreeMap::<_, BTreeSet<_>>::new();
    for track in audio_tracks {
        for edit in track.clips.iter().flat_map(|clip| &clip.audio_components) {
            scope_tracks.entry(edit.processing.scope_id).or_default().insert(
                AudioAuthorRoutingNode::Track(track.id, AudioChannelSignalStage::PreFader),
            );
        }
    }
    for scope in &program.processing_scopes {
        let targets = scope_tracks.get(&scope.id).cloned().unwrap_or_default();
        record_rack(&scope.processors, &targets, None);
    }
    for route in &program.routes {
        let destination = match route.destination {
            AudioRouteDestination::Bus(bus_id) => {
                AudioAuthorRoutingNode::Bus(bus_id, AudioChannelSignalStage::PreFader)
            }
            AudioRouteDestination::Output(output_id) => {
                AudioAuthorRoutingNode::Output(output_id, AudioChannelSignalStage::PreFader)
            }
        };
        if let Some(source) = AudioAuthorRoutingNode::from_source(program, &route.source) {
            outgoing.entry(source).or_default().insert(destination);
        }
    }
    for route in &program.sidechain_routes {
        if let Some(targets) = processor_targets.get(&route.processor_id)
            && let Some(source) = AudioAuthorRoutingNode::from_source(program, &route.source)
        {
            outgoing.entry(source).or_default().extend(targets.iter().copied());
        }
    }
    // Intra-rack edges follow the rack's existing processor order. Across racks,
    // use the same stage graph as PCM and sidechain dependencies.
    let note_route_error = program.note_routes.iter().find_map(|route| {
        let valid_key = |key: &str| {
            !key.trim().is_empty() && key.len() <= 128 && !key.chars().any(char::is_control)
        };
        if !valid_key(&route.output_port_key) || !valid_key(&route.input_port_key) {
            return Some(AudioAuthoringError::InvalidNoteRoutePort(route.id));
        }
        let Some(&(source, source_position)) = channel_processors.get(&route.source_id) else {
            return Some(AudioAuthoringError::InvalidNoteRouteProcessor(
                route.source_id,
            ));
        };
        if matches!(source, AudioAuthorRoutingNode::Output(..)) {
            return Some(AudioAuthoringError::InvalidNoteRouteProcessor(
                route.source_id,
            ));
        }
        let Some(&(target, target_position)) = channel_processors.get(&route.target_id) else {
            return Some(AudioAuthoringError::InvalidNoteRouteProcessor(
                route.target_id,
            ));
        };
        if source == target {
            return (source_position >= target_position).then_some(AudioAuthoringError::RouteCycle);
        }
        outgoing.entry(source).or_default().insert(target);
        None
    });
    AudioAuthorRoutingGraph { outgoing, processor_targets, note_route_error }
}

/// Invalid author state. Such state cannot enter an immutable execution snapshot.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AudioAuthoringError {
    /// A generated Note endpoint needs a definition-owned port key.
    #[error("invalid port key on audio Note route {0}")]
    InvalidNoteRoutePort(AudioRouteId),
    /// A generated Note endpoint needs a unique channel-rack occurrence.
    #[error("processor {0} is not a valid audio Note route endpoint")]
    InvalidNoteRouteProcessor(AudioProcessorInstanceId),
    /// Raw output sources must belong to one authored Track/Bus rack.
    #[error("processor {0} is not a routable Track/Bus rack source")]
    InvalidProcessorOutputSource(AudioProcessorInstanceId),
    /// Output identity has the same bounded lexical contract as auxiliary inputs.
    #[error("invalid processor output key")]
    InvalidProcessorOutputKey,
    /// Each score lane identity is unique in the Sequence.
    #[error("duplicate audio note lane {0}")]
    DuplicateNoteLane(AudioNoteLaneId),
    /// Each note identity is unique across all Sequence score lanes.
    #[error("duplicate audio note {0}")]
    DuplicateNote(AudioNoteId),
    /// Unknown lane author schemas cannot be silently interpreted.
    #[error("audio note lane {lane_id} has unsupported version {version}")]
    UnsupportedNoteLaneVersion {
        lane_id: AudioNoteLaneId,
        version: u32,
    },
    /// The original opaque key must fit the admitted lexical representation.
    #[error("audio note lane {0} has an invalid input-port key")]
    InvalidNotePortKey(AudioNoteLaneId),
    /// The target must be a strong reference to the same audio Track's rack.
    #[error("audio note lane {0} targets an absent or different Track processor")]
    InvalidNoteTarget(AudioNoteLaneId),
    /// Exact author endpoints and scalar fields must fit the note subset.
    #[error("audio note {note_id} in lane {lane_id} has invalid authored values")]
    InvalidNote {
        lane_id: AudioNoteLaneId,
        note_id: AudioNoteId,
    },
    /// Built-in processors require a host value and cannot delegate it to native state.
    #[error("built-in audio parameter requires a host automation reference")]
    ParameterAutomationRequired,
    /// Track mixer state does not exactly match the Sequence audio Tracks.
    #[error("audio Track mixer channels do not match Sequence audio Tracks")]
    TrackChannelSetMismatch,
    /// Stable parameter map key, schema identity, and curve identity disagree.
    #[error("audio parameter map key, schema identity, and curve identity must match")]
    ParameterKeyMismatch,
    /// A captured processor parameter schema is malformed.
    #[error("invalid audio processor parameter schema: {reason}")]
    InvalidParameterSchema { reason: String },
    /// A persisted plugin label is not safe to show in a single-line control.
    #[error("invalid audio processor parameter display name")]
    InvalidProcessorParameterDisplayName,
    /// Processor parameters use doubles or exactly representable integer host values.
    #[error("audio processor parameters require a double or exactly representable integer schema")]
    UnsupportedProcessorParameterType,
    /// A parameter curve was supplied for an identity absent from the definition snapshot.
    #[error("audio processor parameter is not present in the instance definition")]
    UnknownProcessorParameter,
    /// A non-animatable processor parameter contains keyframes.
    #[error("audio processor parameter schema does not admit automation")]
    ParameterDoesNotAdmitAutomation,
    /// A curve uses an interpolation semantic not admitted by its schema.
    #[error("audio processor parameter interpolation is not admitted by its schema")]
    UnsupportedParameterInterpolation,
    /// Default, keyframe, or Bezier control values violate the schema's hard range.
    #[error("audio processor parameter value violates its schema")]
    InvalidProcessorParameterValue,
    /// A claimed native binary revision cannot be the all-zero sentinel.
    #[error("audio processor plugin binary revision is invalid")]
    InvalidPluginBinaryRevision,
    /// A chosen configuration needs a valid native ID and a pinned binary.
    #[error("CLAP audio port configuration requires a valid ID and a pinned plugin binary")]
    InvalidClapAudioPortConfiguration,
    /// A persisted automation curve is invalid.
    #[error("invalid audio automation: {reason}")]
    InvalidAutomation { reason: String },
    /// Static, keyed, and Bezier-control gain values must fit the DSP hard range.
    #[error("audio gain must be finite and lie within the supported dB range")]
    InvalidGain,
    /// Rack contains one processor identity more than once.
    #[error("duplicate audio processor instance {0}")]
    DuplicateProcessorInstance(AudioProcessorInstanceId),
    /// Processing-scope identities must be unique.
    #[error("duplicate audio processing-scope identity")]
    DuplicateProcessingScope,
    /// Audio Clip has no explicit audio component authoring.
    #[error("audio Clip {0} has no audio component edits")]
    MissingAudioComponents(ClipId),
    /// Component-edit identities must be unique in one Sequence.
    #[error("duplicate audio component-edit identity")]
    DuplicateComponentEdit,
    /// Component references an absent processing scope.
    #[error("audio component edit {0} references an unknown processing scope")]
    UnknownProcessingScope(AudioComponentEditId),
    /// Component source is incompatible with its owning Clip.
    #[error("audio component edit {0} has an invalid source for its owning Clip")]
    InvalidComponentSource(AudioComponentEditId),
    /// Explicit Component matrix must terminate in the owning Sequence layout.
    #[error("audio component edit {0} channel mapping does not target the Sequence layout")]
    ChannelMappingDestinationMismatch(AudioComponentEditId),
    /// Component names a Role absent from this Sequence.
    #[error("audio component edit {0} targets an unknown Role")]
    UnknownComponentRole(AudioComponentEditId),
    /// Scope-local origin cannot precede the processing scope origin.
    #[error("audio component edit {0} has a negative processing scope offset")]
    NegativeProcessingScopeIn(AudioComponentEditId),
    /// Pan must be finite and lie in the supported range.
    #[error("audio component edit {0} has an invalid pan value")]
    InvalidPan(AudioComponentEditId),
    /// Present fade duration must be strictly positive and fit the owning Clip.
    #[error("audio component edit {0} has an invalid fade")]
    InvalidFade(AudioComponentEditId),
    /// Role identities must be unique.
    #[error("duplicate audio Role identity")]
    DuplicateRole,
    /// Bus identities must be unique.
    #[error("duplicate audio Bus identity")]
    DuplicateBus,
    /// Output identities must be unique.
    #[error("duplicate audio Program Output identity")]
    DuplicateOutput,
    /// Route identities must be unique.
    #[error("duplicate audio Route identity")]
    DuplicateRoute,
    /// Transition identities must be unique.
    #[error("duplicate audio Transition identity")]
    DuplicateTransition,
    /// At least one explicit public output is required.
    #[error("audio Program has no public output")]
    MissingProgramOutput,
    /// User-facing Role, Bus, and Output labels cannot be blank.
    #[error("audio Role, Bus, or Program Output name cannot be empty")]
    EmptyName,
    /// Output projection names a Role absent from this Sequence.
    #[error("audio Program Output targets unknown Role {0}")]
    UnknownOutputRole(AudioRoleId),
    /// Role parent is not in the same Sequence catalog.
    #[error("audio Role {0} has an unknown parent")]
    UnknownRoleParent(AudioRoleId),
    /// Role hierarchy must be acyclic.
    #[error("audio Role hierarchy contains a cycle")]
    RoleCycle,
    /// Route source does not exist in the author aggregate.
    #[error("audio Route source does not exist")]
    UnknownRouteSource,
    /// Route destination does not exist in the author aggregate.
    #[error("audio Route destination does not exist")]
    UnknownRouteDestination,
    /// Sidechain Route targets a processor absent from the Sequence aggregate.
    #[error("audio sidechain targets unknown processor {0}")]
    UnknownSidechainProcessor(AudioProcessorInstanceId),
    /// Processor auxiliary bus keys are bounded non-empty stable strings.
    #[error("audio processor auxiliary bus key is invalid")]
    InvalidProcessorAuxiliaryBusKey,
    /// Instantaneous authored routing cycles are forbidden.
    #[error("audio routing contains an instantaneous cycle")]
    RouteCycle,
    /// Transition references or interval are invalid.
    #[error("invalid audio Transition {0}")]
    InvalidTransition(AudioTransitionId),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Sequence;

    #[test]
    fn musical_time_reference_is_optional_and_adds_no_heap_footprint() {
        let track = Track::new_audio("reference");
        let original = AudioProgram::for_tracks([track.id]);
        assert_eq!(original.musical_time_reference(), None);
        let absent = serde_json::to_value(&original).expect("absent reference");
        assert!(absent.get("musical_time_reference").is_none());
        assert_eq!(
            serde_json::from_value::<AudioProgram>(absent).unwrap(),
            original
        );
        let mut with_reference = original.clone();
        let reference = mondrian_core::MusicalTimeReference::new(
            TimelineTime::new(-1001, 30000).unwrap(),
            TimelineTime::new(1001, 2000).unwrap(),
        )
        .unwrap();
        with_reference.set_constant_musical_time_reference(Some(reference));
        let value = serde_json::to_value(&with_reference).unwrap();
        assert_eq!(
            value["musical_time_reference"],
            serde_json::to_value(reference).unwrap()
        );
        assert_eq!(
            serde_json::from_value::<AudioProgram>(value).unwrap(),
            with_reference
        );
        let mut collector = AuthoringFootprintCollector::new();
        collector.collect(&original).unwrap();
        let baseline = collector.finish();
        let mut collector = AuthoringFootprintCollector::new();
        collector.collect(&with_reference).unwrap();
        assert_eq!(
            collector.finish(),
            baseline,
            "inline reference adds no heap owner"
        );
        let mut collector = AuthoringFootprintCollector::new();
        collector.collect(&original).unwrap();
        collector.collect(&with_reference).unwrap();
        assert_eq!(
            collector.finish(),
            baseline,
            "shared author allocations remain deduplicated"
        );
        assert_eq!(original.musical_time_reference(), None);
    }

    fn note_program_fixture() -> (Track, AudioProgram) {
        let track = Track::new_audio("score");
        let mut program = AudioProgram::for_tracks([track.id]);
        let processor = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
        let processor_id = processor.id;
        program
            .track_channels
            .get_mut(&track.id)
            .expect("channel")
            .strip
            .pre_fader
            .processors
            .push(processor);
        program.note_lanes.push(AudioNoteLane {
            schema_version: 1,
            id: AudioNoteLaneId::new(),
            target: AudioNoteTarget {
                track_id: track.id,
                processor_id,
                input_port_key: "  opaque.音符  ".to_owned(),
            },
            notes: AuthoringList::from(vec![AudioNote {
                id: AudioNoteId::new(),
                start: TimelineTime::new(1001, 30000).expect("exact start"),
                end: TimelineTime::new(2002, 30000).expect("exact end"),
                channel: 15,
                key: 127,
                on_velocity: -0.0,
                off_velocity: 1.0,
                initial_pressure: None,
                pressure_points: None,
                initial_tuning: None,
                parameter_modulations: None,
                tuning_points: None,
            }]),
        });
        (track, program)
    }

    #[test]
    fn note_model_legacy_empty_field_is_omitted_and_new_shapes_reject_unknown_fields() {
        let original = AudioProgram::for_tracks([TrackId::new()]);
        let absent = serde_json::to_value(&original).expect("legacy shape");
        assert!(absent.get("note_lanes").is_none());
        let restored: AudioProgram = serde_json::from_value(absent.clone()).expect("absent field");
        assert_eq!(restored, original);
        let mut explicit_empty = absent.clone();
        explicit_empty["note_lanes"] = serde_json::json!([]);
        let restored: AudioProgram = serde_json::from_value(explicit_empty).expect("empty field");
        assert_eq!(
            serde_json::to_value(restored).expect("canonical empty"),
            absent
        );

        let (_, program) = note_program_fixture();
        let lane = serde_json::to_value(&program.note_lanes[0]).expect("lane");
        let mut unknown_lane = lane.clone();
        unknown_lane["unknown"] = true.into();
        assert!(serde_json::from_value::<AudioNoteLane>(unknown_lane).is_err());
        let mut unknown_target = lane["target"].clone();
        unknown_target["unknown"] = true.into();
        assert!(serde_json::from_value::<AudioNoteTarget>(unknown_target).is_err());
        let mut unknown_note = lane["notes"][0].clone();
        unknown_note["unknown"] = true.into();
        assert!(serde_json::from_value::<AudioNote>(unknown_note).is_err());
    }

    #[test]
    fn note_modulation_round_trips_and_requires_a_unique_parameter_at_the_target() {
        let (track, mut program) = note_program_fixture();
        let processor =
            &program.track_channels.get(&track.id).unwrap().strip.pre_fader.processors[0];
        let parameter = processor.parameters.keys().next().unwrap().clone();
        let curve = AudioNoteParameterModulation {
            parameter,
            points: [
                AudioNoteExpressionPoint { offset: TimelineTime::ZERO, value: -0.25 },
                AudioNoteExpressionPoint {
                    offset: TimelineTime::new(1001, 60_000).unwrap(),
                    value: 0.0,
                },
            ]
            .into(),
        };
        let validate = |program: &AudioProgram| {
            program.validate(
                std::slice::from_ref(&track),
                &[],
                AudioChannelLayout::Stereo,
            )
        };
        program.note_lanes[0].notes[0].parameter_modulations = Some([curve.clone()].into());
        validate(&program).unwrap();
        let restored: AudioProgram =
            serde_json::from_value(serde_json::to_value(&program).unwrap()).unwrap();
        assert_eq!(restored, program);
        let mut invalid = curve.clone();
        invalid.parameter = ParameterId::new("native.missing").unwrap();
        program.note_lanes[0].notes[0].parameter_modulations = Some([invalid].into());
        assert!(validate(&program).is_err());
        program.note_lanes[0].notes[0].parameter_modulations =
            Some([curve.clone(), curve.clone()].into());
        assert!(validate(&program).is_err());
        let mut invalid = curve;
        invalid.points[1].value = f64::INFINITY;
        program.note_lanes[0].notes[0].parameter_modulations = Some([invalid].into());
        assert!(validate(&program).is_err());
    }

    #[test]
    fn note_model_validates_exact_scalars_versions_and_sequence_wide_identities() {
        let (track, program) = note_program_fixture();
        let validate = |program: &AudioProgram| {
            program.validate(
                std::slice::from_ref(&track),
                &[],
                AudioChannelLayout::Stereo,
            )
        };
        validate(&program).expect("zero-on velocity is valid author data");
        let lane_id = program.note_lanes[0].id;
        let note_id = program.note_lanes[0].notes[0].id;
        let mut invalid = program.clone();
        invalid.note_lanes[0].schema_version = 2;
        assert_eq!(
            validate(&invalid),
            Err(AudioAuthoringError::UnsupportedNoteLaneVersion { lane_id, version: 2 })
        );
        let mut duplicate_lane = program.clone();
        duplicate_lane.note_lanes.push(program.note_lanes[0].clone());
        assert_eq!(
            validate(&duplicate_lane),
            Err(AudioAuthoringError::DuplicateNoteLane(lane_id))
        );
        let mut duplicate_note = program.clone();
        let mut second_lane = program.note_lanes[0].clone();
        second_lane.id = AudioNoteLaneId::new();
        duplicate_note.note_lanes.push(second_lane);
        assert_eq!(
            validate(&duplicate_note),
            Err(AudioAuthoringError::DuplicateNote(note_id))
        );

        for case in 0..18 {
            let mut invalid = program.clone();
            let note = &mut invalid.note_lanes[0].notes[0];
            match case {
                0 => note.start = TimelineTime::new(-1, 1).expect("negative time"),
                1 => note.end = note.start,
                2 => note.channel = 16,
                3 => note.key = 128,
                4 => note.on_velocity = f64::NAN,
                5 => note.off_velocity = f64::INFINITY,
                6 => note.on_velocity = -0.01,
                7 => note.off_velocity = 1.01,
                8 => note.initial_pressure = Some(f64::NAN),
                9 => note.initial_pressure = Some(-0.01),
                10 => note.initial_pressure = Some(1.01),
                11 => {
                    note.pressure_points = Some(
                        [AudioNoteExpressionPoint { offset: TimelineTime::ZERO, value: 0.5 }]
                            .into(),
                    )
                }
                12 => {
                    note.pressure_points = Some(
                        [AudioNoteExpressionPoint {
                            offset: note.end.checked_sub(note.start).unwrap(),
                            value: 0.5,
                        }]
                        .into(),
                    )
                }
                13 => {
                    note.pressure_points = Some(
                        [AudioNoteExpressionPoint {
                            offset: TimelineTime::new(1, 48_000).unwrap(),
                            value: f64::NAN,
                        }]
                        .into(),
                    )
                }
                14 => note.initial_tuning = Some(f64::INFINITY),
                15 => note.initial_tuning = Some(-121.0),
                16 => {
                    note.tuning_points = Some(
                        [AudioNoteExpressionPoint {
                            offset: TimelineTime::new(1, 48_000).unwrap(),
                            value: 121.0,
                        }]
                        .into(),
                    )
                }
                17 => {
                    note.tuning_points = Some(
                        [AudioNoteExpressionPoint {
                            offset: note.end.checked_sub(note.start).unwrap(),
                            value: -7.0,
                        }]
                        .into(),
                    )
                }
                _ => unreachable!(),
            }
            assert_eq!(
                validate(&invalid),
                Err(AudioAuthoringError::InvalidNote { lane_id, note_id })
            );
        }
    }

    #[test]
    fn note_model_keys_and_empty_lanes_keep_strong_track_rack_references() {
        let (track, mut program) = note_program_fixture();
        let lane_id = program.note_lanes[0].id;
        let original_key = program.note_lanes[0].target.input_port_key.clone();
        let validate = |program: &AudioProgram| {
            program.validate(
                std::slice::from_ref(&track),
                &[],
                AudioChannelLayout::Stereo,
            )
        };
        validate(&program).expect("opaque key");
        assert_eq!(program.note_lanes[0].target.input_port_key, original_key);
        program.note_lanes[0].target.input_port_key = "é".repeat(64);
        validate(&program).expect("128 UTF8 bytes");
        for key in [" ".to_owned(), "x\n".to_owned(), "x".repeat(129)] {
            let mut invalid = program.clone();
            invalid.note_lanes[0].target.input_port_key = key;
            assert_eq!(
                validate(&invalid),
                Err(AudioAuthoringError::InvalidNotePortKey(lane_id))
            );
        }
        program.note_lanes[0].notes.clear();
        program
            .track_channels
            .get_mut(&track.id)
            .expect("channel")
            .strip
            .pre_fader
            .processors[0]
            .bypassed = true;
        validate(&program).expect("empty lane and bypass preserve intent");
        let mut missing = program.clone();
        missing
            .track_channels
            .get_mut(&track.id)
            .expect("channel")
            .strip
            .pre_fader
            .processors
            .clear();
        assert_eq!(
            validate(&missing),
            Err(AudioAuthoringError::InvalidNoteTarget(lane_id))
        );
        missing.note_lanes.clear();
        validate(&missing).expect("atomic processor and lane removal");
        let mut wrong = program.clone();
        wrong.note_lanes[0].target.track_id = TrackId::new();
        assert_eq!(
            validate(&wrong),
            Err(AudioAuthoringError::InvalidNoteTarget(lane_id))
        );
        program.remove_track(track.id);
        assert!(program.note_lanes.is_empty());
        program
            .validate(&[], &[], AudioChannelLayout::Stereo)
            .expect("removed Track closure");
    }

    #[test]
    fn note_model_footprint_deduplicates_shared_score_and_charges_detached_notes() {
        let (_, original) = note_program_fixture();
        let mut edited = original.clone();
        let measure = |other: Option<&AudioProgram>| {
            let mut collector = AuthoringFootprintCollector::new();
            collector.collect(&original).expect("original footprint");
            if let Some(other) = other {
                collector.collect(other).expect("other footprint");
            }
            collector.finish().total_bytes()
        };
        assert_eq!(measure(None), measure(Some(&edited)));
        assert!(edited.note_lanes.shares_allocation_with(&original.note_lanes));
        edited.note_lanes[0].notes[0].key = 60;
        assert!(!edited.note_lanes.shares_allocation_with(&original.note_lanes));
        assert!(!edited.note_lanes[0].notes.shares_allocation_with(&original.note_lanes[0].notes));
        assert!(edited.track_channels.shares_allocation_with(&original.track_channels));
        assert!(measure(Some(&edited)) > measure(None));
        assert_eq!(original.note_lanes[0].notes[0].key, 127);
        assert_eq!(
            edited.note_lanes[0].notes[0].id,
            original.note_lanes[0].notes[0].id
        );
    }

    #[test]
    fn plugin_parameter_ui_snapshot_round_trips_without_changing_schema() {
        let original =
            AudioProcessorParameter::from_schema(gain_parameter_schema()).expect("gain parameter");
        let json = serde_json::to_value(&original).expect("serialize parameter");
        assert_eq!(json["ui"]["display_name"], serde_json::Value::Null);
        assert_eq!(json["ui"]["hidden"], false);
        let restored: AudioProcessorParameter =
            serde_json::from_value(json).expect("restore parameter");

        let ui = AudioProcessorParameterUiMetadata {
            display_name: Some("Output Gain".to_owned()),
            hidden: true,
        };
        let authored = restored.with_ui_metadata(ui.clone()).expect("plugin display facts");
        assert_eq!(authored.schema, original.schema);
        let reopened: AudioProcessorParameter = serde_json::from_slice(
            &serde_json::to_vec(&authored).expect("serialize plugin parameter"),
        )
        .expect("restore plugin parameter");
        assert_eq!(reopened.ui, ui);
        assert_eq!(reopened.automation, original.automation);
        assert!(matches!(
            original.with_ui_metadata(AudioProcessorParameterUiMetadata {
                display_name: Some("unsafe\nlabel".to_owned()),
                hidden: false,
            }),
            Err(AudioAuthoringError::InvalidProcessorParameterDisplayName)
        ));
        let mut forged = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
        forged.parameters.values_mut().next().expect("gain parameter").ui.display_name =
            Some("unsafe\nlabel".to_owned());
        assert_eq!(
            forged.validate(),
            Err(AudioAuthoringError::InvalidProcessorParameterDisplayName)
        );
    }

    fn native_revision_definitions() -> [AudioProcessorDefinitionRef; 2] {
        [
            AudioProcessorDefinitionRef::Clap {
                plugin_id: "org.example.gain".to_owned(),
                schema_version: 1,
                audio_port_config: None,
                binary_sha256: Some([7; 32]),
            },
            AudioProcessorDefinitionRef::Vst3 {
                class_id: "00112233445566778899aabbccddeeff".to_owned(),
                vendor: Some("Test Vendor".to_owned()),
                schema_version: 1,
                binary_sha256: Some([9; 32]),
            },
        ]
    }

    #[test]
    fn native_processor_definition_rejects_missing_revision() {
        for definition in native_revision_definitions() {
            let payload = serde_json::to_value(&definition).expect("pinned definition");
            assert_eq!(
                serde_json::from_value::<AudioProcessorDefinitionRef>(payload.clone())
                    .expect("canonical pinned definition"),
                definition
            );
            let mut missing = payload.clone();
            let fields = missing
                .as_object_mut()
                .expect("tagged definition")
                .values_mut()
                .next()
                .expect("definition body")
                .as_object_mut()
                .expect("definition fields");
            assert!(fields.remove("binary_sha256").is_some());
            assert!(
                serde_json::from_value::<AudioProcessorDefinitionRef>(missing).is_err(),
                "an omitted revision cannot imply unbound author state: {definition:?}"
            );
            let mut unbound = payload;
            unbound
                .as_object_mut()
                .expect("tagged definition")
                .values_mut()
                .next()
                .expect("definition body")
                .as_object_mut()
                .expect("definition fields")
                .insert("binary_sha256".to_owned(), serde_json::Value::Null);
            assert!(matches!(
                serde_json::from_value::<AudioProcessorDefinitionRef>(unbound)
                    .expect("explicit canonical unbound state"),
                AudioProcessorDefinitionRef::Clap { binary_sha256: None, .. }
                    | AudioProcessorDefinitionRef::Vst3 { binary_sha256: None, .. }
            ));
        }
    }

    #[test]
    fn native_processor_definition_rejects_unknown_fields() {
        let mut definitions = native_revision_definitions().to_vec();
        definitions.push(AudioProcessorDefinitionRef::BuiltIn {
            definition_id: BUILTIN_GAIN_DEFINITION_ID.to_owned(),
            schema_version: 1,
        });
        for definition in definitions {
            let mut payload = serde_json::to_value(&definition).expect("canonical definition");
            payload
                .as_object_mut()
                .expect("tagged definition")
                .values_mut()
                .next()
                .expect("definition body")
                .as_object_mut()
                .expect("definition fields")
                .insert("unsupported_key".to_owned(), serde_json::json!(42));
            assert!(
                serde_json::from_value::<AudioProcessorDefinitionRef>(payload).is_err(),
                "unknown definition fields must not disappear on load: {definition:?}"
            );
        }
    }

    #[test]
    fn clap_binary_revision_round_trips_and_requires_an_explicit_unbound_state() {
        let pinned = AudioProcessorDefinitionRef::Clap {
            plugin_id: "org.example.gain".to_owned(),
            schema_version: 1,
            audio_port_config: None,
            binary_sha256: Some([7; 32]),
        };
        let json = serde_json::to_value(&pinned).expect("serialize pinned definition");
        assert_eq!(
            serde_json::from_value::<AudioProcessorDefinitionRef>(json)
                .expect("restore pinned definition"),
            pinned
        );
        let unbound_json = serde_json::json!({
            "Clap": { "plugin_id": "org.example.gain", "schema_version": 1, "binary_sha256": null }
        });
        let unbound: AudioProcessorDefinitionRef =
            serde_json::from_value(unbound_json).expect("load unbound definition");
        assert!(matches!(
            unbound,
            AudioProcessorDefinitionRef::Clap { binary_sha256: None, .. }
        ));
        let mut invalid = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
        invalid.definition = AudioProcessorDefinitionRef::Clap {
            plugin_id: "org.example.gain".to_owned(),
            schema_version: 1,
            audio_port_config: None,
            binary_sha256: Some([0; 32]),
        };
        assert!(matches!(
            invalid.validate(),
            Err(AudioAuthoringError::InvalidPluginBinaryRevision)
        ));
    }

    #[test]
    fn vst3_binary_revision_round_trips_and_requires_an_explicit_unbound_state() {
        let pinned = AudioProcessorDefinitionRef::Vst3 {
            class_id: "00112233445566778899aabbccddeeff".to_owned(),
            vendor: Some("Test Vendor".to_owned()),
            schema_version: 7,
            binary_sha256: Some([9; 32]),
        };
        let json = serde_json::to_value(&pinned).expect("serialize pinned VST3 definition");
        assert_eq!(
            serde_json::from_value::<AudioProcessorDefinitionRef>(json)
                .expect("restore pinned VST3 definition"),
            pinned
        );
        let unbound_json = serde_json::json!({
            "Vst3": {
                "class_id": "00112233445566778899aabbccddeeff",
                "vendor": "Test Vendor",
                "schema_version": 7,
                "binary_sha256": null
            }
        });
        let unbound: AudioProcessorDefinitionRef =
            serde_json::from_value(unbound_json).expect("load unbound VST3 definition");
        assert!(matches!(
            unbound,
            AudioProcessorDefinitionRef::Vst3 { binary_sha256: None, .. }
        ));
        let mut invalid = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
        invalid.definition = AudioProcessorDefinitionRef::Vst3 {
            class_id: "00112233445566778899aabbccddeeff".to_owned(),
            vendor: None,
            schema_version: 1,
            binary_sha256: Some([0; 32]),
        };
        assert!(matches!(
            invalid.validate(),
            Err(AudioAuthoringError::InvalidPluginBinaryRevision)
        ));
    }

    #[test]
    fn audio_cow_containers_preserve_json_and_detach_only_on_mutation() {
        let mut processor = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
        processor.definition = AudioProcessorDefinitionRef::Vst3 {
            class_id: "00112233445566778899aabbccddeeff".to_owned(),
            vendor: Some("Test Vendor".to_owned()),
            schema_version: 7,
            binary_sha256: Some([9; 32]),
        };
        processor.opaque_state = Some(AuthoringList::from(vec![1, 2, 3, 4]));
        let parameter_allocation = processor.parameters.allocation_id();
        let opaque_allocation =
            processor.opaque_state.as_ref().expect("opaque state").allocation_id();

        let mut rack = AudioProcessorRack::default();
        rack.processors.push(processor);
        let processor_allocation = rack.processors.allocation_id();

        let json = serde_json::to_vec(&rack).expect("serialize COW audio rack");
        let json_value: serde_json::Value =
            serde_json::from_slice(&json).expect("inspect COW audio JSON");
        assert_eq!(
            json_value["processors"][0]["opaque_state"],
            serde_json::json!([1, 2, 3, 4])
        );
        assert!(json_value["processors"][0]["parameters"].is_object());
        let restored: AudioProcessorRack =
            serde_json::from_slice(&json).expect("deserialize COW audio rack");
        assert_eq!(restored, rack);
        assert_eq!(
            serde_json::to_vec(&restored).expect("reserialize COW audio rack"),
            json
        );

        let mut edited = rack.clone();
        assert!(edited.processors.shares_allocation_with(&rack.processors));
        assert!(edited.processors[0]
            .parameters
            .shares_allocation_with(&rack.processors[0].parameters));
        assert!(edited.processors[0]
            .opaque_state
            .as_ref()
            .expect("edited opaque state")
            .shares_allocation_with(
                rack.processors[0].opaque_state.as_ref().expect("original opaque state")
            ));

        edited.processors[0]
            .parameters
            .get_mut(&ParameterId::new_static(GAIN_DB_PARAMETER_ID))
            .expect("gain parameter")
            .automation
            .as_mut()
            .expect("bound host curve")
            .default_value = 3.0;
        edited.processors[0].opaque_state.as_mut().expect("edited opaque state").push(5);

        assert_ne!(edited.processors.allocation_id(), processor_allocation);
        assert_ne!(
            edited.processors[0].parameters.allocation_id(),
            parameter_allocation
        );
        assert_ne!(
            edited.processors[0]
                .opaque_state
                .as_ref()
                .expect("edited opaque state")
                .allocation_id(),
            opaque_allocation
        );
        assert_eq!(
            rack.processors[0]
                .parameters
                .get(&ParameterId::new_static(GAIN_DB_PARAMETER_ID))
                .expect("original gain parameter")
                .automation
                .as_ref()
                .expect("bound host curve")
                .default_value,
            0.0
        );
        assert_eq!(
            rack.processors[0]
                .opaque_state
                .as_deref()
                .expect("original opaque state")
                .as_slice(),
            &[1, 2, 3, 4]
        );
    }

    #[test]
    fn track_channel_map_shares_until_one_channel_is_edited() {
        let tracks = [TrackId::new(), TrackId::new()];
        let original = AudioProgram::for_tracks(tracks);
        let mut edited = original.clone();
        assert!(edited.track_channels.shares_allocation_with(&original.track_channels));

        edited
            .track_channels
            .get_mut(&tracks[0])
            .expect("track channel")
            .strip
            .input_trim_db = -3.0;

        assert!(!edited.track_channels.shares_allocation_with(&original.track_channels));
        assert_eq!(original.track_channels[&tracks[0]].strip.input_trim_db, 0.0);
        assert_eq!(edited.track_channels[&tracks[0]].strip.input_trim_db, -3.0);

        let json = serde_json::to_vec(&edited).expect("serialize COW track-channel map");
        let restored: AudioProgram =
            serde_json::from_slice(&json).expect("deserialize COW track-channel map");
        assert_eq!(restored, edited);
    }

    #[test]
    fn default_program_has_one_channel_and_post_mute_route_per_track() {
        let tracks = [TrackId::new(), TrackId::new()];
        let program = AudioProgram::for_tracks(tracks);
        let authored_tracks = tracks.map(|id| {
            let mut track = Track::new_audio("Audio");
            track.id = id;
            track
        });
        program
            .validate(&authored_tracks, &[], AudioChannelLayout::Stereo)
            .expect("valid program");
        assert_eq!(program.track_channels.len(), 2);
        assert!(program.routes.iter().all(|route| matches!(
            route.source,
            AudioRouteSource::Track { port: AudioChannelStripOutputPort::PostMute, .. }
        )));
    }

    #[test]
    fn built_in_gain_owns_one_stable_schema_and_exact_curve() {
        let processor = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
        let parameter_id = ParameterId::new_static(GAIN_DB_PARAMETER_ID);
        let parameter = processor.parameters.get(&parameter_id).expect("gain parameter");

        assert_eq!(processor.parameters.len(), 1);
        assert_eq!(parameter.schema, gain_parameter_schema());
        assert_eq!(parameter.schema.value_type, PropertyValueType::Double);
        assert_eq!(
            parameter.automation.as_ref().expect("bound host curve").parameter_id,
            parameter_id
        );
        assert_eq!(
            parameter.automation.as_ref().expect("bound host curve").default_value,
            0.0
        );
        processor.validate().expect("valid built-in definition snapshot");
    }

    #[test]
    fn built_in_sample_delay_owns_an_exact_non_animatable_integer_contract() {
        let processor = AudioProcessorInstance::built_in(BUILTIN_SAMPLE_DELAY_DEFINITION_ID, 1);
        let parameter_id = ParameterId::new_static(SAMPLE_DELAY_FRAMES_PARAMETER_ID);
        let parameter = processor.parameters.get(&parameter_id).expect("delay parameter");

        assert_eq!(processor.parameters.len(), 1);
        assert_eq!(parameter.schema, sample_delay_frames_parameter_schema());
        assert_eq!(parameter.schema.value_type, PropertyValueType::Int);
        assert_eq!(parameter.schema.unit, ParameterUnit::Samples);
        assert!(!parameter.schema.is_animatable);
        assert_eq!(
            parameter.schema.cache_impact,
            ParameterCacheImpact::Topology
        );
        assert_eq!(
            parameter.automation.as_ref().expect("bound host curve").default_value,
            0.0
        );
        assert_eq!(
            AudioProcessorParameter::from_schema(sample_delay_frames_parameter_schema())
                .expect("integer schema bridge"),
            *parameter
        );
        processor.validate().expect("valid built-in definition snapshot");
    }

    #[test]
    fn built_in_lookahead_limiter_owns_versioned_latency_and_signal_parameters() {
        let processor =
            AudioProcessorInstance::built_in(BUILTIN_LOOKAHEAD_LIMITER_DEFINITION_ID, 1);
        let ceiling_id = ParameterId::new_static(LOOKAHEAD_LIMITER_CEILING_DB_PARAMETER_ID);
        let lookahead_id = ParameterId::new_static(LOOKAHEAD_LIMITER_LOOKAHEAD_MS_PARAMETER_ID);
        let release_id = ParameterId::new_static(LOOKAHEAD_LIMITER_RELEASE_MS_PARAMETER_ID);

        assert_eq!(processor.parameters.len(), 3);
        assert_eq!(
            processor.parameters[&ceiling_id].schema,
            lookahead_limiter_ceiling_parameter_schema()
        );
        assert_eq!(
            processor.parameters[&lookahead_id].schema,
            lookahead_limiter_lookahead_parameter_schema()
        );
        assert_eq!(
            processor.parameters[&release_id].schema,
            lookahead_limiter_release_parameter_schema()
        );
        assert_eq!(
            processor.parameters[&ceiling_id]
                .automation
                .as_ref()
                .expect("bound host curve")
                .default_value,
            LOOKAHEAD_LIMITER_DEFAULT_CEILING_DB
        );
        assert_eq!(
            processor.parameters[&lookahead_id]
                .automation
                .as_ref()
                .expect("bound host curve")
                .default_value,
            LOOKAHEAD_LIMITER_DEFAULT_LOOKAHEAD_MS
        );
        assert_eq!(
            processor.parameters[&release_id]
                .automation
                .as_ref()
                .expect("bound host curve")
                .default_value,
            LOOKAHEAD_LIMITER_DEFAULT_RELEASE_MS
        );
        assert!(!processor.parameters[&lookahead_id].schema.is_animatable);
        assert_eq!(
            processor.parameters[&lookahead_id].schema.cache_impact,
            ParameterCacheImpact::Topology
        );
        assert_eq!(
            processor.parameters[&lookahead_id].schema.unit,
            ParameterUnit::Milliseconds
        );
        processor.validate().expect("valid built-in limiter definition snapshot");
        let encoded = serde_json::to_vec(&processor).expect("serialize limiter");
        let restored: AudioProcessorInstance =
            serde_json::from_slice(&encoded).expect("restore limiter");
        assert_eq!(restored, processor);
    }

    #[test]
    fn sample_delay_rejects_fractional_values_and_live_length_automation() {
        let mut processor = AudioProcessorInstance::built_in(BUILTIN_SAMPLE_DELAY_DEFINITION_ID, 1);
        let parameter_id = ParameterId::new_static(SAMPLE_DELAY_FRAMES_PARAMETER_ID);
        let fractional =
            ExactAutomationCurve::new(parameter_id.clone(), 1.5).expect("finite curve");
        assert_eq!(
            processor.set_parameter_automation(fractional),
            Err(AudioAuthoringError::InvalidProcessorParameterValue)
        );

        let mut keyed = ExactAutomationCurve::new(parameter_id, 2.0).expect("finite curve");
        keyed
            .set_keyframe(mondrian_core::ExactAutomationKeyframe::linear(
                TimelineTime::ZERO,
                2.0,
            ))
            .expect("valid exact key");
        assert_eq!(
            processor.set_parameter_automation(keyed),
            Err(AudioAuthoringError::ParameterDoesNotAdmitAutomation)
        );
    }

    #[test]
    fn processor_parameter_mutation_rejects_unknown_identity_and_hard_range_violations() {
        let mut processor = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
        let unknown =
            ExactAutomationCurve::new(ParameterId::new_static("mondrian.audio.unknown"), 0.0)
                .expect("finite curve");
        assert_eq!(
            processor.set_parameter_automation(unknown),
            Err(AudioAuthoringError::UnknownProcessorParameter)
        );

        let out_of_range =
            ExactAutomationCurve::new(ParameterId::new_static(GAIN_DB_PARAMETER_ID), 25.0)
                .expect("finite curve");
        assert_eq!(
            processor.set_parameter_automation(out_of_range),
            Err(AudioAuthoringError::InvalidProcessorParameterValue)
        );
    }

    #[test]
    fn route_gain_contract_rejects_wrong_identity_and_out_of_range_values() {
        let track = Track::new_audio("Audio");
        let mut program = AudioProgram::for_tracks([track.id]);
        program.routes[0].gain_db = AUDIO_GAIN_DB_MAX + 1.0;
        assert_eq!(
            program.validate(
                std::slice::from_ref(&track),
                &[],
                AudioChannelLayout::Stereo
            ),
            Err(AudioAuthoringError::InvalidGain)
        );

        program.routes[0].gain_db = 0.0;
        program.routes[0].gain_automation = Some(
            ExactAutomationCurve::new(ParameterId::new_static(GAIN_DB_PARAMETER_ID), 0.0)
                .expect("finite curve"),
        );
        assert_eq!(
            program.validate(
                std::slice::from_ref(&track),
                &[],
                AudioChannelLayout::Stereo
            ),
            Err(AudioAuthoringError::ParameterKeyMismatch)
        );

        let mut curve =
            ExactAutomationCurve::new(ParameterId::new_static(ROUTE_GAIN_DB_PARAMETER_ID), 0.0)
                .expect("curve");
        let mut first = mondrian_core::ExactAutomationKeyframe::linear(TimelineTime::ZERO, 0.0);
        first.interpolation_to_next = mondrian_core::AutomationSegmentInterpolation::Bezier;
        first.out_handle = Some(mondrian_core::ExactBezierHandle {
            time_offset: TimelineTime::new(1, 4).expect("handle time"),
            value_offset: AUDIO_GAIN_DB_MAX + 1.0,
        });
        let mut last = mondrian_core::ExactAutomationKeyframe::linear(TimelineTime::ONE, 0.0);
        last.in_handle = Some(mondrian_core::ExactBezierHandle {
            time_offset: TimelineTime::new(-1, 4).expect("handle time"),
            value_offset: 0.0,
        });
        curve.set_keyframe(first).expect("first key");
        curve.set_keyframe(last).expect("last key");
        program.routes[0].gain_automation = Some(curve);
        assert_eq!(
            program.validate(&[track], &[], AudioChannelLayout::Stereo),
            Err(AudioAuthoringError::InvalidGain)
        );
    }

    #[test]
    fn processor_parameter_schema_governs_automation_and_interpolation() {
        let parameter_id = ParameterId::new_static(GAIN_DB_PARAMETER_ID);
        let mut processor = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
        let parameter = processor.parameters.get_mut(&parameter_id).expect("gain parameter");
        parameter.schema.allowed_interpolations = vec![ParameterInterpolation::Hold];
        let mut curve = ExactAutomationCurve::new(parameter_id, 0.0).expect("curve");
        curve
            .set_keyframe(mondrian_core::ExactAutomationKeyframe::linear(
                TimelineTime::ZERO,
                0.0,
            ))
            .expect("first key");
        curve
            .set_keyframe(mondrian_core::ExactAutomationKeyframe::linear(
                TimelineTime::ONE,
                6.0,
            ))
            .expect("second key");
        parameter.automation = Some(curve);

        assert_eq!(
            processor.validate(),
            Err(AudioAuthoringError::UnsupportedParameterInterpolation)
        );
    }

    #[test]
    fn processor_identity_is_unique_across_all_author_insertion_points() {
        let track = Track::new_audio("Audio");
        let mut program = AudioProgram::for_tracks([track.id]);
        let processor = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
        let processor_id = processor.id;
        let channel = program.track_channels.get_mut(&track.id).expect("channel");
        channel.strip.pre_fader.processors.push(processor.clone());
        channel.strip.post_fader.processors.push(processor);

        assert_eq!(
            program.validate(&[track], &[], AudioChannelLayout::Stereo),
            Err(AudioAuthoringError::DuplicateProcessorInstance(
                processor_id
            ))
        );
    }

    #[test]
    fn present_clip_fade_must_have_a_positive_duration() {
        let mut track = Track::new_audio("Audio");
        let scope = AudioProcessingScope::identity();
        let mut clip = Clip::new(
            mondrian_core::AssetId::new(),
            TimelineTime::ZERO,
            TimelineTime::ONE,
        )
        .expect("clip");
        let mut edit = AudioComponentEdit::media(AudioSourceComponentId::primary(), scope.id);
        let edit_id = edit.id;
        edit.fades.fade_in = Some(AudioFade {
            duration: TimelineTime::ZERO,
            curve: AudioFadeCurve::EqualPower,
        });
        clip.audio_components.push(edit);
        track.add_clip(clip).expect("add clip");
        let mut program = AudioProgram::for_tracks([track.id]);
        program.add_processing_scope(scope);

        assert_eq!(
            program.validate(&[track], &[], AudioChannelLayout::Stereo),
            Err(AudioAuthoringError::InvalidFade(edit_id))
        );
    }

    #[test]
    fn nonexistent_or_unscoped_clip_audio_cannot_validate() {
        let mut track = Track::new_audio("Audio");
        let clip = Clip::new(
            mondrian_core::AssetId::new(),
            TimelineTime::ZERO,
            TimelineTime::new(1, 1).expect("duration"),
        )
        .expect("clip");
        let clip_id = clip.id;
        track.add_clip(clip).expect("add clip");
        let program = AudioProgram::for_tracks([track.id]);
        assert_eq!(
            program.validate(&[track], &[], AudioChannelLayout::Stereo),
            Err(AudioAuthoringError::MissingAudioComponents(clip_id))
        );
    }

    #[test]
    fn component_track_and_range_are_derived_from_owning_clip() {
        let mut track = Track::new_audio("Audio");
        let scope = AudioProcessingScope::identity();
        let mut clip = Clip::new(
            mondrian_core::AssetId::new(),
            TimelineTime::new(3, 1).expect("position"),
            TimelineTime::new(2, 1).expect("duration"),
        )
        .expect("clip");
        clip.audio_components.push(AudioComponentEdit::media(
            AudioSourceComponentId::primary(),
            scope.id,
        ));
        track.add_clip(clip).expect("add clip");
        let mut program = AudioProgram::for_tracks([track.id]);
        program.add_processing_scope(scope);
        program
            .validate(&[track], &[], AudioChannelLayout::Stereo)
            .expect("closed authoring");
    }

    #[test]
    fn compact_for_tracks_preserves_valid_transition_and_scope_allocations() {
        let mut track = Track::new_audio("Audio");
        let scope = AudioProcessingScope::identity();
        let mut left = Clip::new(
            mondrian_core::AssetId::new(),
            TimelineTime::ZERO,
            TimelineTime::new(10, 1).expect("left duration"),
        )
        .expect("left Clip");
        left.audio_components.push(AudioComponentEdit::media(
            AudioSourceComponentId::primary(),
            scope.id,
        ));
        let left_edit_id = left.audio_components[0].id;
        let mut right = Clip::new(
            mondrian_core::AssetId::new(),
            TimelineTime::new(8, 1).expect("right position"),
            TimelineTime::new(10, 1).expect("right duration"),
        )
        .expect("right Clip");
        right.audio_components.push(AudioComponentEdit::media(
            AudioSourceComponentId::primary(),
            scope.id,
        ));
        let right_edit_id = right.audio_components[0].id;
        track.add_clip(left).expect("left placement");
        track.add_clip(right).expect("right placement");

        let mut original = AudioProgram::for_tracks([track.id]);
        original.add_processing_scope(scope);
        original.transitions.push(AudioTransition {
            id: AudioTransitionId::new(),
            left: left_edit_id,
            right: right_edit_id,
            sequence_range: TimelineTimeRange::new(
                TimelineTime::new(8, 1).expect("Transition start"),
                TimelineTime::new(2, 1).expect("Transition duration"),
            )
            .expect("Transition range"),
            curve: AudioTransitionCurve::EqualPower,
        });
        original
            .validate(&[track.clone()], &[], AudioChannelLayout::Stereo)
            .expect("valid source Audio Program");

        let mut compacted = original.clone();
        compacted.compact_for_tracks(&[track]);

        assert!(compacted.transitions.shares_allocation_with(&original.transitions));
        assert!(compacted.processing_scopes.shares_allocation_with(&original.processing_scopes));
    }

    #[test]
    fn explicit_component_matrix_must_target_the_owning_sequence_layout() {
        let mut track = Track::new_audio("Audio");
        let scope = AudioProcessingScope::identity();
        let mut clip = Clip::new(
            mondrian_core::AssetId::new(),
            TimelineTime::ZERO,
            TimelineTime::ONE,
        )
        .expect("clip");
        let mut edit = AudioComponentEdit::media(AudioSourceComponentId::primary(), scope.id);
        let edit_id = edit.id;
        edit.channel_mapping = AudioComponentChannelMapping::Explicit(
            AudioChannelMixMatrix::identity(AudioChannelLayout::Mono),
        );
        clip.audio_components.push(edit);
        track.add_clip(clip).expect("add clip");
        let mut program = AudioProgram::for_tracks([track.id]);
        program.add_processing_scope(scope);

        assert_eq!(
            program.validate(&[track], &[], AudioChannelLayout::Stereo),
            Err(AudioAuthoringError::ChannelMappingDestinationMismatch(
                edit_id
            ))
        );
    }

    #[test]
    fn instantaneous_bus_cycle_is_rejected() {
        let track = Track::new_audio("Audio");
        let mut program = AudioProgram::for_tracks([track.id]);
        let first = MixBusId::new();
        let second = MixBusId::new();
        program.buses.extend([
            AudioMixBus {
                id: first,
                name: "First".to_owned(),
                strip: AudioChannelStrip::default(),
            },
            AudioMixBus {
                id: second,
                name: "Second".to_owned(),
                strip: AudioChannelStrip::default(),
            },
        ]);
        program.routes.extend([
            AudioRoute::new(
                AudioRouteSource::Bus {
                    bus_id: first,
                    port: AudioChannelStripOutputPort::PostMute,
                },
                AudioRouteDestination::Bus(second),
            ),
            AudioRoute::new(
                AudioRouteSource::Bus {
                    bus_id: second,
                    port: AudioChannelStripOutputPort::PostMute,
                },
                AudioRouteDestination::Bus(first),
            ),
        ]);
        assert_eq!(
            program.validate(&[track], &[], AudioChannelLayout::Stereo),
            Err(AudioAuthoringError::RouteCycle)
        );
    }

    #[test]
    fn sidechain_dependencies_participate_in_complete_routing_cycle_validation() {
        let track = Track::new_audio("Audio");
        let mut program = AudioProgram::for_tracks([track.id]);
        let processor = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
        let processor_id = processor.id;
        program
            .track_channels
            .get_mut(&track.id)
            .expect("Track channel")
            .strip
            .pre_fader
            .processors
            .push(processor);
        let bus_id = MixBusId::new();
        program.buses.push(AudioMixBus {
            id: bus_id,
            name: "Detector".to_owned(),
            strip: AudioChannelStrip::default(),
        });
        program.routes.push(AudioRoute::new(
            AudioRouteSource::Track {
                track_id: track.id,
                port: AudioChannelStripOutputPort::PostMute,
            },
            AudioRouteDestination::Bus(bus_id),
        ));
        program.sidechain_routes.push(AudioProcessorSidechainRoute::new(
            AudioRouteSource::Bus {
                bus_id,
                port: AudioChannelStripOutputPort::PostMute,
            },
            processor_id,
            "detector",
        ));

        assert_eq!(
            program.validate(&[track], &[], AudioChannelLayout::Stereo),
            Err(AudioAuthoringError::RouteCycle)
        );
    }
    fn processor_output_author_fixture() -> (Sequence, AudioProcessorInstanceId) {
        let mut sequence = Sequence::new("raw processor author fixture");
        let track = sequence.audio_tracks[0].id;
        let processor = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
        let id = processor.id;
        sequence
            .audio_program
            .track_channels
            .get_mut(&track)
            .unwrap()
            .strip
            .pre_fader
            .processors
            .push(processor);
        sequence.audio_program.routes.push(AudioRoute::new(
            AudioRouteSource::ProcessorOutput {
                processor_id: id,
                port: AudioProcessorOutputPort::Auxiliary { bus_key: "definition.output".into() },
            },
            AudioRouteDestination::Output(sequence.audio_program.outputs[0].id),
        ));
        (sequence, id)
    }

    #[test]
    fn generated_note_routes_follow_rack_order_and_share_pcm_and_sidechain_cycles() {
        let (mut sequence, source_id) = processor_output_author_fixture();
        let target = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
        let target_id = target.id;
        let track = sequence.audio_tracks[0].id;
        let program = &mut sequence.audio_program;
        program
            .track_channels
            .get_mut(&track)
            .unwrap()
            .strip
            .pre_fader
            .processors
            .push(target);
        program.note_routes.push(AudioProcessorNoteRoute {
            id: AudioRouteId::new(),
            source_id,
            output_port_key: "example.note-output".to_owned(),
            target_id,
            input_port_key: "example.note-input".to_owned(),
            enabled: true,
        });
        let validate = |sequence: &Sequence| {
            sequence.audio_program.validate(
                &sequence.audio_tracks,
                &sequence.audio_roles,
                sequence.settings.audio_channel_layout,
            )
        };
        validate(&sequence).unwrap();
        let mut reversed = sequence.clone();
        reversed
            .audio_program
            .track_channels
            .get_mut(&track)
            .unwrap()
            .strip
            .pre_fader
            .processors
            .swap(0, 1);
        assert_eq!(validate(&reversed), Err(AudioAuthoringError::RouteCycle));

        let mut fork = sequence.clone();
        fork.fork_author_identities_for_sequence_duplicate();
        validate(&fork).unwrap();
        let forked = &fork.audio_program.note_routes[0];
        let original = &sequence.audio_program.note_routes[0];
        assert_ne!(forked.id, original.id);
        assert_ne!(forked.source_id, source_id);
        assert_ne!(forked.target_id, target_id);
        assert_eq!(forked.output_port_key, original.output_port_key);
        assert_eq!(forked.input_port_key, original.input_port_key);
        let reopened: AudioProgram =
            serde_json::from_value(serde_json::to_value(&fork.audio_program).unwrap()).unwrap();
        assert_eq!(reopened.note_routes, fork.audio_program.note_routes);

        let target = sequence
            .audio_program
            .track_channels
            .get_mut(&track)
            .unwrap()
            .strip
            .pre_fader
            .processors
            .remove(1);
        let bus_id = MixBusId::new();
        let mut strip = AudioChannelStrip::default();
        strip.pre_fader.processors.push(target);
        sequence
            .audio_program
            .buses
            .push(AudioMixBus { id: bus_id, name: "target".into(), strip });
        validate(&sequence).unwrap();
        let inspect = |sequence: &Sequence| {
            crate::inspect_audio_mix_bus(sequence, bus_id)
                .map(|inspection| {
                    (
                        inspection.connected_route_count(),
                        inspection.can_disconnect_and_remove(),
                    )
                })
                .unwrap()
        };
        assert_eq!(inspect(&sequence), (1, true));
        sequence.audio_tracks[0].is_locked = true;
        assert_eq!(inspect(&sequence), (1, false));
        sequence.audio_tracks[0].is_locked = false;
        let mut disconnected = sequence.clone();
        crate::apply_audio_routing_edit(
            &mut disconnected,
            &crate::AudioRoutingEditRequest {
                edit: crate::AudioRoutingEdit::RemoveBus {
                    bus_id,
                    policy: crate::AudioBusRemovalPolicy::Disconnect,
                },
            },
        )
        .unwrap();
        assert!(disconnected.audio_program.note_routes.is_empty());
        let return_bus = MixBusId::new();
        sequence.audio_program.buses.push(AudioMixBus {
            id: return_bus,
            name: "sidechain return".into(),
            strip: AudioChannelStrip::default(),
        });
        sequence.audio_program.routes.push(AudioRoute::new(
            AudioRouteSource::Bus {
                bus_id,
                port: AudioChannelStripOutputPort::PreFader,
            },
            AudioRouteDestination::Bus(return_bus),
        ));
        validate(&sequence).unwrap();
        sequence.audio_program.sidechain_routes.push(AudioProcessorSidechainRoute::new(
            AudioRouteSource::Bus {
                bus_id: return_bus,
                port: AudioChannelStripOutputPort::PreFader,
            },
            source_id,
            "detector",
        ));
        assert_eq!(validate(&sequence), Err(AudioAuthoringError::RouteCycle));
        sequence.audio_program.remove_track(track);
        assert!(sequence.audio_program.note_routes.is_empty());
    }

    #[test]
    fn processor_output_author_sources_resolve_only_track_bus_and_reject_stage_cycles() {
        let (sequence, id) = processor_output_author_fixture();
        sequence
            .validate_author_contract(&mondrian_core::ProjectColorEnvironment::default())
            .unwrap();
        let track = sequence.audio_tracks[0].id;
        let source = sequence.audio_program.routes.last().unwrap().source.clone();
        let candidates = crate::inspect_audio_route_candidates(&sequence).unwrap();
        assert!(candidates.allows_addition(
            source.clone(),
            AudioRouteDestination::Output(sequence.audio_program.outputs[0].id)
        ));
        assert!(!candidates.allows_processor_sidechain_addition(source.clone(), id));
        let mut cycle = sequence.clone();
        cycle.audio_program.sidechain_routes.push(AudioProcessorSidechainRoute::new(
            source.clone(),
            id,
            "detector",
        ));
        assert_eq!(
            cycle.audio_program.validate(
                &cycle.audio_tracks,
                &cycle.audio_roles,
                cycle.settings.audio_channel_layout
            ),
            Err(AudioAuthoringError::RouteCycle)
        );
        for owner in [0, 1] {
            let mut invalid = sequence.clone();
            let processor = invalid
                .audio_program
                .track_channels
                .get_mut(&track)
                .unwrap()
                .strip
                .pre_fader
                .processors
                .remove(0);
            if owner == 0 {
                let mut scope = AudioProcessingScope::identity();
                scope.processors.processors.push(processor);
                invalid.audio_program.processing_scopes.push(scope);
            } else {
                invalid.audio_program.outputs[0].strip.pre_fader.processors.push(processor);
            }
            assert_eq!(
                invalid.audio_program.validate(
                    &invalid.audio_tracks,
                    &invalid.audio_roles,
                    invalid.settings.audio_channel_layout
                ),
                Err(AudioAuthoringError::InvalidProcessorOutputSource(id))
            );
            assert!(crate::inspect_audio_route_candidates(&invalid).is_err());
        }
        let mut locked = sequence;
        locked.audio_tracks[0].is_locked = true;
        assert!(
            !crate::inspect_audio_route_candidates(&locked).unwrap().allows_addition(
                source,
                AudioRouteDestination::Output(locked.audio_program.outputs[0].id)
            )
        );
    }

    #[test]
    fn processor_output_strong_references_reject_single_delete_but_whole_track_prunes_and_duplicate_rekeys(
    ) {
        let (mut sequence, id) = processor_output_author_fixture();
        let track = sequence.audio_tracks[0].id;
        let before = sequence.clone();
        let request = crate::AudioProcessorRackEditRequest {
            address: crate::AudioProcessorRackAddress::ChannelStrip {
                owner: AudioChannelStripOwner::Track { track_id: track },
                rack: crate::AudioChannelStripRack::PreFader,
            },
            edit: crate::AudioProcessorRackEdit::Remove { processor_id: id },
        };
        assert!(crate::apply_audio_processor_rack_edit(&mut sequence, &request).is_err());
        assert_eq!(sequence, before);
        let mut duplicate = sequence.clone();
        duplicate.fork_author_identities_for_sequence_duplicate();
        duplicate
            .validate_author_contract(&mondrian_core::ProjectColorEnvironment::default())
            .unwrap();
        let new_id = duplicate
            .audio_program
            .track_channels
            .get(&duplicate.audio_tracks[0].id)
            .unwrap()
            .strip
            .pre_fader
            .processors[0]
            .id;
        assert_ne!(new_id, id);
        assert!(
            matches!(&duplicate.audio_program.routes.last().unwrap().source, AudioRouteSource::ProcessorOutput { processor_id, port: AudioProcessorOutputPort::Auxiliary { bus_key } } if *processor_id == new_id && bus_key == "definition.output")
        );
        // A raw producer on a Bus is a strong Bus dependency even without a
        // legacy Bus source route; both original deletion policies still apply.
        let mut bus_sequence = before.clone();
        let producer = bus_sequence
            .audio_program
            .track_channels
            .get_mut(&track)
            .unwrap()
            .strip
            .pre_fader
            .processors
            .remove(0);
        let bus_id = MixBusId::new();
        let mut strip = AudioChannelStrip::default();
        strip.pre_fader.processors.push(producer);
        bus_sequence.audio_program.buses.push(AudioMixBus {
            id: bus_id,
            name: "producer bus".into(),
            strip,
        });
        bus_sequence
            .validate_author_contract(&mondrian_core::ProjectColorEnvironment::default())
            .unwrap();
        let saved = bus_sequence.clone();
        let request = |policy| crate::AudioRoutingEditRequest {
            edit: crate::AudioRoutingEdit::RemoveBus { bus_id, policy },
        };
        assert!(
            matches!(crate::apply_audio_routing_edit(&mut bus_sequence, &request(crate::AudioBusRemovalPolicy::RejectIfConnected)), Err(crate::AudioRoutingEditError::BusConnected { bus_id: actual, route_count: 1 }) if actual == bus_id)
        );
        assert_eq!(bus_sequence, saved);
        crate::apply_audio_routing_edit(
            &mut bus_sequence,
            &request(crate::AudioBusRemovalPolicy::Disconnect),
        )
        .unwrap();
        assert!(bus_sequence.audio_program.buses.is_empty());
        assert!(!bus_sequence.audio_program.routes.iter().any(|route| matches!(&route.source, AudioRouteSource::ProcessorOutput { processor_id, .. } if *processor_id == id)));
        bus_sequence
            .validate_author_contract(&mondrian_core::ProjectColorEnvironment::default())
            .unwrap();
        sequence.add_audio_track();
        sequence.remove_audio_track(track).unwrap();
        sequence
            .validate_author_contract(&mondrian_core::ProjectColorEnvironment::default())
            .unwrap();
        assert!(!sequence.audio_program.routes.iter().any(|route| matches!(&route.source, AudioRouteSource::ProcessorOutput { processor_id, .. } if *processor_id == id)));
    }
}
