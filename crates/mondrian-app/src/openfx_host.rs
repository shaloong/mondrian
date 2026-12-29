//! Supervised Float32 OpenFX filter execution for one selected native binary.

mod curves;
mod description;
mod parametric;
pub(crate) use description::group_layout::preorder as openfx_group_preorder;
pub use description::group_layout::{OpenFxParameterGroup, OpenFxParameterLayoutItem};
pub(crate) use parametric::MAX_POINTS as MAX_PARAMETRIC_CONTROL_POINTS;
mod float_samples;
#[cfg(test)]
pub(crate) use description::clips::fixture as openfx_description_clips_fixture;
#[cfg(test)]
use description::{describe_in_worker, DescribeRequest, DescribeResponse};
pub use description::{
    describe_openfx_filter, describe_openfx_filter_with_checkpoint, describe_openfx_generator,
    describe_openfx_selected, run_openfx_catalog_describe_worker, run_openfx_describe_worker,
    OpenFxClipComponent, OpenFxClipDescription, OPENFX_CATALOG_DESCRIBE_WORKER_ARGUMENT,
};
pub(crate) use description::{
    observe_openfx_catalog_with_declarations, observe_openfx_with_checkpoint,
    observe_selected_openfx_with_checkpoint, OpenFxDeclaredCpuContexts, OpenFxDescribeNotices,
    OpenFxDescriptionObservation,
};
mod overlay;
mod parametric_background;
pub use parametric_background::{OpenFxParametricBackgroundView, OpenFxParametricRaster};
mod resident;

/// Processing wire advertised by the packaged OpenFX companion.
pub const OPENFX_RESIDENT_PROTOCOL_VERSION: u16 = resident::VERSION;
pub(crate) use overlay::OverlayParameterChange;
pub use overlay::{
    OverlayCommand, OverlayGeometry, OverlayInput, OverlayKeyEditGroup, OverlayKeyPhase,
    OverlayParameterEdit, OverlayPen, OverlayPenPhase, OverlayResult,
};
#[cfg(test)]
pub(crate) use resident::class_has_live_instance;
pub(crate) use resident::image_input::{native_input_domain, native_source_y, source_geometry};
pub(crate) use resident::image_scratch::OpenFxImageScratch;
#[cfg(test)]
pub(crate) use resident::refuse_next_packet_allocation;
pub(crate) use resident::source_input::{
    graph_error as map_openfx_input_error, ImageBackingAdmission as OpenFxImageBackingAdmission,
    InputBounds as OpenFxInputBounds, InputClip as OpenFxInputClip,
    InputGeometry as OpenFxInputGeometry, InputPreparation as OpenFxInputPreparation,
    InputRequest as OpenFxInputRequest, RenderOwner as OpenFxRenderOwner,
    ResolvedInput as OpenFxResolvedInput,
};
pub(crate) use resident::OpenFxInstanceWait;
pub(crate) use resident::OpenFxKeyEdit;
#[cfg(any(test, feature = "validation"))]
pub use resident::{
    diagnose_openfx_output_materialization, OpenFxChildRenderDiagnostic, OpenFxChildRenderPhase,
    OpenFxNativeRenderPhase, OpenFxRenderDiagnostic, OpenFxRenderPhase,
};
#[cfg(test)]
pub(crate) use resident::{measure_graph_image, refuse_next_full_image_target};
pub use resident::{
    run_openfx_resident_worker, OpenFxFilterSession, OpenFxRenderObservation,
    OPENFX_RESIDENT_WORKER_ARGUMENT,
};
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub(crate) use resident::{OpenClOutputOffer, OpenClRendererOutput};
pub(crate) use resident::{
    OpenFxExecutionProfile, OpenFxFrameTransport, OpenFxImageDelivery, OpenFxOverlayRaster,
    OpenFxSessionRequest, OpenFxStartup, TransitionInputRanges as OpenFxTransitionInputRanges,
};
pub use resident::{
    OpenFxImageLayout, OpenFxInputLayout, OpenFxInputPort, OpenFxInputRange, OpenFxOutputDomain,
    OpenFxProducedImage,
};
pub use resident::{
    OpenFxNativeFrameIdentity, OpenFxOverlayCompletion, OpenFxOverlayFeedback, OpenFxOverlayFrame,
    OpenFxPrivateStateProposal,
};

use mondrian_effects::EffectProjectGeometry;
use std::collections::BTreeMap;
use std::ffi::{c_char, c_int, c_void, CString};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(test)]
use std::process::Stdio;
#[cfg(test)]
use std::thread;
use std::time::{Duration, Instant};

use memmap2::MmapOptions;
use serde::{de::DeserializeOwned, Deserialize, Serialize};

#[cfg(test)]
use crate::openfx_adapter::resolve_openfx_binary;
use crate::openfx_adapter::{
    resolve_openfx_bundle, sha256_file, OpenFxBinaryInspection, OpenFxDiscoveryError,
    OpenFxPluginDescriptor, VerifiedBinaryContent,
};

/// Hidden product executable mode for selected filter description.
pub const OPENFX_DESCRIBE_WORKER_ARGUMENT: &str = "--internal-openfx-describe-v2";
const REQUEST_ENV: &str = "MONDRIAN_INTERNAL_OPENFX_DESCRIBE_REQUEST";
const RESPONSE_ENV: &str = "MONDRIAN_INTERNAL_OPENFX_DESCRIBE_RESPONSE";
include!(concat!(env!("OUT_DIR"), "/openfx_raster_limits.rs"));
// The extent bounds a single Float32 raster. Allocation still needs the
// existing execution owner's grant for the complete working set.
const MAX_FRAME_BYTES: usize =
    MAX_FRAME_AXIS as usize * MAX_FRAME_AXIS as usize * size_of::<[f32; 4]>();
// These staging buffer counts match render.h.
#[cfg(test)]
const METAL_STAGING_BUFFERS: usize = 2;
const OPENCL_STAGING_BUFFERS: usize = 3;
const MAX_PARAMETERS: usize = 4096;
pub(crate) const MAX_OPENFX_BYTES_KEYS: usize = 1024;
const MAX_PARAMETER_NAME_BYTES: usize = 256;
// Help text can contain multiline descriptions and operation tables. Keep its
// byte limit independent of identifiers and enforce it on both IPC endpoints.
const MAX_PARAMETER_HINT_BYTES: usize = 4 * 1024;
const DEADLINE: Duration = Duration::from_secs(30);
const MAX_WORKER_REQUEST_BYTES: usize = 2 * 1024 * 1024;
const MAX_WORKER_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum UTF-8 bytes in one native String value, excluding its terminating NUL.
pub const OPENFX_MAX_STRING_BYTES: usize = 64 * 1024;
const MAX_PARAMETER_STRING_BYTES: usize = MAX_WORKER_REQUEST_BYTES / 2;

/// An OFX parameter value supported by the current CPU filter host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum OpenFxParameterValue<Bytes = mondrian_core::ParameterBytes> {
    /// A finite OFX Double parameter value.
    Double(f64),
    /// Exact ordered SDK components of an OFX Double2 parameter.
    Double2([f64; 2]),
    /// Exact ordered SDK components of an OFX Double3 parameter.
    Double3([f64; 3]),
    /// Exact ordered SDK components of an OFX Rgb parameter.
    Rgb([f64; 3]),
    /// Exact ordered SDK components of an OFX Rgba parameter.
    Rgba([f64; 4]),
    /// Exact ordered SDK components of an OFX Integer2 parameter.
    Integer2([i32; 2]),
    /// Exact ordered SDK components of an OFX Integer3 parameter.
    Integer3([i32; 3]),
    /// An OFX Boolean parameter value.
    Boolean(bool),
    /// An exact signed 32-bit OFX Integer parameter value.
    Integer(i32),
    /// Original zero-based OFX Choice index, independent of UI ordering.
    Choice(i32),
    /// Stable OFX StrChoice enum string, independent of labels and UI order.
    StrChoice(String),
    /// Exact UTF-8 contents of an OFX String control, including empty values.
    String(String),
    /// Opaque UTF-8 state carried by a static OFX Custom parameter.
    Custom(String),
    /// Opaque static parameter data. Metadata IPC supplies a file span here.
    Bytes(Bytes),
    /// A fixed set of ordered, double-precision transfer curves.
    ParametricCurves(mondrian_core::ParametricCurves),
}

pub(crate) const MAX_STR_CHOICE_KEY_BYTES: usize = 256;
const NATIVE_PARAMETER_PARAMETRIC: c_int = 17;
pub(crate) const MAX_CHOICE_OPTIONS: u16 = 4096;

fn valid_str_choice_key(key: &str) -> bool {
    key.len() <= MAX_STR_CHOICE_KEY_BYTES
        && !key.trim().is_empty()
        && !key.chars().any(char::is_control)
}

impl<Bytes> OpenFxParameterValue<Bytes> {
    pub(crate) fn valid_parameter_edit(&self) -> bool {
        match self {
            Self::StrChoice(key) => valid_str_choice_key(key),
            Self::String(text) | Self::Custom(text) => {
                text.len() <= OPENFX_MAX_STRING_BYTES && !text.contains('\0')
            }
            Self::Bytes(_) => true,
            Self::ParametricCurves(curves) => parametric::admits(curves),
            _ => self.valid_numeric_wire_value(),
        }
    }

    fn from_native_numeric(kind: c_int, [a, b, c, d]: [f64; 4]) -> Option<Self> {
        let value = match kind {
            1 => Self::Double(a),
            2 if a == 0.0 || a == 1.0 => Self::Boolean(a == 1.0),
            3 => Self::Integer(checked_openfx_integer(a)?),
            4 => Self::Choice(checked_openfx_integer(a)?),
            7 => Self::Double2([a, b]),
            8 => Self::Double3([a, b, c]),
            9 => Self::Rgb([a, b, c]),
            10 => Self::Rgba([a, b, c, d]),
            11 => Self::Integer2([checked_openfx_integer(a)?, checked_openfx_integer(b)?]),
            12 => Self::Integer3([
                checked_openfx_integer(a)?,
                checked_openfx_integer(b)?,
                checked_openfx_integer(c)?,
            ]),
            _ => return None,
        };
        value.valid_numeric_wire_value().then_some(value)
    }

    pub(crate) fn valid_numeric_wire_value(&self) -> bool {
        match self {
            Self::Boolean(_) => true,
            Self::Choice(index) => *index >= 0,
            _ => self.numeric_layout().is_some_and(|(arity, _)| {
                self.native_fields().1[..arity].iter().all(|value| value.is_finite())
            }),
        }
    }

    fn native_fields(&self) -> (c_int, [f64; 4]) {
        match self {
            Self::Double(value) => (1, [*value, 0.0, 0.0, 0.0]),
            Self::Boolean(value) => (2, [f64::from(*value as u8), 0.0, 0.0, 0.0]),
            Self::Integer(value) => (3, [f64::from(*value), 0.0, 0.0, 0.0]),
            Self::Choice(value) => (4, [f64::from(*value), 0.0, 0.0, 0.0]),
            Self::StrChoice(_) => (5, [0.0; 4]),
            Self::String(_) => (6, [0.0; 4]),
            Self::Custom(_) => (13, [0.0; 4]),
            Self::Bytes(_) => (14, [0.0; 4]),
            Self::ParametricCurves(_) => (NATIVE_PARAMETER_PARAMETRIC, [0.0; 4]),
            Self::Double2([x, y]) => (7, [*x, *y, 0.0, 0.0]),
            Self::Double3([x, y, z]) => (8, [*x, *y, *z, 0.0]),
            Self::Rgb([r, g, b]) => (9, [*r, *g, *b, 0.0]),
            Self::Rgba(value) => (10, *value),
            Self::Integer2([x, y]) => (11, [f64::from(*x), f64::from(*y), 0.0, 0.0]),
            Self::Integer3([x, y, z]) => (12, [f64::from(*x), f64::from(*y), f64::from(*z), 0.0]),
        }
    }

    pub(super) fn numeric_layout(&self) -> Option<(usize, bool)> {
        match self {
            Self::Double(_) => Some((1, false)),
            Self::Integer(_) => Some((1, true)),
            Self::Double2(_) => Some((2, false)),
            Self::Double3(_) | Self::Rgb(_) => Some((3, false)),
            Self::Rgba(_) => Some((4, false)),
            Self::Integer2(_) => Some((2, true)),
            Self::Integer3(_) => Some((3, true)),
            Self::Boolean(_)
            | Self::Choice(_)
            | Self::StrChoice(_)
            | Self::String(_)
            | Self::Custom(_)
            | Self::Bytes(_)
            | Self::ParametricCurves(_) => None,
        }
    }
}

/// Bytes capability reserved at native session startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OpenFxBytesSupport {
    Disabled,
    Static,
    Animated,
}

/// Temporal authority supplied with an OpenFX parameter value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum OpenFxParameterQueryMode {
    /// The supplied value is constant over the parameter time domain.
    Constant {},
    /// Only the requested render frame has been evaluated; no curve is supplied.
    CurrentFrame {},
    /// Host-derived scalar Double f(t) = t in the native Effect-input frame grid.
    /// This source has no authored keys and does not apply Clip/media retiming.
    IdentityTime {},
    /// Execution-only host progress function, clamped to 0..1. The exact
    /// current author ratio is anchored on its native Sequence frame; duration
    /// is projected once to that same grid. There are no authored keys.
    TransitionProgress {
        at_frame: f64,
        duration_frames: f64,
        progress: f64,
    },
    /// Frozen canonical author property on the SDK's frame time grid.
    Curve {
        /// Complete author curve, including sparse compound channels.
        property: Box<mondrian_core::AnimatedProperty>,
        /// Exact sequence frames per author second.
        time_scale: mondrian_core::TimeScale,
    },
    /// Typed binary curve. The resident worker uses the read-only attachment.
    #[serde(skip)]
    HeldBytes {
        curve: std::sync::Arc<mondrian_effects::effect::EffectBinaryCurve>,
        time_scale: mondrian_core::TimeScale,
    },
}

/// One immutable execution binding, distinct from descriptor animation capability.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenFxParameterBinding {
    /// Typed value at the requested render frame.
    pub value: OpenFxParameterValue,
    /// Evidence governing queries outside that frame.
    pub query_mode: OpenFxParameterQueryMode,
}

impl OpenFxParameterBinding {
    pub(crate) fn transition_progress(at_frame: f64, duration_frames: f64, progress: f64) -> Self {
        Self {
            value: OpenFxParameterValue::Double(progress),
            query_mode: OpenFxParameterQueryMode::TransitionProgress {
                at_frame,
                duration_frames,
                progress,
            },
        }
    }
    /// Bind a value which is known to be constant across time.
    pub fn constant(value: OpenFxParameterValue) -> Self {
        Self {
            value,
            query_mode: OpenFxParameterQueryMode::Constant {},
        }
    }

    /// Bind one evaluated frame without claiming values at other times.
    pub fn current_frame(value: OpenFxParameterValue) -> Self {
        Self {
            value,
            query_mode: OpenFxParameterQueryMode::CurrentFrame {},
        }
    }

    /// Bind host frame time. The worker derives every value from its query time;
    /// this binding carries neither an author curve nor a separately stored clock.
    pub fn identity_time() -> Self {
        Self {
            value: OpenFxParameterValue::Double(0.0),
            query_mode: OpenFxParameterQueryMode::IdentityTime {},
        }
    }

    /// Bind a complete curve. The worker derives the current value from Core;
    /// the supplied value declares the SDK type and is not curve authority.
    pub fn curve(
        value: OpenFxParameterValue,
        property: mondrian_core::AnimatedProperty,
        time_scale: mondrian_core::TimeScale,
    ) -> Self {
        Self {
            value,
            query_mode: OpenFxParameterQueryMode::Curve {
                property: Box::new(property),
                time_scale,
            },
        }
    }
}

/// Numeric bounds for one component, in the SDK's original component order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenFxNumericChannel {
    /// Lowest accepted component value.
    pub minimum: f64,
    /// Highest accepted component value.
    pub maximum: f64,
    /// Suggested slider lower bound.
    pub display_minimum: f64,
    /// Suggested slider upper bound.
    pub display_maximum: f64,
}

/// Native presentation and path intent declared by the SDK String descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", from = "OpenFxStringModeWire")]
pub enum OpenFxStringMode {
    /// An editable single-line value.
    SingleLine,
    /// An editable multiline value.
    MultiLine,
    /// A file path, which may name an existing input or a new destination.
    FilePath {
        /// Whether the SDK requires the selected file to exist.
        must_exist: bool,
    },
    /// A directory path, which may name an existing or new directory.
    DirectoryPath {
        /// Whether the SDK requires the selected directory to exist.
        must_exist: bool,
    },
    /// A label that the plugin may update but the user must not edit.
    Label,
    /// An SDK rich-text value whose markup must be preserved.
    RichTextFormat,
}

// Empty struct variants make internally tagged modes reject surplus fields;
// Serde's unit variants otherwise accept them even with deny_unknown_fields.
#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
enum OpenFxStringModeWire {
    SingleLine {},
    MultiLine {},
    FilePath { must_exist: bool },
    DirectoryPath { must_exist: bool },
    Label {},
    RichTextFormat {},
}

impl From<OpenFxStringModeWire> for OpenFxStringMode {
    fn from(mode: OpenFxStringModeWire) -> Self {
        match mode {
            OpenFxStringModeWire::SingleLine {} => Self::SingleLine,
            OpenFxStringModeWire::MultiLine {} => Self::MultiLine,
            OpenFxStringModeWire::FilePath { must_exist } => Self::FilePath { must_exist },
            OpenFxStringModeWire::DirectoryPath { must_exist } => {
                Self::DirectoryPath { must_exist }
            }
            OpenFxStringModeWire::Label {} => Self::Label,
            OpenFxStringModeWire::RichTextFormat {} => Self::RichTextFormat,
        }
    }
}

/// Admitted interpretation of an OpenFX Double control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenFxDoubleType {
    /// A dimensionless scalar.
    Plain,
    /// A multiplicative scale.
    Scale,
    /// An unwrapped scalar angle; native values are always degrees.
    Angle,
    /// A two-dimensional size in canonical coordinates.
    Xy,
    /// A two-dimensional absolute position in canonical coordinates.
    XyAbsolute,
    /// A size along the canonical horizontal axis.
    X,
    /// A position along the canonical horizontal axis.
    XAbsolute,
    /// A size along the canonical vertical axis.
    Y,
    /// A position along the canonical vertical axis.
    YAbsolute,
    /// A duration or offset in fractional frames.
    Time,
    /// A fractional frame coordinate relative to the start of the effect.
    AbsoluteTime,
    /// Legacy size in project-relative horizontal units.
    NormalisedX,
    /// Legacy position in project-relative horizontal units.
    NormalisedXAbsolute,
    /// Legacy size in project-relative vertical units.
    NormalisedY,
    /// Legacy position in project-relative vertical units.
    NormalisedYAbsolute,
    /// Legacy two-dimensional size in project-relative units.
    NormalisedXy,
    /// Legacy two-dimensional position in project-relative units.
    NormalisedXyAbsolute,
}

impl OpenFxDoubleType {
    pub(crate) const fn spatial_axes(self) -> Option<&'static [usize]> {
        match self {
            Self::X | Self::XAbsolute => Some(&[0]),
            Self::Y | Self::YAbsolute => Some(&[1]),
            Self::Xy | Self::XyAbsolute => Some(&[0, 1]),
            Self::Plain
            | Self::Scale
            | Self::Angle
            | Self::Time
            | Self::AbsoluteTime
            | Self::NormalisedX
            | Self::NormalisedXAbsolute
            | Self::NormalisedY
            | Self::NormalisedYAbsolute
            | Self::NormalisedXy
            | Self::NormalisedXyAbsolute => None,
        }
    }

    const fn required_arity(self) -> Option<usize> {
        match self {
            Self::X
            | Self::XAbsolute
            | Self::Y
            | Self::YAbsolute
            | Self::Time
            | Self::AbsoluteTime
            | Self::NormalisedX
            | Self::NormalisedXAbsolute
            | Self::NormalisedY
            | Self::NormalisedYAbsolute => Some(1),
            Self::Xy | Self::XyAbsolute | Self::NormalisedXy | Self::NormalisedXyAbsolute => {
                Some(2)
            }
            Self::Plain | Self::Scale | Self::Angle => None,
        }
    }
}

/// Coordinate system of a modern canonical spatial parameter's declared default.
/// Legacy Normalised subtypes declare defaults in the same space as their
/// values and bounds and have no separate default-coordinate contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenFxSpatialDefaults {
    Canonical,
    Normalised,
}

pub use mondrian_effects::EffectProcessorChoiceOption as OpenFxChoiceOption;

/// A parameter admitted by the selected Float32 Filter host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenFxParameterDescription<Bytes = mondrian_core::ParameterBytes> {
    /// Stable identifier supplied to the OFX parameter suite.
    pub name: String,
    /// Plugin-provided display label.
    pub label: String,
    /// Plugin-provided usage hint.
    pub hint: String,
    /// Provider-declared default. Normalised spatial seeds require owner
    /// project geometry before becoming an instance default or author schema.
    pub default_value: OpenFxParameterValue<Bytes>,
    /// Choice options in original native index order; empty for other kinds.
    pub choices: Vec<OpenFxChoiceOption>,
    /// Definition-preferred interpolation for newly authored keys.
    pub preferred_interpolation: mondrian_core::automation::ParameterInterpolation,
    /// Semantic kind of a Double control.
    pub double_type: Option<OpenFxDoubleType>,
    /// Initial ruler marker visibility for a scalar AbsoluteTime parameter.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub show_time_marker: bool,
    /// Present only for spatial Double parameters.
    pub spatial_defaults: Option<OpenFxSpatialDefaults>,
    /// Required for String parameters and absent for every other kind.
    pub string_mode: Option<OpenFxStringMode>,
    /// Complete ordered numeric component bounds; empty for discrete controls.
    pub numeric_channels: Vec<OpenFxNumericChannel>,
    /// Optional authored-curve channel captions in native channel order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parametric_channel_labels: Vec<String>,
    /// Declares a parameter-space Interact background. Never carries a native pointer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parametric_background: bool,
    /// Whether this parameter permits authored animation.
    pub can_animate: bool,
    /// Whether the plugin marks this parameter hidden.
    pub secret: bool,
    /// Whether the plugin declares this value part of its saved parameter set.
    pub persistent: bool,
    /// Whether the plugin initially enables this parameter.
    pub enabled: bool,
}

pub(crate) const OPENFX_RETIMER_SOURCE_TIME: &str = "SourceTime";
pub(crate) const OPENFX_TRANSITION_PROGRESS: &str = "Transition";

/// Context retained by the immutable selection and both supervised protocols.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenFxContext {
    /// One current image is supplied as Source.
    #[default]
    Filter,
    /// No Source image is supplied; Output uses the explicit execution canvas.
    Generator,
    /// One Source image with host-controlled source-frame mapping.
    Retimer,
    /// Two declared inputs on the owning Sequence clock, with host progress.
    Transition,
    /// Arbitrary declared Clip connections supplied by an explicit host layout.
    General,
}
impl OpenFxContext {
    /// Select the legacy Source ABI, not the number of connected named images.
    pub(crate) const fn has_source(self) -> bool {
        matches!(self, Self::Filter | Self::Retimer)
    }

    fn validate_host_bindings(
        self,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
    ) -> Result<(), OpenFxHostError> {
        for (name, binding) in parameters {
            if matches!(
                binding.query_mode,
                OpenFxParameterQueryMode::TransitionProgress { .. }
            ) && (self != Self::Transition || name != OPENFX_TRANSITION_PROGRESS)
            {
                return Err(invalid(
                    "host progress function requires the Transition pseudo-parameter",
                ));
            }
        }
        if self == Self::Retimer
            && !matches!(
                parameters.get(OPENFX_RETIMER_SOURCE_TIME).map(|binding| &binding.value),
                Some(OpenFxParameterValue::Double(_))
            )
        {
            return Err(invalid(
                "Retimer requires an explicit scalar host SourceTime binding",
            ));
        }
        if self == Self::Transition
            && !matches!(
                parameters.get(OPENFX_TRANSITION_PROGRESS).map(|binding| &binding.value),
                Some(OpenFxParameterValue::Double(value)) if value.is_finite() && (0.0..=1.0).contains(value)
            )
        {
            return Err(invalid(
                "Transition requires explicit bounded scalar host progress",
            ));
        }
        Ok(())
    }

    const fn native(self) -> c_int {
        match self {
            Self::Filter => 0,
            Self::Generator => 1,
            Self::Retimer => 2,
            Self::Transition => 3,
            Self::General => 4,
        }
    }
}

#[cfg(test)]
mod context_tests {
    use super::*;

    #[test]
    fn metal_failures_are_distinct_from_plugin_rejection_and_backend_admission() {
        let metal = OpenFxRenderBackend::MetalBuffers;
        let cpu = OpenFxRenderBackend::Cpu;
        assert!(matches!(
            metal.render_rejection(METAL_STAGING_FAILED),
            OpenFxHostError::MetalStagingFailed
        ));
        assert!(matches!(
            metal.render_rejection(METAL_READBACK_FAILED),
            OpenFxHostError::MetalReadbackFailed
        ));
        for status in [5, NATIVE_GPU_REQUIRED] {
            assert!(matches!(
                metal.render_rejection(status),
                OpenFxHostError::WorkerFailed(_)
            ));
        }
        for status in [METAL_STAGING_FAILED, METAL_READBACK_FAILED] {
            assert!(matches!(
                cpu.render_rejection(status),
                OpenFxHostError::WorkerFailed(_)
            ));
        }
    }

    #[test]
    fn viewport_transient_refusals_follow_the_selected_backend_and_raster() {
        let viewport = 3840 * 2160 * std::mem::size_of::<[f32; 4]>();
        let metal_buffers = METAL_STAGING_BUFFERS * viewport;
        let opencl_buffers = OPENCL_STAGING_BUFFERS * viewport;
        let metal = OpenFxRenderBackend::MetalBuffers;
        let opencl = OpenFxRenderBackend::OpenClBuffers;
        let cpu = OpenFxRenderBackend::Cpu;

        assert!(metal.admits_viewport_transient(metal_buffers, viewport));
        assert!(metal.admits_viewport_transient(viewport, viewport));
        assert!(metal.admits_viewport_transient(viewport + viewport / 2, viewport));
        assert!(opencl.admits_viewport_transient(viewport + viewport / 2, viewport));
        assert!(opencl.admits_viewport_transient(2 * viewport + viewport / 2, viewport));
        assert!(!metal.admits_viewport_transient(viewport / 2, viewport));
        assert!(
            !metal.admits_viewport_transient(metal_buffers + std::mem::size_of::<f32>(), viewport)
        );
        assert!(opencl.admits_viewport_transient(opencl_buffers, viewport));
        assert!(!opencl.admits_viewport_transient(metal_buffers, viewport));
        assert!(!metal.admits_viewport_transient(opencl_buffers, viewport));
        assert!(!opencl.admits_viewport_transient(opencl_buffers - 1, viewport));
        assert!(cpu.admits_viewport_transient(1, viewport));
        assert!(cpu.admits_viewport_transient(9, viewport));
        assert!(cpu.admits_viewport_transient(MAX_FRAME_BYTES, viewport));
        assert!(!cpu.admits_viewport_transient(MAX_FRAME_BYTES + 1, viewport));
        assert!(!cpu.admits_viewport_transient(0, viewport));
    }

    #[test]
    fn selected_contexts_keep_wire_identity_and_require_host_retimer_time() {
        for (name, context, native, source) in [
            ("filter", OpenFxContext::Filter, 0, true),
            ("generator", OpenFxContext::Generator, 1, false),
            ("retimer", OpenFxContext::Retimer, 2, true),
            ("transition", OpenFxContext::Transition, 3, false),
            ("general", OpenFxContext::General, 4, false),
        ] {
            assert_eq!(serde_json::to_value(context).unwrap(), name);
            assert_eq!(
                serde_json::from_value::<OpenFxContext>(name.into()).unwrap(),
                context
            );
            assert_eq!(context.native(), native);
            assert_eq!(context.has_source(), source);
        }
        let mut bindings = BTreeMap::new();
        assert!(OpenFxContext::Filter.validate_host_bindings(&bindings).is_ok());
        assert!(OpenFxContext::Generator.validate_host_bindings(&bindings).is_ok());
        assert!(OpenFxContext::Retimer.validate_host_bindings(&bindings).is_err());
        bindings.insert(
            OPENFX_RETIMER_SOURCE_TIME.into(),
            OpenFxParameterBinding::identity_time(),
        );
        assert!(OpenFxContext::Retimer.validate_host_bindings(&bindings).is_ok());
        bindings.insert(
            OPENFX_RETIMER_SOURCE_TIME.into(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(false)),
        );
        assert!(OpenFxContext::Retimer.validate_host_bindings(&bindings).is_err());
    }

    #[test]
    fn transition_requires_host_scalar_progress_before_native_actions() {
        let mut bindings = BTreeMap::new();
        assert!(OpenFxContext::Transition.validate_host_bindings(&bindings).is_err());
        for value in [-0.01, f64::NAN, f64::INFINITY, 1.01] {
            bindings.insert(
                OPENFX_TRANSITION_PROGRESS.into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Double(value)),
            );
            assert!(OpenFxContext::Transition.validate_host_bindings(&bindings).is_err());
        }
        for value in [0.0, 0.375, 1.0] {
            bindings.insert(
                OPENFX_TRANSITION_PROGRESS.into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Double(value)),
            );
            assert!(OpenFxContext::Transition.validate_host_bindings(&bindings).is_ok());
        }
        bindings.insert(
            OPENFX_TRANSITION_PROGRESS.into(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(true)),
        );
        assert!(OpenFxContext::Transition.validate_host_bindings(&bindings).is_err());
    }
}

/// Frame order declared by one selected OpenFX image-effect context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenFxFrameOrder {
    /// Arbitrary order is correct.
    Independent,
    /// Final output needs one instance rendered from its first to last frame.
    Required,
    /// Arbitrary order is correct, with a preference for sequential execution.
    Preferred,
}

/// Class-wide instance and Render limits for the exact described context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenFxInstancePolicy {
    /// Only one instance of the class may be live.
    pub single: bool,
    /// Render invocations must be serialized across all instances.
    pub exclusive_render: bool,
}

impl OpenFxInstancePolicy {
    /// Independent owners can render concurrently using distinct instances.
    pub const fn permits_concurrent_instances(self) -> bool {
        !self.single && !self.exclusive_render
    }

    fn from_native(single: c_int, exclusive_render: c_int) -> Option<Self> {
        match (single, exclusive_render) {
            (0..=1, 0..=1) => Some(Self {
                single: single == 1,
                exclusive_render: exclusive_render == 1,
            }),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) const MULTI_INSTANCE_FIXTURE: Self = Self { single: false, exclusive_render: false };
}

/// One declared OpenFX button. It has no value in the project schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenFxButtonDescription {
    /// Native parameter name passed to the action.
    pub name: String,
    /// Inspector label.
    pub label: String,
    /// Optional plugin-provided help text.
    pub hint: String,
    /// Whether the button is hidden by the descriptor.
    pub secret: bool,
    /// Whether the button is enabled in the descriptor.
    pub enabled: bool,
}

/// Descriptor of one selected installed image-effect context.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenFxFilterDescription<Bytes = mondrian_core::ParameterBytes> {
    /// Identifier pinned by the prior binary inspection.
    pub identifier: String,
    /// Plugin-provided display name, with the identifier as fallback.
    pub label: String,
    /// Render ordering from the same selected DescribeInContext epoch.
    pub frame_order: OpenFxFrameOrder,
    /// Native instance and Render limits from that same descriptor.
    pub instance_policy: OpenFxInstancePolicy,
    /// The backend used to obtain this exact description and required for Render.
    pub backend: OpenFxRenderBackend,
    /// Parameters in the order declared by the plugin.
    pub parameters: Vec<OpenFxParameterDescription<Bytes>>,
    /// Buttons in declaration order, independent of author-owned values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buttons: Vec<OpenFxButtonDescription>,
    /// Ordered native parameter hierarchy from the same DescribeInContext.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_layout: Vec<OpenFxParameterLayoutItem>,
    /// Required copied inventory from the same description epoch, in declaration order.
    pub clips: Vec<OpenFxClipDescription>,
}

/// Canonical complete image value owned by Effects, including association.
pub use mondrian_effects::EffectFloatFrame;

/// Exact sequence facts lowered to the OpenFX double-valued frame contract.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenFxRenderTiming {
    /// Frame position supplied to the OFX render action.
    pub frame: f64,
    /// Sequence frames per second.
    pub frame_rate: f64,
    /// First frame available from this filter's source Clip.
    pub first_frame: f64,
    /// Last frame available from this filter's source Clip.
    pub last_frame: f64,
}

/// Inclusive, unit-step native frame range for one ordered worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenFxSequentialRange {
    pub(crate) first_frame: i64,
    pub(crate) last_frame: i64,
}

impl OpenFxSequentialRange {
    fn is_valid(self) -> bool {
        // Every integer frame in this range survives projection to OFX doubles.
        const MAX_EXACT_FRAME: i64 = 1 << 53;
        self.first_frame >= -MAX_EXACT_FRAME
            && self.first_frame <= self.last_frame
            && self.last_frame <= MAX_EXACT_FRAME
    }
}

/// Immutable frame-order authority for one native worker. A worker's mode
/// cannot change when it receives a different render time or opens an editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OpenFxRenderMode {
    Independent,
    Ordered(OpenFxSequentialRange),
    Interactive,
}

/// Device selection belongs to the resident execution owner, outside Project state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(i32)]
pub enum OpenFxRenderBackend {
    /// Normal CPU image handles.
    Cpu = 0,
    /// Metal buffers borrowed from a macOS resident.
    MetalBuffers = 1,
    /// OpenCL buffer objects borrowed from a resident GPU queue.
    OpenClBuffers = 2,
}

impl OpenFxRenderBackend {
    pub(crate) fn supports_profile(self, context: OpenFxContext, ordered: bool) -> bool {
        match self {
            Self::Cpu => true,
            Self::MetalBuffers | Self::OpenClBuffers => {
                context == OpenFxContext::Filter
                    && !ordered
                    && (self != Self::MetalBuffers || cfg!(target_os = "macos"))
            }
        }
    }

    #[cfg(test)]
    fn staging_buffers(self) -> usize {
        match self {
            Self::Cpu => 0,
            Self::MetalBuffers => METAL_STAGING_BUFFERS,
            Self::OpenClBuffers => OPENCL_STAGING_BUFFERS,
        }
    }

    fn device_staging_bytes(self, source: usize, output: usize) -> Option<usize> {
        let staging = source.max(output);
        match self {
            Self::Cpu => None,
            Self::MetalBuffers => staging.checked_add(output),
            Self::OpenClBuffers => staging.checked_add(output)?.checked_add(source),
        }
    }

    fn admits_viewport_transient(self, requested: usize, viewport: usize) -> bool {
        if requested == 0 {
            return false;
        }
        if self == Self::Cpu {
            return requested <= MAX_FRAME_BYTES;
        }
        if viewport > MAX_FRAME_BYTES || !viewport.is_multiple_of(size_of::<[f32; 4]>()) {
            return false;
        }
        // The fixed viewport publishes Float32. Its transient memory request
        // can describe either negotiated depth for each native device plane.
        let sizes = [viewport / 2, viewport];
        sizes.into_iter().any(|source| {
            sizes
                .into_iter()
                .any(|output| self.device_staging_bytes(source, output) == Some(requested))
        })
    }

    fn render_rejection(self, status: c_int) -> OpenFxHostError {
        match (self, status) {
            (_, 10) => OpenFxHostError::InteractiveFrameUnavailable,
            (Self::MetalBuffers, METAL_STAGING_FAILED) => OpenFxHostError::MetalStagingFailed,
            (Self::MetalBuffers, METAL_READBACK_FAILED) => OpenFxHostError::MetalReadbackFailed,
            (Self::OpenClBuffers, OPENCL_STAGING_FAILED) => OpenFxHostError::OpenClStagingFailed,
            (Self::OpenClBuffers, OPENCL_READBACK_FAILED) => OpenFxHostError::OpenClReadbackFailed,
            (_, NATIVE_GPU_REQUIRED) => OpenFxHostError::WorkerFailed(format!(
                "native status {status}: {NATIVE_GPU_REQUIRED_REASON}"
            )),
            _ => OpenFxHostError::WorkerFailed(format!("native status {status}")),
        }
    }
}

impl OpenFxRenderMode {
    fn validate(self) -> Result<(), OpenFxHostError> {
        match self {
            Self::Ordered(range) if !range.is_valid() => {
                Err(invalid("invalid ordered native frame range"))
            }
            _ => Ok(()),
        }
    }

    fn native(
        self,
        overlay: OpenFxOverlayMode,
        backend: OpenFxRenderBackend,
        callback_workers: u32,
        parameter_bytes_budget: usize,
        opencl_device: Option<OpenFxOpenClDevice>,
    ) -> Option<NativeSessionOptions> {
        // Discriminants match MondrianOpenFxRenderModeKind in render.h.
        let (kind, first_frame, last_frame) = match self {
            Self::Independent
                if overlay == OpenFxOverlayMode::Disabled
                    && backend == OpenFxRenderBackend::Cpu
                    && callback_workers == 1
                    && parameter_bytes_budget == 0 =>
            {
                return None;
            }
            Self::Independent => (0, 0, 0),
            Self::Ordered(range) => (1, range.first_frame, range.last_frame),
            Self::Interactive => (2, 0, 0),
        };
        let (vulkan_gl_device, dx12_adapter_luid) = match opencl_device {
            Some(OpenFxOpenClDevice::VulkanGl(device)) => (device, 0),
            Some(OpenFxOpenClDevice::Dx12(luid)) => (OpenFxVulkanDevice::default(), luid.get()),
            None => (OpenFxVulkanDevice::default(), 0),
        };
        Some(NativeSessionOptions {
            kind,
            overlay: overlay as c_int,
            first_frame,
            last_frame,
            backend: backend as c_int,
            callback_workers,
            parameter_bytes_budget,
            vulkan_gl_device,
            dx12_adapter_luid,
        })
    }
}

/// Immutable host suite profile plus the session's distinct Draw authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(i32)]
pub(crate) enum OpenFxOverlayMode {
    Disabled = 0,
    AdvertiseV2 = 1,
    DrawV2 = 2,
}

impl OpenFxOverlayMode {
    /// The shared registration and render profile for the desktop Effect
    /// registry. Drawing is a separate privilege of the presentation worker.
    pub(super) const EFFECT_SCHEMA: Self = Self::AdvertiseV2;

    const fn advertises_v2(self) -> bool {
        !matches!(self, Self::Disabled)
    }

    const fn allows_draw(self) -> bool {
        matches!(self, Self::DrawV2)
    }
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenFxVulkanDevice {
    device_uuid: [u8; 16],
    driver_uuid: [u8; 16],
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum OpenFxOpenClDevice {
    VulkanGl(OpenFxVulkanDevice),
    Dx12(std::num::NonZeroU64),
}

impl OpenFxOpenClDevice {
    pub(crate) fn from_frontier(device: mondrian_effects::EffectGpuFrameDevice) -> Option<Self> {
        match device {
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            mondrian_effects::EffectGpuFrameDevice::Vulkan { device_uuid, driver_uuid } => {
                Some(Self::VulkanGl(OpenFxVulkanDevice {
                    device_uuid,
                    driver_uuid,
                }))
            }
            #[cfg(target_os = "windows")]
            mondrian_effects::EffectGpuFrameDevice::Dx12 { adapter_luid } => {
                Some(Self::Dx12(adapter_luid))
            }
            _ => None,
        }
    }
}

#[repr(C)]
struct NativeSessionOptions {
    kind: c_int,
    overlay: c_int,
    first_frame: i64,
    last_frame: i64,
    backend: c_int,
    callback_workers: u32,
    parameter_bytes_budget: usize,
    vulkan_gl_device: OpenFxVulkanDevice,
    dx12_adapter_luid: u64,
}

// Matches MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED in render.h.
const NATIVE_GPU_REQUIRED: c_int = 11;
const METAL_STAGING_FAILED: c_int = 12;
const METAL_READBACK_FAILED: c_int = 13;
const OPENCL_STAGING_FAILED: c_int = 15;
const OPENCL_READBACK_FAILED: c_int = 16;
const INSTANCE_BUSY: c_int = 17;
const INCONSISTENT_RENDER_SAFETY: c_int = 18;
const OUTPUT_GROWTH_REFUSED: c_int = 19;
const NATIVE_GPU_REQUIRED_REASON: &str =
    "plugin requires an unavailable native OpenFX GPU render backend";

/// Native host failure that leaves the caller's input frame unchanged.
#[derive(Debug, thiserror::Error)]
pub enum OpenFxHostError {
    /// Another resident worker is holding this class's instance admission.
    #[error("OpenFX plugin {identifier} already has an incompatible live instance")]
    SingleInstanceBusy {
        identifier: String,
        class_origin: mondrian_core::EffectProcessorOwnerId,
    },
    /// Admission facts disagree with the registered or another live descriptor.
    #[error("OpenFX plugin {0} declared conflicting instance or render policies")]
    InconsistentRenderSafety(String),
    /// Recursive Source resolution cannot re-enter a RenderUnsafe class.
    #[error("OpenFX RenderUnsafe dependency cycle waiting for {0}")]
    RenderDependencyCycle(String),
    /// Input rejected before submitting this instance's native invocation.
    /// Its worker/session remains valid; the original bank decides retention.
    #[error("OpenFX input rejected before native processing: {0}")]
    PreflightInputFailed(Box<mondrian_effects::EffectExecutionError>),
    /// Original typed upstream graph error; never a fault of the waiting plugin.
    #[error("OpenFX upstream image resolution failed: {0}")]
    InputFailed(Box<mondrian_effects::EffectExecutionError>),
    /// A valid instance awaits authored repair; its worker is not a fault.
    #[error("OpenFX effect is blocked by a persistent user error")]
    UserBlocked(Box<mondrian_effects::EffectProcessorFeedback>),
    /// The plugin declined to approximate this interactive frame.
    #[error("OpenFX plugin did not produce an interactive approximation for this frame")]
    InteractiveFrameUnavailable,
    /// The Metal bridge could not prepare its image buffers.
    #[error("OpenFX Metal staging failed")]
    MetalStagingFailed,
    /// The Metal bridge could not synchronize or read the submitted output.
    #[error("OpenFX Metal readback failed")]
    MetalReadbackFailed,
    /// The OpenCL bridge could not prepare its image buffers.
    #[error("OpenFX OpenCL staging failed")]
    OpenClStagingFailed,
    /// The OpenCL bridge could not synchronize or read the submitted output.
    #[error("OpenFX OpenCL readback failed")]
    OpenClReadbackFailed,
    /// A parent-owned output allocation was refused before any native action.
    /// The same live instance can be retained only by the Effects resource bank.
    #[error(transparent)]
    HostResourceRefused(mondrian_effects::EffectProcessorHostResourceRefusal),
    /// Parameter/RoD preflight completed, but the exact extra allocation was
    /// refused before allocation or DSP. This is not a plugin fault.
    #[error("OpenFX preflight requires {required_bytes} transient bytes")]
    PreflightBudgetRefused {
        /// Exact native simultaneous extra allocation requirement.
        required_bytes: usize,
        /// Actual current native owner/invocation feedback.
        feedback: Box<mondrian_effects::EffectProcessorFeedback>,
    },
    /// An explicit Output fetch exceeded the viewport grant during Render.
    #[error("OpenFX Output fetch requires {required_bytes} transient bytes")]
    OutputGrowthRefused { required_bytes: usize },
    /// Native metadata preflight completed; host target allocation failed before
    /// DSP. Retains current feedback and the valid instance for the original bank.
    #[error("OpenFX complete-image target allocation refused: {refusal}")]
    PreflightResourceRefused {
        refusal: mondrian_effects::EffectProcessorHostResourceRefusal,
        feedback: Box<mondrian_effects::EffectProcessorFeedback>,
    },
    /// The complete Float image cannot satisfy its declared representation.
    #[error(transparent)]
    Frame(#[from] mondrian_effects::EffectFloatFrameError),
    /// The request cannot be represented by the admitted filter contract.
    #[error("invalid OpenFX host request: {0}")]
    Invalid(String),
    /// The binary identity or bundle could not be verified.
    #[error(transparent)]
    Discovery(#[from] OpenFxDiscoveryError),
    /// The isolated child or its output could not be used.
    #[error("OpenFX host unavailable: {0}")]
    Unavailable(String),
    /// The native render exceeded its supervised deadline.
    #[error("OpenFX native worker exceeded its deadline")]
    DeadlineExceeded,
    /// The owning execution request was canceled before output publication.
    #[error("OpenFX native worker request was canceled")]
    Canceled,
    /// An uninvoked startup yielded to another frame in the same Preview scope.
    #[error("OpenFX startup yielded to a replacement frame")]
    PreparationReplaced,
    /// The native process exited without a valid result.
    #[error("OpenFX native worker failed: {0}")]
    WorkerFailed(String),
}

fn checked_openfx_integer(value: f64) -> Option<i32> {
    (value.is_finite()
        && value.fract() == 0.0
        && value >= f64::from(i32::MIN)
        && value <= f64::from(i32::MAX))
    .then_some(value as i32)
}

#[repr(C)]
#[derive(Default)]
struct NativeParameter {
    name: *const c_char,
    query_mode: c_int,
    kind: c_int,
    viewer_edit_confirmed: c_int,
    value: [f64; 4],
    payload: *const c_void,
    payload_length: usize,
    query: Option<curves::NativeQuery>,
    query_context: *const c_void,
    query_revision: u64,
}

#[repr(C)]
struct NativeFrameInfo {
    source_alpha: c_int,
    width: c_int,
    height: c_int,
    project_width: u32,
    project_height: u32,
    project_pixel_aspect_ratio: f64,
    frame: f64,
    frame_rate: f64,
    first_frame: f64,
    last_frame: f64,
    pixel_aspect_ratio: f64,
    render_scale: [f64; 2],
    callback_workers: u32,
}

#[repr(C)]
struct NativeChoiceOption {
    label: *const c_char,
    label_length: usize,
    rank_present: c_int,
    display_rank: c_int,
    key: *const c_char,
    key_length: usize,
}

#[repr(C)]
struct NativeParameterInfo {
    name: *const c_char,
    name_length: usize,
    label: *const c_char,
    label_length: usize,
    hint: *const c_char,
    hint_length: usize,
    kind: c_int,
    preferred_interpolation: c_int,
    double_type: c_int,
    spatial_default_coordinates: c_int,
    show_time_marker: c_int,
    default_value: [f64; 4],
    minimum: [f64; 4],
    maximum: [f64; 4],
    display_minimum: [f64; 4],
    display_maximum: [f64; 4],
    can_animate: c_int,
    secret: c_int,
    persistent: c_int,
    enabled: c_int,
    choices: *const NativeChoiceOption,
    choice_count: usize,
    string_default: *const c_char,
    string_default_length: usize,
    string_mode: c_int,
    string_file_path_exists: c_int,
    bytes_default: *const u8,
    bytes_default_length: usize,
    parent: *const c_char,
    parent_length: usize,
    group_open: c_int,
    parametric_default: *const mondrian_core::ParametricCurves,
    parametric_channel_labels: *const NativeParameterText,
    parametric_channel_label_count: usize,
    parametric_background: c_int,
}

#[repr(C)]
struct NativeParameterText {
    data: *const c_char,
    length: usize,
}

#[derive(Default)]
struct DescriptionSink {
    parameters: Vec<OpenFxParameterDescription>,
    buttons: Vec<OpenFxButtonDescription>,
    group_layout: Vec<OpenFxParameterLayoutItem>,
    clips: Vec<OpenFxClipDescription>,
    error: Option<String>,
}

/// Controlled owned CPU-suite storage, without loading a native plugin.
pub(crate) fn native_thread_resident_bytes(
    callback_workers: u32,
) -> Result<usize, OpenFxHostError> {
    // SAFETY: this linked host getter computes owned storage only. It does not
    // load a plugin, create a thread or retain pointers from the application.
    let bytes = unsafe { mondrian_openfx_thread_resident_bytes(callback_workers) };
    if bytes == 0 {
        return Err(unavailable(
            "native callback worker reservation cannot be configured",
        ));
    }
    Ok(bytes)
}

/// Known fixed session and report storage, without creating/loading a plugin.
pub(crate) fn native_session_resident_bytes() -> Result<usize, OpenFxHostError> {
    // SAFETY: the linked getter reads only the host's static sizing policy.
    let native = unsafe { mondrian_openfx_session_resident_bytes() };
    native
        .checked_add(std::mem::size_of::<NativeRenderReport>())
        .and_then(|value| value.checked_add(std::mem::size_of::<OpenFxRenderMode>()))
        .and_then(|value| {
            value.checked_add(
                mondrian_effects::EffectProcessorFeedbackSnapshot::maximum_retained_bytes() * 3,
            )
        })
        // One bounded serialization/parse packet per parent and child. The
        // existing transport permits 2 MiB; count its known controlled buffers.
        .and_then(|value| value.checked_add(MAX_WORKER_REQUEST_BYTES * 4))
        .and_then(|value| value.checked_add(resident::pump::storage_bytes()?))
        .and_then(|value| value.checked_add(resident::child_diagnostic::storage_bytes()?))
        .and_then(|value| value.checked_add(resident::source_frames::storage_bytes()))
        .and_then(|value| value.checked_add(overlay::RETAINED_EDIT_PROPOSAL_BYTES))
        .ok_or_else(|| unavailable("OpenFX session storage charge overflows"))
}

const NATIVE_NOTICE_SLOTS: usize = 32;
const NATIVE_NOTICE_TEXT_BYTES: usize = 4096;
const NATIVE_NOTICE_ID_BYTES: usize = 256;

#[repr(C)]
#[derive(Clone, Copy)]
struct NativeNotice {
    kind: c_int,
    text_length: usize,
    id_length: usize,
    text: [c_char; NATIVE_NOTICE_TEXT_BYTES + 1],
    id: [c_char; NATIVE_NOTICE_ID_BYTES + 1],
}
// These callbacks lend only bounded POD. No borrowed scheduler closure or
// SDK/session handle runs on the control thread or a plugin callback thread.
#[cfg_attr(test, derive(Default))]
#[repr(C)]
struct NativeInvocationControl {
    context: *const c_void,
    abort: Option<unsafe extern "C" fn(*const c_void) -> c_int>,
    progress: Option<unsafe extern "C" fn(*const c_void, *const NativeLiveProgress) -> c_int>,
    gui_open: c_int,
    interactive_render: c_int,
    question_work: c_int,
    question: Option<unsafe extern "C" fn(*const c_void, *const NativeLiveQuestion) -> c_int>,
    acquire_memory: Option<unsafe extern "C" fn(*const c_void, usize, usize) -> c_int>,
    device_backing_released: Option<unsafe extern "C" fn(*const c_void, usize) -> c_int>,
    acquire_suite_memory: Option<unsafe extern "C" fn(*const c_void, usize) -> bool>,
    admit_instance: Option<unsafe extern "C" fn(*const c_void, c_int, c_int) -> c_int>,
    render_access: Option<unsafe extern "C" fn(*const c_void, c_int) -> c_int>,
}

/// Mirrors the borrowed C ABI span; never sent as pointers through IPC.
#[repr(C)]
#[derive(Clone, Copy)]
struct NativeSourceFrame {
    time: f64,
    pixels: *const c_void,
    bytes: usize,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    alpha: c_int,
    pixel_aspect_ratio: f64,
    rod: OpenFxInputBounds,
    canonical_rod: [f64; 4],
}

/// Geometry has no pixel pointer, file, or image lease. Mirrors render.h.
#[repr(C)]
#[derive(Clone, Copy)]
struct NativeSourceGeometry {
    time: f64,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    pixel_aspect_ratio: f64,
    canonical_rod: [f64; 4],
}

#[repr(C)]
struct NativeSourceProvider {
    context: *const c_void,
    fetch: Option<
        unsafe extern "C" fn(
            *const c_void,
            f64,
            c_int,
            c_int,
            *mut NativeSourceFrame,
            *mut usize,
        ) -> c_int,
    >,
    geometry: Option<unsafe extern "C" fn(*const c_void, f64, *mut NativeSourceGeometry) -> c_int>,
    fetch_region: Option<
        unsafe extern "C" fn(
            *const c_void,
            f64,
            c_int,
            c_int,
            *const OpenFxInputBounds,
            *mut NativeSourceFrame,
            *mut usize,
        ) -> c_int,
    >,
    repack_only: c_int,
}

/// Exact render.h view. Names, frame spans and per-clip provider contexts are
/// borrowed only through one serialized named creation/render call.
#[repr(C)]
struct NativeNamedInput {
    clip_name: *const c_char,
    clip_name_length: usize,
    first_frame: f64,
    last_frame: f64,
    frames: *const NativeSourceFrame,
    frame_count: usize,
    provider: *const NativeSourceProvider,
    alpha: c_int,
    current: NativeSourceGeometry,
    components: c_int,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct NativeLiveQuestion {
    owner: u64,
    invocation: u64,
    text: NativeNotice,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct NativeLiveProgress {
    owner: u64,
    invocation: u64,
    generation: u64,
    active: c_int,
    fraction: f64,
    label: NativeNotice,
}
impl NativeLiveProgress {
    fn decode(&self) -> Result<mondrian_effects::EffectProcessorProgress, c_int> {
        if !matches!(self.active, 0 | 1) || self.owner == 0 || self.invocation == 0 {
            return Err(6);
        }
        let label = self.label.decode()?.ok_or(6)?;
        mondrian_effects::EffectProcessorProgress::new(
            self.generation,
            self.active == 1,
            self.fraction,
            label,
        )
        .map_err(|_| 6)
    }
}

#[repr(C)]
struct NativeFeedback {
    owner: u64,
    invocation: u64,
    persistent_revision: u64,
    persistent: NativeNotice,
    progress_generation: u64,
    progress_active: c_int,
    progress_fraction: f64,
    progress: NativeNotice,
    notice_count: usize,
    notices: [NativeNotice; NATIVE_NOTICE_SLOTS],
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NativeOutputDomain {
    canonical_rod: [f64; 4],
    pixel_rod: [c_int; 4],
}

#[repr(C)]
struct NativeRenderReport {
    completion: c_int,
    output_alpha: c_int,
    required_transient_bytes: usize,
    retained_parameter_bytes: usize,
    retained_device_bytes: usize,
    retained_suite_memory_bytes: usize,
    feedback: NativeFeedback,
}

#[derive(Debug, PartialEq, Eq)]
enum NativeRenderError {
    Rejected(c_int),
    UserBlocked(Box<mondrian_effects::EffectProcessorFeedbackSnapshot>),
    PreflightBudgetRefused {
        required_bytes: usize,
        feedback: Box<mondrian_effects::EffectProcessorFeedbackSnapshot>,
    },
}

impl NativeNotice {
    fn decode(&self) -> Result<Option<mondrian_effects::EffectProcessorNotice>, c_int> {
        use mondrian_effects::EffectProcessorNoticeKind as Kind;
        let kind = match self.kind {
            0 if self.text_length == 0 && self.id_length == 0 => return Ok(None),
            1 => Kind::Information,
            2 => Kind::Warning,
            3 => Kind::Error,
            4 => Kind::Log,
            5 => Kind::Fatal,
            _ => return Err(6),
        };
        let text = decode_native_notice_text(&self.text, self.text_length)?;
        let id = decode_native_notice_text(&self.id, self.id_length)?;
        mondrian_effects::EffectProcessorNotice::new(kind, text, id)
            .map(Some)
            .map_err(|_| 6)
    }
}

fn decode_native_notice_text<const N: usize>(
    data: &[c_char; N],
    length: usize,
) -> Result<String, c_int> {
    if length >= N || data[length] != 0 {
        return Err(6);
    }
    let bytes = data[..length].iter().map(|value| *value as u8).collect::<Vec<_>>();
    String::from_utf8(bytes).map_err(|_| 6)
}

impl NativeFeedback {
    fn decode(&self) -> Result<mondrian_effects::EffectProcessorFeedbackSnapshot, c_int> {
        if self.notice_count > NATIVE_NOTICE_SLOTS || !matches!(self.progress_active, 0 | 1) {
            return Err(6);
        }
        let progress = if self.progress_generation == 0 {
            if self.progress_active != 0
                || self.progress_fraction != 0.0
                || self.progress.decode()?.is_some()
            {
                return Err(6);
            }
            None
        } else {
            let label = self.progress.decode()?.ok_or(6)?;
            Some(
                mondrian_effects::EffectProcessorProgress::new(
                    self.progress_generation,
                    self.progress_active == 1,
                    self.progress_fraction,
                    label,
                )
                .map_err(|_| 6)?,
            )
        };
        let notices = self.notices[..self.notice_count]
            .iter()
            .map(|notice| notice.decode()?.ok_or(6))
            .collect::<Result<Vec<_>, c_int>>()?;
        mondrian_effects::EffectProcessorFeedbackSnapshot::new(
            self.owner,
            self.invocation,
            self.persistent_revision,
            self.persistent.decode()?,
            progress,
            notices,
        )
        .map_err(|_| 6)
    }
}

unsafe extern "C" {
    fn mondrian_openfx_session_resident_bytes() -> usize;
    fn mondrian_openfx_thread_resident_bytes(callback_workers: u32) -> usize;
    fn mondrian_openfx_describe_with_clips(
        binary: *const c_char,
        bundle: *const c_char,
        identifier: *const c_char,
        version_major: u32,
        version_minor: u32,
        selected_context: c_int,
        label: *mut c_char,
        label_capacity: usize,
        label_length: *mut usize,
        callback: unsafe extern "C" fn(*mut c_void, *const NativeParameterInfo) -> c_int,
        clip_callback: unsafe extern "C" fn(
            *mut c_void,
            *const description::clips::NativeClipInfo,
        ) -> c_int,
        context: *mut c_void,
        notices: *mut description::NativeDescribeNotices,
        frame_order: *mut c_int,
        advertise_overlay_v2: c_int,
        describe_backend: c_int,
        descriptor_bytes: usize,
        numeric_issue: *mut description::NativeDescribeNumericIssue,
        single_source_cpu_contexts: *mut c_int,
        instance_policy: *mut description::NativeDescribeInstancePolicy,
    ) -> c_int;
    fn mondrian_openfx_session_create(
        binary: *const c_char,
        bundle: *const c_char,
        identifier: *const c_char,
        version_major: u32,
        version_minor: u32,
        selected_context: c_int,
        image_namespace: *const u8,
        input: *const c_void,
        frame_bytes: usize,
        frame_info: *const NativeFrameInfo,
        parameters: *const NativeParameter,
        parameter_count: c_int,
        render_mode: *const NativeSessionOptions,
        session: *mut *mut c_void,
        control: *const NativeInvocationControl,
        retired: *mut *mut c_void,
    ) -> c_int;
    fn mondrian_openfx_session_render_resolved(
        session: *mut c_void,
        input: *const c_void,
        output: *mut c_void,
        frame_bytes: usize,
        frame_info: *const NativeFrameInfo,
        parameters: *const NativeParameter,
        parameter_count: c_int,
        report: *mut NativeRenderReport,
        control: *const NativeInvocationControl,
        diagnostic: *mut resident::child_diagnostic::NativeRenderDiagnostic,
        sources: *const NativeSourceFrame,
        source_count: usize,
        provider: *const NativeSourceProvider,
    ) -> c_int;
    fn mondrian_openfx_session_create_named(
        binary: *const c_char,
        bundle: *const c_char,
        identifier: *const c_char,
        version_major: u32,
        version_minor: u32,
        selected_context: c_int,
        image_namespace: *const u8,
        output_frame_bytes: usize,
        frame_info: *const NativeFrameInfo,
        inputs: *const NativeNamedInput,
        input_count: usize,
        parameters: *const NativeParameter,
        parameter_count: c_int,
        control: *const NativeInvocationControl,
        render_mode: *const NativeSessionOptions,
        session: *mut *mut c_void,
        retired: *mut *mut c_void,
    ) -> c_int;
    fn mondrian_openfx_session_render_named(
        session: *mut c_void,
        output: *mut c_void,
        output_frame_bytes: usize,
        frame_info: *const NativeFrameInfo,
        inputs: *const NativeNamedInput,
        input_count: usize,
        parameters: *const NativeParameter,
        parameter_count: c_int,
        report: *mut NativeRenderReport,
        control: *const NativeInvocationControl,
        diagnostic: *mut resident::child_diagnostic::NativeRenderDiagnostic,
    ) -> c_int;
    fn mondrian_openfx_canonical_region_from_pixel_bounds(
        pixels: *const OpenFxInputBounds,
        par: f64,
        sx: f64,
        sy: f64,
        canonical: *mut f64,
    ) -> c_int;
    fn mondrian_openfx_source_support_matches_pixel_bounds(
        pixels: *const OpenFxInputBounds,
        canonical: *const f64,
        par: f64,
        sx: f64,
        sy: f64,
    ) -> c_int;
    fn mondrian_openfx_output_domain_matches_sampling(
        domain: *const NativeOutputDomain,
        par: f64,
        sx: f64,
        sy: f64,
    ) -> c_int;
    fn mondrian_openfx_session_query_output_domain(
        session: *mut c_void,
        input: *const c_void,
        frame_bytes: usize,
        frame_info: *const NativeFrameInfo,
        parameters: *const NativeParameter,
        parameter_count: c_int,
        report: *mut NativeRenderReport,
        control: *const NativeInvocationControl,
        diagnostic: *mut resident::child_diagnostic::NativeRenderDiagnostic,
        sources: *const NativeSourceFrame,
        source_count: usize,
        provider: *const NativeSourceProvider,
        inputs: *const NativeNamedInput,
        input_count: usize,
        domain: *mut NativeOutputDomain,
    ) -> c_int;
    fn mondrian_openfx_session_parameter_presentation(
        session: *const c_void,
        option_limit: usize,
        callback: unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            usize,
            *const NativeChoiceOption,
            usize,
            c_int,
            c_int,
            c_int,
            c_int,
            c_int,
        ) -> c_int,
        context: *mut c_void,
    ) -> c_int;
    fn mondrian_openfx_session_close_gui(
        session: *mut c_void,
        feedback: *mut NativeFeedback,
        invoked: *mut c_int,
    ) -> c_int;
    fn mondrian_openfx_session_close_actions(session: *mut c_void);
    fn mondrian_openfx_session_release_idle_device_backing(session: *mut c_void) -> usize;
    fn mondrian_openfx_session_begin_idle_suite_grant(session: *mut c_void, limit: usize) -> bool;
    fn mondrian_openfx_session_settle_idle_suite_grant(
        session: *mut c_void,
        retained: *mut usize,
    ) -> bool;
    fn mondrian_openfx_session_destroy(session: *mut c_void);

}

// A native handle stays in the isolated child and is neither Send nor Sync.
#[derive(Debug)]
struct NativeSessionHandle(std::ptr::NonNull<c_void>);

impl NativeSessionHandle {
    fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}

#[derive(Debug)]
struct NativeCreationError {
    status: c_int,
    closed: Option<ClosedNativeSession>,
}

impl From<c_int> for NativeCreationError {
    fn from(status: c_int) -> Self {
        Self { status, closed: None }
    }
}

struct NativeSession {
    handle: NativeSessionHandle,
    backend: OpenFxRenderBackend,
    report: Box<NativeRenderReport>,
    parameter_bytes_budget: usize,
    feedback: Option<mondrian_effects::EffectProcessorFeedbackSnapshot>,
}

/// Stable for one instance. No per-frame source/provider can be retained here.
struct NativeSessionDefinition<'a> {
    owner: mondrian_core::EffectProcessorOwnerId,
    context: OpenFxContext,
    binary: &'a CString,
    bundle: &'a CString,
    identifier: &'a CString,
    version: (u32, u32),
    render_mode: OpenFxRenderMode,
    backend: OpenFxRenderBackend,
    viewer_overlay: OpenFxOverlayMode,
    callback_workers: u32,
    parameter_bytes_budget: usize,
    opencl_device: Option<OpenFxOpenClDevice>,
}

impl<'a> NativeSessionDefinition<'a> {
    #[cfg(test)]
    fn filter_fixture(
        owner: mondrian_core::EffectProcessorOwnerId,
        binary: &'a CString,
        bundle: &'a CString,
        identifier: &'a CString,
    ) -> Self {
        Self {
            owner,
            context: OpenFxContext::Filter,
            binary,
            bundle,
            identifier,
            version: (1, 0), // Pinned BasicGain and geometry fixtures.
            render_mode: OpenFxRenderMode::Independent,
            backend: OpenFxRenderBackend::Cpu,
            viewer_overlay: OpenFxOverlayMode::Disabled,
            callback_workers: 1,
            parameter_bytes_budget: 0,
            opencl_device: None,
        }
    }
}

/// Named ports always have a provider control. Only the linear ABI accepts
/// an empty Generator input in place of a source frame.
enum NativeInitialInputs<'a> {
    Linear {
        input: &'a [u8],
        control: Option<&'a NativeInvocationControl>,
    },
    Named {
        output_bytes: usize,
        inputs: &'a [NativeNamedInput],
        control: &'a NativeInvocationControl,
    },
}

impl NativeInitialInputs<'_> {
    fn admits(&self, context: OpenFxContext) -> bool {
        match context {
            OpenFxContext::Filter | OpenFxContext::Retimer => true,
            OpenFxContext::Generator => {
                matches!(self, Self::Linear { input, .. } if input.is_empty())
            }
            OpenFxContext::Transition | OpenFxContext::General => {
                matches!(self, Self::Named { .. })
            }
        }
    }
}

#[test]
fn initial_inputs_select_the_native_abi_before_plugin_loading() {
    let control = NativeInvocationControl::default();
    let named = NativeInitialInputs::Named { inputs: &[], output_bytes: 16, control: &control };
    let source = NativeInitialInputs::Linear { input: &[0; 16], control: Some(&control) };
    let empty = NativeInitialInputs::Linear { input: &[], control: None };
    for context in [OpenFxContext::Filter, OpenFxContext::Retimer] {
        assert!(named.admits(context));
        assert!(source.admits(context));
    }
    for context in [OpenFxContext::Transition, OpenFxContext::General] {
        assert!(named.admits(context));
        assert!(!source.admits(context));
        assert!(!empty.admits(context));
    }
    assert!(empty.admits(OpenFxContext::Generator));
    assert!(!source.admits(OpenFxContext::Generator));
    assert!(!named.admits(OpenFxContext::Generator));
}

impl NativeSession {
    fn open(
        definition: NativeSessionDefinition<'_>,
        sources: NativeInitialInputs<'_>,
        info: &NativeFrameInfo,
        parameters: &[NativeParameter],
    ) -> Result<Self, NativeCreationError> {
        let NativeSessionDefinition {
            owner,
            context,
            binary,
            bundle,
            identifier,
            version,
            render_mode,
            backend,
            viewer_overlay,
            callback_workers,
            parameter_bytes_budget,
            opencl_device,
        } = definition;
        if owner.0.is_nil() || !sources.admits(context) {
            return Err(2.into());
        }
        // SAFETY: every field is an integer, float or fixed integer array;
        // all-zero has a valid representation. Allocate once, off the hot frame
        // path, without constructing a 150 KiB temporary on the Rust stack.
        let report = unsafe { Box::<NativeRenderReport>::new_zeroed().assume_init() };
        let mut pointer = std::ptr::null_mut();
        let mut retired = std::ptr::null_mut();
        let render_mode = render_mode.native(
            viewer_overlay,
            backend,
            callback_workers,
            parameter_bytes_budget,
            opencl_device,
        );
        // SAFETY: all C strings, metadata/spans/providers and their contexts
        // remain live and stationary through this call and joined callbacks.
        // Native creation copies metadata and mode and retains no image/provider pointer.
        let status = unsafe {
            match sources {
                NativeInitialInputs::Named { output_bytes, inputs, control } => {
                    mondrian_openfx_session_create_named(
                        binary.as_ptr(),
                        bundle.as_ptr(),
                        identifier.as_ptr(),
                        version.0,
                        version.1,
                        context.native(),
                        owner.0.as_bytes().as_ptr(),
                        output_bytes,
                        info,
                        inputs.as_ptr(),
                        inputs.len(),
                        parameters.as_ptr(),
                        parameters.len() as c_int,
                        control,
                        render_mode.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
                        &mut pointer,
                        &mut retired,
                    )
                }
                NativeInitialInputs::Linear { input, control } => mondrian_openfx_session_create(
                    binary.as_ptr(),
                    bundle.as_ptr(),
                    identifier.as_ptr(),
                    version.0,
                    version.1,
                    context.native(),
                    owner.0.as_bytes().as_ptr(),
                    if context == OpenFxContext::Generator {
                        std::ptr::null()
                    } else {
                        input.as_ptr().cast()
                    },
                    if context.has_source() {
                        input.len()
                    } else {
                        (info.width as usize)
                            .saturating_mul(info.height as usize)
                            .saturating_mul(16)
                    },
                    info,
                    parameters.as_ptr(),
                    parameters.len() as c_int,
                    render_mode.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
                    &mut pointer,
                    control.map_or(std::ptr::null(), std::ptr::from_ref),
                    &mut retired,
                ),
            }
        };
        Self::from_creation(
            status,
            pointer,
            retired,
            backend,
            report,
            parameter_bytes_budget,
        )
    }

    #[cfg(test)]
    fn create(
        owner: mondrian_core::EffectProcessorOwnerId,
        binary: &CString,
        bundle: &CString,
        identifier: &CString,
        input: &[u8],
        info: &NativeFrameInfo,
        parameters: &[NativeParameter],
    ) -> Result<Self, c_int> {
        Self::open(
            NativeSessionDefinition::filter_fixture(owner, binary, bundle, identifier),
            NativeInitialInputs::Linear { input, control: None },
            info,
            parameters,
        )
        .map_err(|error| error.status)
    }

    fn from_creation(
        status: c_int,
        pointer: *mut c_void,
        retired: *mut c_void,
        backend: OpenFxRenderBackend,
        report: Box<NativeRenderReport>,
        parameter_bytes_budget: usize,
    ) -> Result<Self, NativeCreationError> {
        if status != 0 {
            let closed = std::ptr::NonNull::new(retired)
                .map(|handle| ClosedNativeSession { _handle: NativeSessionHandle(handle) });
            return Err(NativeCreationError { status, closed });
        }
        let handle = std::ptr::NonNull::new(pointer).ok_or(6)?;
        Ok(Self {
            handle: NativeSessionHandle(handle),
            backend,
            report,
            parameter_bytes_budget,
            feedback: None,
        })
    }

    #[cfg(test)]
    fn render(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        info: &NativeFrameInfo,
        parameters: &[NativeParameter],
    ) -> Result<mondrian_core::ColorFrameAlpha, NativeRenderError> {
        self.render_controlled(input, output, info, parameters, None)
    }

    #[cfg(test)]
    fn render_controlled(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        info: &NativeFrameInfo,
        parameters: &[NativeParameter],
        control: Option<&NativeInvocationControl>,
    ) -> Result<mondrian_core::ColorFrameAlpha, NativeRenderError> {
        self.render_with_native_diagnostic(input, output, info, parameters, control, None)
    }

    #[cfg(test)]
    fn render_with_native_diagnostic(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        info: &NativeFrameInfo,
        parameters: &[NativeParameter],
        control: Option<&NativeInvocationControl>,
        diagnostic: Option<&mut resident::child_diagnostic::NativeRenderDiagnostic>,
    ) -> Result<mondrian_core::ColorFrameAlpha, NativeRenderError> {
        self.render_with_sources(input, output, info, parameters, control, diagnostic, &[])
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn render_with_sources(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        info: &NativeFrameInfo,
        parameters: &[NativeParameter],
        control: Option<&NativeInvocationControl>,
        diagnostic: Option<&mut resident::child_diagnostic::NativeRenderDiagnostic>,
        sources: &[NativeSourceFrame],
    ) -> Result<mondrian_core::ColorFrameAlpha, NativeRenderError> {
        self.render_with_source_provider(
            input, output, info, parameters, control, diagnostic, sources, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_with_source_provider(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        info: &NativeFrameInfo,
        parameters: &[NativeParameter],
        control: Option<&NativeInvocationControl>,
        diagnostic: Option<&mut resident::child_diagnostic::NativeRenderDiagnostic>,
        sources: &[NativeSourceFrame],
        provider: Option<&NativeSourceProvider>,
    ) -> Result<mondrian_core::ColorFrameAlpha, NativeRenderError> {
        self.feedback = None;
        if !input.is_empty() && output.len() != input.len() {
            return Err(NativeRenderError::Rejected(2));
        }
        // SAFETY: The exclusive live handle serializes native actions. Disjoint
        // input/output slices and output metadata remain live for this call.
        // Native validation checks exact extents before reading or writing.
        let status = unsafe {
            mondrian_openfx_session_render_resolved(
                self.handle.as_ptr(),
                if input.is_empty() {
                    std::ptr::null()
                } else {
                    input.as_ptr().cast()
                },
                output.as_mut_ptr().cast(),
                output.len(),
                info,
                parameters.as_ptr(),
                parameters.len() as c_int,
                self.report.as_mut(),
                control.map_or(std::ptr::null(), std::ptr::from_ref),
                diagnostic.map_or(std::ptr::null_mut(), std::ptr::from_mut),
                sources.as_ptr(),
                sources.len(),
                provider.map_or(std::ptr::null(), std::ptr::from_ref),
            )
        };
        self.finish_frame_action(status, 1, Some(output.len()))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_named(
        &mut self,
        inputs: &[NativeNamedInput],
        output: &mut [u8],
        info: &NativeFrameInfo,
        parameters: &[NativeParameter],
        control: &NativeInvocationControl,
        diagnostic: Option<&mut resident::child_diagnostic::NativeRenderDiagnostic>,
    ) -> Result<mondrian_core::ColorFrameAlpha, NativeRenderError> {
        self.feedback = None;
        // SAFETY: this same exclusive native handle serializes the action.
        // Read-only input spans/maps are disjoint from writable output and live
        // through all legal callbacks/error teardown. The C ABI validates them.
        let status = unsafe {
            mondrian_openfx_session_render_named(
                self.handle.as_ptr(),
                output.as_mut_ptr().cast(),
                output.len(),
                info,
                inputs.as_ptr(),
                inputs.len(),
                parameters.as_ptr(),
                parameters.len() as c_int,
                self.report.as_mut(),
                control,
                diagnostic.map_or(std::ptr::null_mut(), std::ptr::from_mut),
            )
        };
        self.finish_frame_action(status, 1, Some(output.len()))
    }

    #[allow(clippy::too_many_arguments)]
    fn query_output_domain(
        &mut self,
        input: &[u8],
        bytes: usize,
        info: &NativeFrameInfo,
        parameters: &[NativeParameter],
        control: &NativeInvocationControl,
        diagnostic: Option<&mut resident::child_diagnostic::NativeRenderDiagnostic>,
        sources: &[NativeSourceFrame],
        provider: Option<&NativeSourceProvider>,
        named: Option<&[NativeNamedInput]>,
        domain: &mut NativeOutputDomain,
    ) -> Result<mondrian_core::ColorFrameAlpha, NativeRenderError> {
        self.feedback = None;
        // SAFETY: the same exclusive live instance performs preparation only.
        // All input/query arenas and the writable POD remain live through native
        // callbacks and cleanup. No output raster or native pointer is returned.
        let status = unsafe {
            mondrian_openfx_session_query_output_domain(
                self.handle.as_ptr(),
                if input.is_empty() {
                    std::ptr::null()
                } else {
                    input.as_ptr().cast()
                },
                bytes,
                info,
                parameters.as_ptr(),
                parameters.len() as c_int,
                self.report.as_mut(),
                control,
                diagnostic.map_or(std::ptr::null_mut(), std::ptr::from_mut),
                if sources.is_empty() {
                    std::ptr::null()
                } else {
                    sources.as_ptr()
                },
                sources.len(),
                provider.map_or(std::ptr::null(), std::ptr::from_ref),
                named.map_or(std::ptr::null(), |inputs| inputs.as_ptr()),
                named.map_or(0, <[NativeNamedInput]>::len),
                domain,
            )
        };
        self.finish_frame_action(status, 4, None)
    }

    fn finish_frame_action(
        &mut self,
        status: c_int,
        expected_completion: c_int,
        viewport_bytes: Option<usize>,
    ) -> Result<mondrian_core::ColorFrameAlpha, NativeRenderError> {
        if status != 0 {
            return Err(NativeRenderError::Rejected(status));
        }
        if self.report.retained_parameter_bytes > self.parameter_bytes_budget {
            return Err(NativeRenderError::Rejected(6));
        }
        let mut feedback = self.report.feedback.decode().map_err(NativeRenderError::Rejected)?;
        let required_bytes = self.report.required_transient_bytes;
        let valid_refusal_size = match viewport_bytes {
            Some(viewport) => self.backend.admits_viewport_transient(required_bytes, viewport),
            // Image-target refusals report the mapping size. The caller pairs
            // it with the full working-set specification it actually requested.
            None => OpenFxRenderBackend::Cpu.admits_viewport_transient(required_bytes, 0),
        };
        if self.report.completion == 3
            && !feedback.is_blocked()
            && self.report.output_alpha == -1
            && valid_refusal_size
        {
            return Err(NativeRenderError::PreflightBudgetRefused {
                required_bytes,
                feedback: Box::new(feedback),
            });
        }
        if self.report.required_transient_bytes != 0 {
            return Err(NativeRenderError::Rejected(6));
        }
        match self.report.completion {
            2 if feedback.is_blocked() => {
                return Err(NativeRenderError::UserBlocked(Box::new(feedback)))
            }
            completion if completion == expected_completion && !feedback.is_blocked() => {}
            _ => return Err(NativeRenderError::Rejected(6)),
        }
        if matches!(expected_completion, 1 | 5) {
            self.capture_parameter_presentation(&mut feedback);
        }
        self.feedback = Some(feedback);
        match self.report.output_alpha {
            0 => Ok(mondrian_core::ColorFrameAlpha::StraightFloat),
            1 => Ok(mondrian_core::ColorFrameAlpha::PremultipliedFloat),
            2 => Ok(mondrian_core::ColorFrameAlpha::Opaque),
            _ => Err(NativeRenderError::Rejected(6)),
        }
    }

    fn capture_parameter_presentation(
        &self,
        feedback: &mut mondrian_effects::EffectProcessorFeedbackSnapshot,
    ) {
        use mondrian_effects::EFFECT_PROCESSOR_PARAMETER_PRESENTATION_BYTES;
        let mut sink = ParameterPresentationSink {
            remaining_bytes: EFFECT_PROCESSOR_PARAMETER_PRESENTATION_BYTES,
            rows: Vec::new(),
        };
        // SAFETY: The child still exclusively owns this completed native action.
        // The callback copies the live property buffers before returning.
        let status = unsafe {
            mondrian_openfx_session_parameter_presentation(
                self.handle.as_ptr(),
                EFFECT_PROCESSOR_PARAMETER_PRESENTATION_BYTES
                    / std::mem::size_of::<OpenFxChoiceOption>(),
                capture_native_parameter_presentation,
                (&raw mut sink).cast(),
            )
        };
        if status == 0 {
            // Malformed or over-budget optional display metadata leaves the
            // definition available and must not change the frame's outcome.
            let _ = feedback.set_parameter_presentation(sink.rows.into_boxed_slice());
        }
    }

    fn close_gui(
        &mut self,
    ) -> Result<Option<mondrian_effects::EffectProcessorFeedbackSnapshot>, c_int> {
        let mut invoked = 0;
        // SAFETY: the exclusive owner and its already allocated report stay
        // live for this action. The SDK writes a complete bounded POD only.
        let status = unsafe {
            mondrian_openfx_session_close_gui(
                self.handle.as_ptr(),
                &raw mut self.report.feedback,
                &raw mut invoked,
            )
        };
        if status != 0 {
            return Err(status);
        }
        match invoked {
            0 => Ok(None),
            1 => {
                let mut feedback = self.report.feedback.decode()?;
                self.capture_parameter_presentation(&mut feedback);
                Ok(Some(feedback))
            }
            _ => Err(6),
        }
    }

    fn take_feedback(&mut self) -> Option<mondrian_effects::EffectProcessorFeedbackSnapshot> {
        self.feedback.take()
    }
}

// Carries the original module and host until process cleanup. No SDK action
// may follow the close receipt.
#[derive(Debug)]
struct ClosedNativeSession {
    _handle: NativeSessionHandle,
}

impl NativeSession {
    fn close_actions(self) -> ClosedNativeSession {
        // SAFETY: The worker owns this session exclusively with no action active. Consuming it
        // prevents admission of another native action after this call.
        unsafe { mondrian_openfx_session_close_actions(self.handle.as_ptr()) };
        ClosedNativeSession { _handle: self.handle }
    }
}

impl NativeSession {
    fn release_idle_device_backing(&mut self) -> usize {
        // SAFETY: the worker dispatches this command only while the session is
        // idle on its owning thread, with no outstanding image/native loans.
        unsafe { mondrian_openfx_session_release_idle_device_backing(self.handle.as_ptr()) }
    }

    fn begin_idle_suite_grant(&mut self, limit: usize) -> Result<(), OpenFxHostError> {
        // SAFETY: this is the serialized owner of the native handle.
        if unsafe { mondrian_openfx_session_begin_idle_suite_grant(self.handle.as_ptr(), limit) } {
            Ok(())
        } else {
            Err(OpenFxHostError::Unavailable(
                "invalid idle suite memory limit".into(),
            ))
        }
    }

    fn settle_idle_suite_grant(&mut self) -> Result<usize, OpenFxHostError> {
        let mut retained = 0;
        // SAFETY: this is the serialized owner, lending an initialized scalar.
        if unsafe {
            mondrian_openfx_session_settle_idle_suite_grant(self.handle.as_ptr(), &mut retained)
        } {
            Ok(retained)
        } else {
            Err(OpenFxHostError::Unavailable(
                "could not settle idle suite memory".into(),
            ))
        }
    }
}

impl Drop for NativeSessionHandle {
    fn drop(&mut self) {
        // SAFETY: This handle was created once, has no aliases and is retired once.
        unsafe {
            mondrian_openfx_session_destroy(self.as_ptr());
        }
    }
}

/// Execute one installed OFX filter in a supervised child. The caller must
/// supply the working color domain and exact alpha interpretation; this
/// adapter does not perform implicit color or alpha conversion.
pub fn render_openfx_filter_frame(
    helper_executable: &Path,
    inspection: &OpenFxBinaryInspection,
    plugin_identifier: &str,
    timing: &OpenFxRenderTiming,
    parameters: &BTreeMap<String, OpenFxParameterBinding>,
    frame: &EffectFloatFrame,
    project_geometry: EffectProjectGeometry,
) -> Result<EffectFloatFrame, OpenFxHostError> {
    let mut checkpoint = || Ok(());
    validate_render_request(timing, parameters, frame.view(), &mut checkpoint)?;
    let mut session = OpenFxFilterSession::prepare(
        helper_executable,
        inspection,
        plugin_identifier,
        frame.width(),
        frame.height(),
        frame.format(),
        project_geometry,
        &mut checkpoint,
    )?;
    let output = session.render(timing, parameters, frame, &mut checkpoint)?;
    session.shutdown()?;
    Ok(output)
}

fn invoke_worker<T: Serialize, R: DeserializeOwned>(
    helper_executable: &Path,
    argument: &str,
    staging: &Path,
    request: &T,
    checkpoint: &mut impl FnMut() -> Result<(), OpenFxHostError>,
) -> Result<R, OpenFxHostError> {
    invoke_worker_with_budget(
        helper_executable,
        argument,
        staging,
        request,
        DEADLINE,
        checkpoint,
    )
}

fn invoke_worker_with_budget<T: Serialize, R: DeserializeOwned>(
    helper_executable: &Path,
    argument: &str,
    staging: &Path,
    request: &T,
    budget: Duration,
    checkpoint: &mut impl FnMut() -> Result<(), OpenFxHostError>,
) -> Result<R, OpenFxHostError> {
    use crate::openfx_adapter::child_supervision::{wait_for_child, ChildWaitError};
    checkpoint()?;
    if !helper_executable.is_absolute() || !helper_executable.is_file() {
        return Err(invalid("helper must be an absolute regular file"));
    }
    let request_path = staging.join("request.json");
    let response_path = staging.join("response.json");
    let request_bytes = serde_json::to_vec(request)
        .map_err(|error| invalid(format!("request encoding failed: {error}")))?;
    if request_bytes.len() > MAX_WORKER_REQUEST_BYTES {
        return Err(invalid("OpenFX worker request exceeds its size limit"));
    }
    fs::write(&request_path, request_bytes)
        .map_err(|error| unavailable(format!("request staging failed: {error}")))?;
    checkpoint()?;
    let mut child = mondrian_core::native_child_launch::ordinary(|| {
        crate::openfx_adapter::child_supervision::worker_command(helper_executable)
            .arg(argument)
            .env(REQUEST_ENV, request_path)
            .env(RESPONSE_ENV, &response_path)
            .spawn()
    })
    .map_err(|error| unavailable(format!("OpenFX worker start failed: {error}")))?;
    let deadline = Instant::now() + budget;
    let status = wait_for_child(&mut child, deadline, checkpoint).map_err(|error| match error {
        ChildWaitError::Checkpoint(error) => error,
        ChildWaitError::Deadline => OpenFxHostError::DeadlineExceeded,
        ChildWaitError::Observation(error) => {
            unavailable(format!("OpenFX worker observation failed: {error}"))
        }
        ChildWaitError::Settlement(error) => {
            tracing::error!(pid = child.id(), %error, "OpenFX description child settlement failed");
            unavailable(format!("OpenFX worker settlement failed: {error}"))
        }
    })?;
    if !status.success() {
        return Err(OpenFxHostError::WorkerFailed(status.to_string()));
    }
    checkpoint()?;
    let mut response_bytes = Vec::new();
    fs::File::open(&response_path)
        .map_err(|error| unavailable(format!("OpenFX worker response is unavailable: {error}")))?
        .take(MAX_WORKER_RESPONSE_BYTES + 1)
        .read_to_end(&mut response_bytes)
        .map_err(|error| unavailable(format!("OpenFX worker response read failed: {error}")))?;
    if response_bytes.len() as u64 > MAX_WORKER_RESPONSE_BYTES {
        return Err(unavailable("OpenFX worker response exceeds its size limit"));
    }
    serde_json::from_slice(&response_bytes)
        .map_err(|error| unavailable(format!("OpenFX worker response is malformed: {error}")))
}

unsafe extern "C" fn collect_native_parameter(
    context: *mut c_void,
    parameter: *const NativeParameterInfo,
) -> c_int {
    if context.is_null() || parameter.is_null() {
        return 1;
    }
    // SAFETY: The C++ call owns both values until this callback returns.
    let sink = unsafe { &mut *context.cast::<DescriptionSink>() };
    if sink.group_layout.len() >= MAX_PARAMETERS {
        sink.error = Some("too many OpenFX parameters".to_owned());
        return 1;
    }
    // SAFETY: The pointed-to descriptor and all borrowed labels remain live
    // through the callback.
    let raw = unsafe { &*parameter };
    const DESCRIPTION_PUSH_BUTTON: c_int = 15;
    const DESCRIPTION_GROUP: c_int = 16;
    let result = (|| {
        // SAFETY: The matched native callback lends the parameter and parent
        // names from the live descriptor for the duration of this callback.
        let name =
            unsafe { copy_native_text(raw.name, raw.name_length, MAX_PARAMETER_NAME_BYTES)? };
        let parent =
            unsafe { copy_native_text(raw.parent, raw.parent_length, MAX_PARAMETER_NAME_BYTES)? };
        let group = match raw.kind {
            DESCRIPTION_PUSH_BUTTON => {
                sink.buttons.push(unsafe { decode_native_button(raw)? });
                None
            }
            DESCRIPTION_GROUP => {
                if !matches!(raw.secret, 0 | 1)
                    || !matches!(raw.enabled, 0 | 1)
                    || !matches!(raw.group_open, 0 | 1)
                {
                    return Err("invalid OpenFX Group flags".into());
                }
                // SAFETY: The label has the same callback lifetime as the names.
                let label = unsafe { copy_native_text(raw.label, raw.label_length, 256)? };
                Some(OpenFxParameterGroup {
                    label: if label.is_empty() {
                        name.clone()
                    } else {
                        label
                    },
                    initially_open: raw.group_open == 1,
                    secret: raw.secret == 1,
                    enabled: raw.enabled == 1,
                })
            }
            _ => {
                sink.parameters.push(unsafe { decode_native_parameter(raw)? });
                None
            }
        };
        sink.group_layout.push(OpenFxParameterLayoutItem {
            name,
            parent: (!parent.is_empty()).then_some(parent),
            group,
        });
        Ok::<_, String>(())
    })();
    if let Err(error) = result {
        sink.error = Some(error);
        return 1;
    }
    0
}

unsafe fn decode_native_button(
    raw: &NativeParameterInfo,
) -> Result<OpenFxButtonDescription, String> {
    if !matches!(raw.secret, 0 | 1) || !matches!(raw.enabled, 0 | 1) {
        return Err("invalid OpenFX button flags".into());
    }
    // SAFETY: The native collector lends these bounded string spans.
    let name = unsafe { copy_native_text(raw.name, raw.name_length, MAX_PARAMETER_NAME_BYTES)? };
    let label = unsafe { copy_native_text(raw.label, raw.label_length, 256)? };
    let hint = unsafe { copy_native_text(raw.hint, raw.hint_length, MAX_PARAMETER_HINT_BYTES)? };
    Ok(OpenFxButtonDescription {
        name,
        label,
        hint,
        secret: raw.secret == 1,
        enabled: raw.enabled == 1,
    })
}

/// The caller lends the C++ option array and its strings for this callback.
unsafe fn copy_native_choice_options(
    options: *const NativeChoiceOption,
    count: usize,
    string_choice: bool,
) -> Result<Vec<OpenFxChoiceOption>, String> {
    if count == 0 || count > usize::from(MAX_CHOICE_OPTIONS) || options.is_null() {
        return Err("invalid OpenFX Choice option array".to_owned());
    }
    // SAFETY: The caller keeps the bounded array and its strings valid.
    let options = unsafe { std::slice::from_raw_parts(options, count) };
    options
        .iter()
        .enumerate()
        .map(|(index, option)| {
            // SAFETY: Copy the caption before the native property set can change.
            let label = unsafe { copy_native_text(option.label, option.label_length, 256)? };
            let display_rank = match option.rank_present {
                0 => None,
                1 => Some(option.display_rank),
                _ => return Err("invalid OpenFX Choice rank flag".to_owned()),
            };
            let key = if string_choice {
                // SAFETY: The matched host owns each enum string for this callback.
                unsafe {
                    copy_native_text(option.key, option.key_length, MAX_STR_CHOICE_KEY_BYTES)?
                }
            } else {
                index.to_string()
            };
            Ok(OpenFxChoiceOption { key, label, display_rank })
        })
        .collect()
}

struct ParameterPresentationSink {
    remaining_bytes: usize,
    rows: Vec<mondrian_effects::EffectProcessorParameterPresentation>,
}

unsafe extern "C" fn capture_native_parameter_presentation(
    context: *mut c_void,
    name: *const c_char,
    name_length: usize,
    options: *const NativeChoiceOption,
    count: usize,
    string_choice: c_int,
    enabled: c_int,
    group: c_int,
    group_secret: c_int,
    show_time_marker: c_int,
) -> c_int {
    use mondrian_effects::{
        EffectProcessorParameterPresentation, EffectProcessorPresentationTarget,
    };
    let option_bytes = std::mem::size_of::<OpenFxChoiceOption>();
    let enabled = match enabled {
        -1 => None,
        0 => Some(false),
        1 => Some(true),
        _ => return 1,
    };
    let group_secret = match group_secret {
        -1 => None,
        0 => Some(false),
        1 => Some(true),
        _ => return 1,
    };
    let show_time_marker = match show_time_marker {
        -1 => None,
        0 => Some(false),
        1 => Some(true),
        _ => return 1,
    };
    if context.is_null()
        || (count == 0 && enabled.is_none() && group_secret.is_none() && show_time_marker.is_none())
        || (count != 0 && options.is_null())
        || !matches!(string_choice, 0 | 1)
        || !matches!(group, 0 | 1)
        || (group == 1 && (count != 0 || show_time_marker.is_some()))
        || (group == 0 && group_secret.is_some())
    {
        return 1;
    }
    // SAFETY: The native walk calls synchronously with this unique sink.
    let sink = unsafe { &mut *context.cast::<ParameterPresentationSink>() };
    if count > sink.remaining_bytes / option_bytes {
        return 1;
    }
    // SAFETY: The matched native host retains the name and rows for the callback.
    let Ok(name) = (unsafe { copy_native_text(name, name_length, 256) }) else {
        return 1;
    };
    let (target, name_len) = if group == 1 {
        if !valid_parameter_name(&name) {
            return 1;
        }
        let len = name.len();
        (EffectProcessorPresentationTarget::Group(name), len)
    } else {
        let path = crate::openfx_effect::openfx_parameter_path(&name);
        let len = path.len();
        (EffectProcessorPresentationTarget::Parameter(path), len)
    };
    let borrowed = if count == 0 {
        &[]
    } else {
        // SAFETY: The matched host retains this nonempty bounded array.
        unsafe { std::slice::from_raw_parts(options, count) }
    };
    let bytes = borrowed.iter().fold(
        std::mem::size_of::<EffectProcessorParameterPresentation>()
            + name_len
            + count * option_bytes,
        |bytes, option| {
            bytes.saturating_add(option.label_length).saturating_add(if string_choice == 1 {
                option.key_length
            } else {
                4
            })
        },
    );
    let Some(remaining) = sink.remaining_bytes.checked_sub(bytes) else {
        return 1;
    };
    let options = if borrowed.is_empty() {
        Box::default()
    } else {
        // SAFETY: The same native rows still live and fit the remaining owned budget.
        let Ok(options) =
            (unsafe { copy_native_choice_options(options, count, string_choice == 1) })
        else {
            return 1;
        };
        options.into_boxed_slice()
    };
    sink.remaining_bytes = remaining;
    sink.rows.push(EffectProcessorParameterPresentation {
        target,
        enabled,
        group_secret,
        show_time_marker,
        options,
    });
    0
}

unsafe fn decode_native_parameter(
    raw: &NativeParameterInfo,
) -> Result<OpenFxParameterDescription, String> {
    // SAFETY: The native host passes std::string storage valid for this callback.
    let name = unsafe { copy_native_text(raw.name, raw.name_length, 256)? };
    // SAFETY: The native host passes std::string storage valid for this callback.
    let label = unsafe { copy_native_text(raw.label, raw.label_length, 256)? };
    // SAFETY: The native host passes std::string storage valid for this callback.
    let hint = unsafe { copy_native_text(raw.hint, raw.hint_length, MAX_PARAMETER_HINT_BYTES)? };
    let choices = if matches!(raw.kind, 4 | 5) {
        // SAFETY: The matched C++ host owns the array for this callback.
        unsafe { copy_native_choice_options(raw.choices, raw.choice_count, raw.kind == 5)? }
    } else {
        if raw.choice_count != 0 {
            return Err("non-Choice parameter has choices".to_owned());
        }
        Vec::new()
    };
    let double_type = match raw.kind {
        1 | 7 | 8 => Some(match raw.double_type {
            0 => OpenFxDoubleType::Plain,
            1 => OpenFxDoubleType::Scale,
            2 => OpenFxDoubleType::Angle,
            3 if raw.kind == 7 => OpenFxDoubleType::Xy,
            4 if raw.kind == 7 => OpenFxDoubleType::XyAbsolute,
            5 if raw.kind == 1 => OpenFxDoubleType::X,
            6 if raw.kind == 1 => OpenFxDoubleType::XAbsolute,
            7 if raw.kind == 1 => OpenFxDoubleType::Y,
            8 if raw.kind == 1 => OpenFxDoubleType::YAbsolute,
            9 if raw.kind == 1 => OpenFxDoubleType::Time,
            10 if raw.kind == 1 => OpenFxDoubleType::AbsoluteTime,
            11 if raw.kind == 1 => OpenFxDoubleType::NormalisedX,
            12 if raw.kind == 1 => OpenFxDoubleType::NormalisedXAbsolute,
            13 if raw.kind == 1 => OpenFxDoubleType::NormalisedY,
            14 if raw.kind == 1 => OpenFxDoubleType::NormalisedYAbsolute,
            15 if raw.kind == 7 => OpenFxDoubleType::NormalisedXy,
            16 if raw.kind == 7 => OpenFxDoubleType::NormalisedXyAbsolute,
            _ => return Err("unsupported OpenFX Double interpretation".to_owned()),
        }),
        _ if raw.double_type == -1 => None,
        _ => return Err("non-Double parameter has Double metadata".to_owned()),
    };
    let spatial_defaults = if double_type.and_then(OpenFxDoubleType::spatial_axes).is_some() {
        Some(match raw.spatial_default_coordinates {
            0 => OpenFxSpatialDefaults::Canonical,
            1 => OpenFxSpatialDefaults::Normalised,
            _ => return Err("unsupported OpenFX spatial default coordinates".to_owned()),
        })
    } else {
        if raw.spatial_default_coordinates != -1 {
            return Err("non-spatial parameter has spatial default metadata".to_owned());
        }
        None
    };
    if raw.kind != 14 && (!raw.bytes_default.is_null() || raw.bytes_default_length != 0) {
        return Err("non-Bytes parameter declares binary storage".to_owned());
    }
    if raw.kind != NATIVE_PARAMETER_PARAMETRIC && !raw.parametric_default.is_null() {
        return Err("non-parametric parameter declares curve defaults".to_owned());
    }
    let default_value = match raw.kind {
        NATIVE_PARAMETER_PARAMETRIC => {
            // SAFETY: The native descriptor retains the typed Rust handle
            // throughout this synchronous description callback.
            let curves = unsafe { raw.parametric_default.as_ref() }
                .filter(|curves| parametric::admits(curves))
                .ok_or_else(|| "invalid OpenFX parametric default".to_owned())?;
            OpenFxParameterValue::ParametricCurves(curves.clone())
        }
        14 => {
            let length = raw.bytes_default_length;
            if length > mondrian_core::MAX_PARAMETER_BYTES
                || (length != 0 && raw.bytes_default.is_null())
            {
                return Err("invalid OpenFX Bytes default extent".to_owned());
            }
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(length).map_err(|error| error.to_string())?;
            if length != 0 {
                // SAFETY: the matched host owns this bounded range for the synchronous callback.
                bytes.extend_from_slice(unsafe {
                    std::slice::from_raw_parts(raw.bytes_default, length)
                });
            }
            OpenFxParameterValue::Bytes(
                mondrian_core::ParameterBytes::new(bytes).map_err(|error| error.to_string())?,
            )
        }
        5 | 6 | 13 => {
            // SAFETY: Native storage remains borrowed and live throughout this callback.
            let text = unsafe {
                copy_native_text(
                    raw.string_default,
                    raw.string_default_length,
                    if raw.kind == 5 {
                        256
                    } else {
                        OPENFX_MAX_STRING_BYTES
                    },
                )?
            };
            match raw.kind {
                5 => OpenFxParameterValue::StrChoice(text),
                13 => OpenFxParameterValue::Custom(text),
                _ => OpenFxParameterValue::String(text),
            }
        }
        kind => OpenFxParameterValue::from_native_numeric(kind, raw.default_value)
            .ok_or_else(|| "unsupported OpenFX parameter kind or default".to_owned())?,
    };
    let numeric_channels = default_value.numeric_layout().map_or_else(Vec::new, |(arity, _)| {
        (0..arity)
            .map(|index| OpenFxNumericChannel {
                minimum: raw.minimum[index],
                maximum: raw.maximum[index],
                display_minimum: raw.display_minimum[index],
                display_maximum: raw.display_maximum[index],
            })
            .collect()
    });
    let label_count = raw.parametric_channel_label_count;
    let parametric_channel_labels = if label_count == 0 {
        Vec::new()
    } else {
        let OpenFxParameterValue::ParametricCurves(curves) = &default_value else {
            return Err("non-parametric parameter declares curve channel labels".to_owned());
        };
        if label_count > curves.channels().len() || raw.parametric_channel_labels.is_null() {
            return Err("invalid OpenFX parametric channel label count".to_owned());
        }
        // SAFETY: The native descriptor and label views stay live through the callback.
        let labels =
            unsafe { std::slice::from_raw_parts(raw.parametric_channel_labels, label_count) };
        labels
            .iter()
            .map(|label| unsafe { copy_native_text(label.data, label.length, 256) })
            .collect::<Result<Vec<_>, _>>()?
    };
    let flag = |value| match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err("invalid OpenFX parameter flag".to_owned()),
    };
    let string_mode = if raw.kind == 6 {
        Some(match raw.string_mode {
            1 if raw.string_file_path_exists == -1 => OpenFxStringMode::SingleLine,
            2 if raw.string_file_path_exists == -1 => OpenFxStringMode::MultiLine,
            3 => OpenFxStringMode::FilePath { must_exist: flag(raw.string_file_path_exists)? },
            4 => OpenFxStringMode::DirectoryPath { must_exist: flag(raw.string_file_path_exists)? },
            5 if raw.string_file_path_exists == -1 => OpenFxStringMode::Label,
            6 if raw.string_file_path_exists == -1 => OpenFxStringMode::RichTextFormat,
            _ => {
                return Err(format!(
                    "invalid OpenFX String metadata for `{name}`: mode {}, path flag {}",
                    raw.string_mode, raw.string_file_path_exists
                ))
            }
        })
    } else {
        if raw.string_mode != 0 || raw.string_file_path_exists != -1 {
            return Err("non-String parameter has String metadata".to_owned());
        }
        None
    };
    Ok(OpenFxParameterDescription {
        name: name.clone(),
        label: if label.is_empty() { name } else { label },
        hint,
        default_value,
        choices,
        spatial_defaults,
        preferred_interpolation: match raw.preferred_interpolation {
            0 => mondrian_core::automation::ParameterInterpolation::Hold,
            1 => mondrian_core::automation::ParameterInterpolation::Linear,
            2 => mondrian_core::automation::ParameterInterpolation::Bezier,
            _ => return Err("invalid OpenFX preferred interpolation".to_owned()),
        },
        double_type,
        show_time_marker: flag(raw.show_time_marker)?,
        string_mode,
        numeric_channels,
        parametric_channel_labels,
        parametric_background: flag(raw.parametric_background)?,
        can_animate: flag(raw.can_animate)?,
        secret: flag(raw.secret)?,
        persistent: flag(raw.persistent)?,
        enabled: flag(raw.enabled)?,
    })
}

unsafe fn copy_native_text(
    pointer: *const c_char,
    length: usize,
    limit: usize,
) -> Result<String, String> {
    if pointer.is_null() || length > limit {
        return Err("OpenFX parameter text exceeds its bound".to_owned());
    }
    // SAFETY: The caller verifies the pointer and length and the native host
    // supplies live std::string storage for this callback.
    let bytes = unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), length) };
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| "OpenFX parameter text is not UTF-8".to_owned())
}

fn read_worker_request<T: DeserializeOwned>(
    expected_argument: &str,
) -> Result<(T, PathBuf), OpenFxHostError> {
    let mut args = std::env::args_os();
    let _executable = args.next();
    if args.next().as_deref() != Some(std::ffi::OsStr::new(expected_argument))
        || args.next().is_some()
    {
        return Err(invalid("unexpected OpenFX worker arguments"));
    }
    let request_path = std::env::var_os(REQUEST_ENV)
        .map(PathBuf::from)
        .ok_or_else(|| invalid("render request path is missing"))?;
    let response_path = std::env::var_os(RESPONSE_ENV)
        .map(PathBuf::from)
        .ok_or_else(|| invalid("render response path is missing"))?;
    let request_metadata = fs::metadata(&request_path)
        .map_err(|error| unavailable(format!("render request is unavailable: {error}")))?;
    if !request_metadata.is_file() || request_metadata.len() > MAX_WORKER_REQUEST_BYTES as u64 {
        return Err(invalid("render request exceeds its size limit"));
    }
    let request: T = serde_json::from_slice(
        &fs::read(request_path)
            .map_err(|error| unavailable(format!("render request is unavailable: {error}")))?,
    )
    .map_err(|error| invalid(format!("render request is malformed: {error}")))?;
    Ok((request, response_path))
}

fn write_worker_response<T: Serialize>(
    response_path: &Path,
    response: &T,
) -> Result<(), OpenFxHostError> {
    let response_bytes = serde_json::to_vec(response)
        .map_err(|error| invalid(format!("response encoding failed: {error}")))?;
    if response_bytes.len() as u64 > MAX_WORKER_RESPONSE_BYTES {
        return Err(invalid("OpenFX worker response exceeds its size limit"));
    }
    fs::write(response_path, response_bytes)
        .map_err(|error| unavailable(format!("render response write failed: {error}")))
}

fn validate_render_request(
    timing: &OpenFxRenderTiming,
    parameters: &BTreeMap<String, OpenFxParameterBinding>,
    frame: mondrian_effects::EffectFloatFrameView<'_>,
    checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
) -> Result<(), OpenFxHostError> {
    checkpoint()?;
    let extent = frame.extent();
    validate_frame(extent.width(), extent.height(), frame.pixels().len())?;
    validate_timing(timing)?;
    validate_native_sampling(extent.width(), extent.height(), frame.sampling())?;
    validate_parameters(parameters)?;
    frame.validate_controlled(&mut || checkpoint())
}

// Project only the actual invocation's checked sampling into the native ABI.
// PAR is sample shape and must never absorb a Reduced/nonuniform density.
fn validate_native_sampling(
    width: u32,
    height: u32,
    sampling: mondrian_core::ImageSampling,
) -> Result<(), OpenFxHostError> {
    let [sx, sy] = sampling.render_scale().map(|axis| axis.to_f64());
    let canonical = [
        f64::from(width) * sampling.sample_aspect_ratio().to_f64() / sx,
        f64::from(height) / sy,
    ];
    if canonical.iter().any(|axis| !axis.is_finite() || *axis <= 0.0) {
        return Err(invalid(
            "OpenFX canonical frame extent is not representable",
        ));
    }
    Ok(())
}

fn validate_frame(width: u32, height: u32, pixels: usize) -> Result<usize, OpenFxHostError> {
    let count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| invalid("frame dimensions overflow"))?;
    if width == 0
        || height == 0
        || width > MAX_FRAME_AXIS
        || height > MAX_FRAME_AXIS
        || pixels != count
    {
        return Err(invalid(
            "frame dimensions or pixel count exceed the admitted contract",
        ));
    }
    count
        .checked_mul(size_of::<[f32; 4]>())
        .ok_or_else(|| invalid("frame size overflows"))
}

fn valid_native_frame_range(first: f64, last: f64) -> bool {
    first.is_finite() && last.is_finite() && first <= last
}

/// Nominal Clip metadata can be unbounded. An endpoint must still leave at
/// least one finite time in the domain. This does not admit a render time or
/// authorize an upstream fetch; those retain their original owner checks.
fn valid_native_nominal_frame_range(first: f64, last: f64) -> bool {
    !first.is_nan()
        && !last.is_nan()
        && first != f64::INFINITY
        && last != f64::NEG_INFINITY
        && first <= last
}

/// Inclusive image-frame coordinates cover the last image's full unit period.
/// Native render/query time stays fractional. Subtraction avoids losing the
/// exclusive edge when `last + 1` rounds back to a large absolute frame origin.
/// This image-grid check does not replace the exact Timeline/source capability.
fn admits_native_frame_sample(first: f64, last: f64, time: f64) -> bool {
    valid_native_frame_range(first, last)
        && time.is_finite()
        && time >= first
        && (time <= last || time - last < 1.0)
}

fn validate_timing(timing: &OpenFxRenderTiming) -> Result<(), OpenFxHostError> {
    if !timing.frame_rate.is_finite()
        || timing.frame_rate <= 0.0
        || !admits_native_frame_sample(timing.first_frame, timing.last_frame, timing.frame)
    {
        return Err(invalid("OpenFX frame timing is invalid"));
    }
    Ok(())
}

fn validate_parameters(
    parameters: &BTreeMap<String, OpenFxParameterBinding>,
) -> Result<(), OpenFxHostError> {
    validate_parameter_values(parameters.iter().map(|(name, binding)| (name, &binding.value)))?;
    for binding in parameters.values() {
        if matches!(
            binding.query_mode,
            OpenFxParameterQueryMode::HeldBytes { .. }
        ) && !matches!(binding.value, OpenFxParameterValue::Bytes(_))
        {
            return Err(invalid("held Bytes curve requires a Bytes binding"));
        }
        match &binding.value {
            OpenFxParameterValue::Custom(_)
                if !matches!(binding.query_mode, OpenFxParameterQueryMode::Constant {}) =>
            {
                return Err(invalid("OpenFX Custom requires a constant binding"));
            }
            OpenFxParameterValue::ParametricCurves(_)
                if !matches!(
                    binding.query_mode,
                    OpenFxParameterQueryMode::Constant {} | OpenFxParameterQueryMode::Curve { .. }
                ) =>
            {
                return Err(invalid(
                    "OpenFX Parametric requires a constant or complete author curve",
                ));
            }
            _ => {}
        }
        if matches!(
            binding.query_mode,
            OpenFxParameterQueryMode::IdentityTime {}
                | OpenFxParameterQueryMode::TransitionProgress { .. }
        ) && !matches!(binding.value, OpenFxParameterValue::Double(_))
        {
            return Err(invalid(
                "host time function requires a scalar Double parameter",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
fn validate_parameter_values_map(
    parameters: &BTreeMap<String, OpenFxParameterValue>,
) -> Result<(), OpenFxHostError> {
    validate_parameter_values(parameters.iter())
}

fn valid_parameter_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_PARAMETER_NAME_BYTES
        && name.bytes().all(|byte| (b' '..=b'~').contains(&byte))
}

fn validate_parameter_values<'a>(
    parameters: impl ExactSizeIterator<Item = (&'a String, &'a OpenFxParameterValue)>,
) -> Result<(), OpenFxHostError> {
    if parameters.len() > MAX_PARAMETERS {
        return Err(invalid("too many OpenFX parameters"));
    }
    let mut string_bytes = 0;
    for (name, value) in parameters {
        if !valid_parameter_name(name) {
            return Err(invalid("OpenFX parameter name is invalid"));
        }
        if let OpenFxParameterValue::ParametricCurves(curves) = value
            && !parametric::admits(curves)
        {
            return Err(invalid(
                "OpenFX Parametric shape exceeds its binding budget",
            ));
        }
        if let Some((arity, _)) = value.numeric_layout()
            && value.native_fields().1[..arity].iter().any(|value| !value.is_finite())
        {
            return Err(invalid("OpenFX parameter value must be finite"));
        }
        if let OpenFxParameterValue::StrChoice(value) = value
            && !valid_str_choice_key(value)
        {
            return Err(invalid("OpenFX StrChoice key is invalid"));
        }
        if let OpenFxParameterValue::Choice(value) = value
            && *value < 0
        {
            return Err(invalid("OpenFX Choice index must be nonnegative"));
        }
        if let OpenFxParameterValue::String(value) | OpenFxParameterValue::Custom(value) = value
            && (value.len() > OPENFX_MAX_STRING_BYTES || value.contains('\0'))
        {
            return Err(invalid(
                "OpenFX String or Custom value is oversized or contains NUL",
            ));
        }
        if let OpenFxParameterValue::String(value)
        | OpenFxParameterValue::StrChoice(value)
        | OpenFxParameterValue::Custom(value) = value
        {
            string_bytes += value.len();
            if string_bytes > MAX_PARAMETER_STRING_BYTES {
                return Err(invalid(
                    "OpenFX parameter strings exceed the snapshot budget",
                ));
            }
        }
    }
    Ok(())
}

fn verified_plugin_selection(
    inspection: &OpenFxBinaryInspection,
    plugin: &OpenFxPluginDescriptor,
    checkpoint: &mut impl FnMut() -> Result<(), OpenFxHostError>,
) -> Result<PathBuf, OpenFxHostError> {
    let bundle = selected_plugin_bundle(inspection, plugin)?;
    if !inspection
        .binary_content()
        .matches_with_checkpoint(&inspection.binary_path, checkpoint)?
    {
        return Err(invalid("selected OpenFX binary changed since discovery"));
    }
    Ok(bundle)
}

fn selected_plugin_bundle(
    inspection: &OpenFxBinaryInspection,
    plugin: &OpenFxPluginDescriptor,
) -> Result<PathBuf, OpenFxHostError> {
    inspection.require_plugin(plugin)?;
    let bundle = bundle_for_binary(&inspection.binary_path)?;
    if resolve_openfx_bundle(&bundle)? != inspection.binary_path {
        return Err(invalid("selected OpenFX binary changed since discovery"));
    }
    Ok(bundle)
}

fn worker_binary_selection_matches(binary: &Path, bundle: &Path) -> Result<bool, OpenFxHostError> {
    Ok(binary.is_absolute() && bundle.is_absolute() && resolve_openfx_bundle(bundle)? == binary)
}

fn verify_worker_binary(binary: &Path, bundle: &Path, sha256: &str) -> Result<(), OpenFxHostError> {
    if !worker_binary_selection_matches(binary, bundle)? || sha256_file(binary)? != sha256 {
        return Err(invalid(
            "worker received an invalid or changed OpenFX binary",
        ));
    }
    Ok(())
}

fn valid_control_labels(label: &str, hint: &str) -> bool {
    !label.is_empty()
        && label.len() <= 256
        && !label.chars().any(char::is_control)
        && hint.len() <= MAX_PARAMETER_HINT_BYTES
        && !hint.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

fn validate_description(
    description: &OpenFxFilterDescription,
    identifier: &str,
) -> Result<(), OpenFxHostError> {
    description::clips::validate(&description.clips)?;
    if description.identifier != identifier
        || description.parameters.len().saturating_add(description.buttons.len()) > MAX_PARAMETERS
    {
        return Err(invalid(
            "OpenFX filter description has an invalid identity or size",
        ));
    }
    if description.label.is_empty()
        || description.label.len() > 256
        || description.label.chars().any(char::is_control)
    {
        return Err(invalid("OpenFX filter display name is invalid"));
    }
    let mut names = std::collections::BTreeSet::new();
    for button in &description.buttons {
        if !names.insert(&button.name)
            || !valid_parameter_name(&button.name)
            || !valid_control_labels(&button.label, &button.hint)
        {
            return Err(invalid("invalid OpenFX button description"));
        }
    }
    validate_parameter_values(
        description
            .parameters
            .iter()
            .map(|parameter| (&parameter.name, &parameter.default_value)),
    )?;
    for parameter in &description.parameters {
        let spatial_axes = parameter.double_type.and_then(OpenFxDoubleType::spatial_axes);
        if parameter.show_time_marker
            && parameter.double_type != Some(OpenFxDoubleType::AbsoluteTime)
        {
            return Err(invalid(
                "OpenFX time marker requires a scalar AbsoluteTime parameter",
            ));
        }
        if parameter.spatial_defaults.is_some() != spatial_axes.is_some() {
            return Err(invalid(
                "OpenFX spatial metadata does not match its interpretation",
            ));
        }
        let name = &parameter.name;
        if !names.insert(name) || !valid_control_labels(&parameter.label, &parameter.hint) {
            return Err(invalid("OpenFX filter parameter text is invalid"));
        }
        if !matches!(
            parameter.default_value,
            OpenFxParameterValue::Choice(_) | OpenFxParameterValue::StrChoice(_)
        ) && !parameter.choices.is_empty()
        {
            return Err(invalid("non-Choice parameter has choices"));
        }
        if matches!(parameter.default_value, OpenFxParameterValue::String(_))
            != parameter.string_mode.is_some()
        {
            return Err(invalid(
                "OpenFX String metadata does not match its parameter kind",
            ));
        }
        let labels = &parameter.parametric_channel_labels;
        if !labels.is_empty()
            && !matches!(&parameter.default_value, OpenFxParameterValue::ParametricCurves(curves)
                if labels.len() <= curves.channels().len()
                    && labels.iter().all(|label| label.len() <= 256 && !label.contains('\0')))
        {
            return Err(invalid(
                "OpenFX curve channel labels do not match the parameter",
            ));
        }
        match &parameter.default_value {
            OpenFxParameterValue::Choice(_) | OpenFxParameterValue::StrChoice(_) => {
                let default_key = match &parameter.default_value {
                    OpenFxParameterValue::Choice(index) => index.to_string(),
                    OpenFxParameterValue::StrChoice(key) => key.clone(),
                    _ => return Err(invalid("expected a choice default")),
                };
                let mut keys = std::collections::BTreeSet::new();
                let mut ranks = std::collections::BTreeSet::new();
                if parameter.choices.is_empty()
                    || parameter.choices.len() > usize::from(MAX_CHOICE_OPTIONS)
                    || !parameter.choices.iter().any(|option| option.key == default_key)
                    || parameter.preferred_interpolation
                        != mondrian_core::automation::ParameterInterpolation::Hold
                    || parameter.double_type.is_some()
                    || !parameter.numeric_channels.is_empty()
                    || parameter.choices.iter().enumerate().any(|(index, option)| {
                        option.key.trim().is_empty()
                            || option.key.len() > 256
                            || option.key.chars().any(char::is_control)
                            || !keys.insert(&option.key)
                            || (matches!(parameter.default_value, OpenFxParameterValue::Choice(_))
                                && option.key != index.to_string())
                            || option.label.trim().is_empty()
                            || option.label.len() > 256
                            || option.label.chars().any(char::is_control)
                            || option.display_rank.is_some()
                                != parameter.choices[0].display_rank.is_some()
                            || option.display_rank.is_some_and(|rank| !ranks.insert(rank))
                    })
                {
                    return Err(invalid(
                        "OpenFX Choice default, options or visual order is invalid",
                    ));
                }
            }
            OpenFxParameterValue::Boolean(_)
            | OpenFxParameterValue::String(_)
            | OpenFxParameterValue::Custom(_)
            | OpenFxParameterValue::Bytes(_)
            | OpenFxParameterValue::ParametricCurves(_) => {
                if parameter.preferred_interpolation
                    != mondrian_core::automation::ParameterInterpolation::Hold
                    || parameter.double_type.is_some()
                    || !parameter.numeric_channels.is_empty()
                {
                    return Err(invalid(
                        "OpenFX discrete parameter has invalid interpolation or numeric bounds",
                    ));
                }
            }
            value => {
                let (arity, integer) =
                    value.numeric_layout().ok_or_else(|| invalid("expected numeric parameter"))?;
                let needs_semantic = matches!(
                    value,
                    OpenFxParameterValue::Double(_)
                        | OpenFxParameterValue::Double2(_)
                        | OpenFxParameterValue::Double3(_)
                );
                if parameter.double_type.is_some() != needs_semantic
                    || parameter
                        .double_type
                        .and_then(OpenFxDoubleType::required_arity)
                        .is_some_and(|required| required != arity)
                    || parameter.numeric_channels.len() != arity
                {
                    return Err(invalid(
                        "OpenFX numeric metadata does not match its value shape",
                    ));
                }
                let defaults = value.native_fields().1;
                for (index, channel) in parameter.numeric_channels.iter().enumerate() {
                    let bounds = [
                        channel.minimum,
                        channel.maximum,
                        channel.display_minimum,
                        channel.display_maximum,
                    ];
                    if bounds.iter().any(|bound| {
                        !bound.is_finite() || (integer && checked_openfx_integer(*bound).is_none())
                    }) || channel.minimum > channel.maximum
                        || channel.display_minimum > channel.display_maximum
                        || channel.display_minimum.max(channel.minimum)
                            > channel.display_maximum.min(channel.maximum)
                        || (parameter.spatial_defaults != Some(OpenFxSpatialDefaults::Normalised)
                            && (defaults[index] < channel.minimum
                                || defaults[index] > channel.maximum))
                    {
                        return Err(invalid(
                            "OpenFX numeric component default or range is invalid",
                        ));
                    }
                }
            }
        }
    }
    description::group_layout::validate(&description.group_layout, &names)
}

fn bundle_for_binary(binary: &Path) -> Result<PathBuf, OpenFxHostError> {
    let bundle = binary
        .ancestors()
        .find(|ancestor| {
            ancestor
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("bundle"))
        })
        .ok_or_else(|| invalid("rendering requires a selected .ofx.bundle"))?;
    if !bundle
        .file_name()
        .is_some_and(|name| name.to_string_lossy().to_ascii_lowercase().ends_with(".ofx.bundle"))
    {
        return Err(invalid("rendering requires a selected .ofx.bundle"));
    }
    Ok(bundle.to_path_buf())
}

fn native_string(path: &Path) -> Result<CString, OpenFxHostError> {
    CString::new(
        path.to_str()
            .ok_or_else(|| invalid("OpenFX native path is not valid Unicode"))?,
    )
    .map_err(|_| invalid("OpenFX native path contains a null byte"))
}

fn invalid(reason: impl Into<String>) -> OpenFxHostError {
    OpenFxHostError::Invalid(reason.into())
}

fn unavailable(reason: impl Into<String>) -> OpenFxHostError {
    OpenFxHostError::Unavailable(reason.into())
}

#[cfg(test)]
/// Shared bounded child qualification for native adapter tests.
pub(crate) mod shared_frame_tests {
    use super::*;

    #[test]
    fn raster_extent_controls_float32_storage_size() {
        let cinema_pixels = 4096 * 2160;
        assert_eq!(
            validate_frame(4096, 2160, cinema_pixels).unwrap(),
            cinema_pixels * size_of::<[f32; 4]>()
        );
        assert!(validate_frame(4096, 2160, cinema_pixels - 1).is_err());
        assert!(validate_frame(0, 2160, 0).is_err());

        let limit = MAX_FRAME_AXIS as usize;
        assert_eq!(
            validate_frame(MAX_FRAME_AXIS, MAX_FRAME_AXIS, limit * limit).unwrap(),
            MAX_FRAME_BYTES
        );
        assert!(validate_frame(MAX_FRAME_AXIS + 1, 1, limit + 1).is_err());
        assert!(validate_frame(1, MAX_FRAME_AXIS + 1, limit + 1).is_err());
    }

    pub(crate) fn expected_viewport_extent(bytes: usize) -> usize {
        #[cfg(target_os = "macos")]
        {
            // SAFETY: sysconf queries the platform page size.
            let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            assert!(page > 0);
            bytes.next_multiple_of(page as usize)
        }
        #[cfg(not(target_os = "macos"))]
        bytes
    }

    #[test]
    fn actual_sampling_admits_reduced_nonuniform_and_maximum_typed_par() {
        let format = mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightFloat,
        );
        let timing = OpenFxRenderTiming {
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 1.0,
        };
        let par = mondrian_core::SampleAspectRatio::new(u32::MAX, 1).unwrap();
        for scale in [
            [mondrian_core::Rational::new(1, 1); 2],
            [mondrian_core::Rational::new(1, 2); 2],
            [
                mondrian_core::Rational::new(1, 1),
                mondrian_core::Rational::new(2, 3),
            ],
        ] {
            let sampling = mondrian_core::ImageSampling::new(par, scale).unwrap();
            let frame = EffectFloatFrame::from_pixels(
                mondrian_effects::EffectFrameExtent::new(3, 2),
                format,
                sampling,
                vec![[0.0; 4]; 6],
            )
            .unwrap();
            validate_render_request(&timing, &BTreeMap::new(), frame.view(), &mut || Ok(()))
                .expect("positive typed density and sample shape have finite canonical extents");
        }
    }

    #[test]
    /// Refuse invalid native geometry before module loading or host ownership.
    pub(crate) fn native_canonical_geometry_overflow_refuses_before_binary_loading() {
        let binary = CString::new("missing-geometry-fixture.ofx").expect("binary");
        let bundle = CString::new("missing-geometry-fixture.ofx.bundle").expect("bundle");
        let identifier = CString::new("test.geometry").expect("identifier");
        let input = [[0.0_f32; 4]; 6];
        // SAFETY: This aligned array is borrowed as its exact byte extent only
        // during the synchronous native validation call; no binary is available.
        let bytes = unsafe {
            std::slice::from_raw_parts(input.as_ptr().cast(), std::mem::size_of_val(&input))
        };
        let mut info = NativeFrameInfo {
            callback_workers: 1,
            source_alpha: 0,
            width: 3,
            height: 2,
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 1.0,
            pixel_aspect_ratio: f64::MAX,
            render_scale: [1.0; 2],

            project_width: 3,
            project_height: 2,
            project_pixel_aspect_ratio: 1.0,
        };
        assert_eq!(
            NativeSession::create(
                mondrian_core::EffectProcessorOwnerId::new(),
                &binary,
                &bundle,
                &identifier,
                bytes,
                &info,
                &[]
            )
            .err(),
            Some(2)
        );
        info.pixel_aspect_ratio = 1.0;
        for scale in [
            [0.0, 1.0],
            [-1.0, 1.0],
            [f64::NAN, 1.0],
            [1.0, f64::INFINITY],
            [f64::from_bits(1), 1.0],
        ] {
            info.render_scale = scale;
            assert_eq!(
                NativeSession::create(
                    mondrian_core::EffectProcessorOwnerId::new(),
                    &binary,
                    &bundle,
                    &identifier,
                    bytes,
                    &info,
                    &[],
                )
                .err(),
                Some(2),
                "invalid raw ABI scale refuses before binary loading: {scale:?}"
            );
        }
    }

    #[test]
    fn native_invalid_project_geometry_refuses_before_binary_loading() {
        let binary = CString::new("must-not-load-project-geometry.ofx").unwrap();
        let bundle = CString::new("must-not-load-project-geometry.ofx.bundle").unwrap();
        let identifier = CString::new("test.geometry").unwrap();
        let input = [[0.0_f32; 4]; 15];
        // SAFETY: the complete aligned array is borrowed only for this call.
        let bytes = unsafe {
            std::slice::from_raw_parts(input.as_ptr().cast(), std::mem::size_of_val(&input))
        };
        for (project_width, project_height, project_par) in [
            (0, 7, 2.0),
            (10, 0, 2.0),
            (10, 7, 0.0),
            (10, 7, -1.0),
            (10, 7, f64::NAN),
            (10, 7, f64::INFINITY),
        ] {
            let info = NativeFrameInfo {
                callback_workers: 1,
                source_alpha: 0,
                width: 3,
                height: 5,
                project_width,
                project_height,
                project_pixel_aspect_ratio: project_par,
                frame: 0.0,
                frame_rate: 24.0,
                first_frame: 0.0,
                last_frame: 100.0,
                pixel_aspect_ratio: 1.0,
                render_scale: [1.0; 2],
            };
            assert_eq!(
                NativeSession::create(
                    mondrian_core::EffectProcessorOwnerId::new(),
                    &binary,
                    &bundle,
                    &identifier,
                    bytes,
                    &info,
                    &[],
                )
                .err(),
                Some(2)
            );
        }
    }

    #[test]
    #[ignore = "owned SessionProbe project_geometry in the existing bounded supervised qualification child"]
    fn native_project_geometry_rebinding_refuses_before_actions_and_preserves_original_owner() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_project_geometry_rebinding_refuses_before_actions_and_preserves_original_owner";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "project_geometry")],
        ) {
            return;
        }
        let path = resolve_openfx_binary(&PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").expect("owned geometry probe"),
        ))
        .unwrap();
        let bundle =
            path.ancestors().find(|p| p.extension().is_some_and(|e| e == "bundle")).unwrap();
        let binary = native_string(&path).unwrap();
        let bundle = native_string(bundle).unwrap();
        let identifier = CString::new("uk.co.thefoundry.BasicGainPlugin").unwrap();
        let name = CString::new("scale").unwrap();
        let parameters = [NativeParameter {
            name: name.as_ptr(),
            query_mode: 0,
            kind: 1,
            value: [0.5, 0.0, 0.0, 0.0],
            payload: std::ptr::null(),
            payload_length: 0,
            query: None,
            query_context: std::ptr::null(),
            viewer_edit_confirmed: 0,
            query_revision: 0,
        }];
        let input = [[-0.25_f32, 0.5, 2.0, 0.25]; 15];
        // SAFETY: the aligned complete input stays alive throughout these synchronous calls.
        let bytes = unsafe {
            std::slice::from_raw_parts(input.as_ptr().cast(), std::mem::size_of_val(&input))
        };
        let mut info = NativeFrameInfo {
            callback_workers: 1,
            source_alpha: 0,
            width: 3,
            height: 5,
            project_width: 10,
            project_height: 7,
            project_pixel_aspect_ratio: 2.0,
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 100.0,
            pixel_aspect_ratio: 1.0,
            render_scale: [1.0; 2],
        };
        let mut session = NativeSession::create(
            mondrian_core::EffectProcessorOwnerId::new(),
            &binary,
            &bundle,
            &identifier,
            bytes,
            &info,
            &parameters,
        )
        .unwrap();
        let mut output = vec![0xa5; bytes.len()];
        assert_eq!(
            session.render(bytes, &mut output, &info, &parameters),
            Ok(mondrian_core::ColorFrameAlpha::StraightFloat)
        );
        let first = session.take_feedback().unwrap();
        for (width, height, par) in [(12, 7, 2.0), (10, 9, 2.0), (10, 7, 1.0), (0, 7, 2.0)] {
            info.project_width = width;
            info.project_height = height;
            info.project_pixel_aspect_ratio = par;
            output.fill(0xa5);
            assert_eq!(
                session.render(bytes, &mut output, &info, &parameters),
                Err(NativeRenderError::Rejected(2))
            );
            assert!(output.iter().all(|byte| *byte == 0xa5));
            assert!(session.take_feedback().is_none());
        }
        info.project_width = 10;
        info.project_height = 7;
        info.project_pixel_aspect_ratio = 2.0;
        info.frame = 6.0;
        info.pixel_aspect_ratio = 1.2; // Legal image change, with unchanged project binding.
        assert_eq!(
            session.render(bytes, &mut output, &info, &parameters),
            Ok(mondrian_core::ColorFrameAlpha::StraightFloat)
        );
        let recovered = session.take_feedback().unwrap();
        assert_eq!(recovered.native_owner(), first.native_owner());
        assert_eq!(
            recovered.invocation(),
            first.invocation() + 1,
            "refused geometry ran no native invocation"
        );
        let literal = [[0.1875_f32, 0.359375, 1.075, 0.125]; 15];
        let expected: Vec<u8> = literal
            .iter()
            .flat_map(|pixel| pixel.iter().flat_map(|v| v.to_ne_bytes()))
            .collect();
        assert_eq!(output, expected);
    }

    #[test]
    fn angle_description_preserves_degree_values_and_rejects_non_double_shapes() {
        let mut raw = NativeParameterInfo {
            name: c"angle".as_ptr(),
            name_length: 5,
            label: c"Angle".as_ptr(),
            label_length: 5,
            hint: c"Unwrapped degrees".as_ptr(),
            hint_length: 17,
            kind: 1,
            preferred_interpolation: 1,
            double_type: 2,
            spatial_default_coordinates: -1,
            show_time_marker: 0,
            default_value: [350.0; 4],
            minimum: [-1440.0; 4],
            maximum: [1440.0; 4],
            display_minimum: [-720.0; 4],
            display_maximum: [720.0; 4],
            can_animate: 1,
            secret: 0,
            persistent: 1,
            enabled: 1,
            choices: core::ptr::null(),
            choice_count: 0,
            string_default: core::ptr::null(),
            string_default_length: 0,
            string_mode: 0,
            string_file_path_exists: -1,
            bytes_default: core::ptr::null(),
            bytes_default_length: 0,
            parent: c"".as_ptr(),
            parent_length: 0,
            group_open: 0,
            parametric_default: std::ptr::null(),
            parametric_channel_labels: std::ptr::null(),
            parametric_channel_label_count: 0,
            parametric_background: 0,
        };
        // SAFETY: all text points to the exact declared static byte extents;
        // this scalar has no native choices or string-value storage.
        let decode = |raw: &NativeParameterInfo| unsafe { decode_native_parameter(raw) };
        let parameter = decode(&raw).expect("native scalar Angle code2");
        assert_eq!(parameter.double_type, Some(OpenFxDoubleType::Angle));
        assert_eq!(parameter.default_value, OpenFxParameterValue::Double(350.0));
        assert_eq!(
            parameter.numeric_channels[0],
            OpenFxNumericChannel {
                minimum: -1440.0,
                maximum: 1440.0,
                display_minimum: -720.0,
                display_maximum: 720.0,
            }
        );
        let description = OpenFxFilterDescription {
            backend: OpenFxRenderBackend::Cpu,
            frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
            instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
            buttons: Vec::new(),
            group_layout: Vec::new(),
            clips: crate::openfx_host::openfx_description_clips_fixture(),
            identifier: "test.angle".into(),
            label: "Angle".into(),
            parameters: vec![parameter],
        };
        validate_description(&description, "test.angle").unwrap();
        for (semantic, code, tag) in [
            (OpenFxDoubleType::Plain, 0, "plain"),
            (OpenFxDoubleType::Scale, 1, "scale"),
            (OpenFxDoubleType::Angle, 2, "angle"),
        ] {
            raw.double_type = code;
            assert_eq!(decode(&raw).unwrap().double_type, Some(semantic));
            assert_eq!(
                serde_json::to_value(semantic).unwrap(),
                serde_json::json!(tag)
            );
        }
        raw.double_type = 2;
        for native_kind in [2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 14] {
            raw.kind = native_kind;
            assert!(
                decode(&raw).is_err(),
                "Angle requires Double components, kind={native_kind}"
            );
        }
        raw.default_value = [350.0, 370.0, -720.0, 0.0];
        for (kind, value) in [
            (7, OpenFxParameterValue::Double2([350.0, 370.0])),
            (8, OpenFxParameterValue::Double3([350.0, 370.0, -720.0])),
        ] {
            raw.kind = kind;
            let parameter = decode(&raw).unwrap();
            assert_eq!(parameter.default_value, value);
            assert_eq!(parameter.double_type, Some(OpenFxDoubleType::Angle));
            let mut compound = description.clone();
            compound.parameters[0] = parameter;
            let roundtrip: OpenFxFilterDescription =
                serde_json::from_slice(&serde_json::to_vec(&compound).unwrap()).unwrap();
            validate_description(&roundtrip, "test.angle").unwrap();

            let mut forged = roundtrip;
            forged.parameters[0].double_type = Some(OpenFxDoubleType::Time);
            assert!(validate_description(&forged, "test.angle").is_err());
        }
        raw.kind = 1;
        for code in [-1, 3, i32::MAX] {
            raw.double_type = code;
            assert!(decode(&raw).is_err());
        }
        assert!(serde_json::from_value::<OpenFxDoubleType>(serde_json::json!("unknown")).is_err());
        for value in [-1080.0, 370.0, 1080.0] {
            let mut unwrapped = description.clone();
            unwrapped.parameters[0].default_value = OpenFxParameterValue::Double(value);
            validate_description(&unwrapped, "test.angle").unwrap();
            assert_eq!(
                unwrapped.parameters[0].default_value,
                OpenFxParameterValue::Double(value)
            );
        }
    }

    #[test]
    fn spatial_descriptor_defaults_require_paired_semantics_and_defer_only_normalised_seed_bounds()
    {
        let mut description = OpenFxFilterDescription {
            backend: OpenFxRenderBackend::Cpu,
            frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
            instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
            buttons: Vec::new(),
            group_layout: Vec::new(),
            clips: crate::openfx_host::openfx_description_clips_fixture(),
            identifier: "test.spatial".into(),
            label: "Spatial".into(),
            parameters: vec![OpenFxParameterDescription {
                name: "position".into(),
                label: "Position".into(),
                hint: String::new(),
                default_value: OpenFxParameterValue::Double2([0.5, 0.25]),
                choices: Vec::new(),
                preferred_interpolation: mondrian_core::automation::ParameterInterpolation::Linear,
                double_type: Some(OpenFxDoubleType::XyAbsolute),
                spatial_defaults: Some(OpenFxSpatialDefaults::Normalised),
                show_time_marker: false,
                string_mode: None,
                parametric_channel_labels: Vec::new(),
                parametric_background: false,
                numeric_channels: vec![
                    OpenFxNumericChannel {
                        minimum: 1.0,
                        maximum: 100.0,
                        display_minimum: 1.0,
                        display_maximum: 100.0,
                    },
                    OpenFxNumericChannel {
                        minimum: 0.0,
                        maximum: 100.0,
                        display_minimum: 0.0,
                        display_maximum: 100.0,
                    },
                ],
                can_animate: true,
                secret: false,
                persistent: true,
                enabled: true,
            }],
        };
        validate_description(&description, "test.spatial")
            .expect("raw Normalised seed is not a canonical default");
        let mut legacy = description.clone();
        let parameter = &mut legacy.parameters[0];
        parameter.double_type = Some(OpenFxDoubleType::NormalisedXyAbsolute);
        parameter.spatial_defaults = None;
        assert!(validate_description(&legacy, "test.spatial").is_err());
        legacy.parameters[0].numeric_channels[0].minimum = 0.0;
        validate_description(&legacy, "test.spatial").expect("in-range legacy default");
        legacy.parameters[0].double_type = Some(OpenFxDoubleType::NormalisedXAbsolute);
        assert!(validate_description(&legacy, "test.spatial").is_err());
        description.parameters[0].spatial_defaults = Some(OpenFxSpatialDefaults::Canonical);
        assert!(
            validate_description(&description, "test.spatial").is_err(),
            "canonical default still obeys hard bounds"
        );
        description.parameters[0].spatial_defaults = None;
        assert!(
            validate_description(&description, "test.spatial").is_err(),
            "spatial meaning needs explicit default coordinates"
        );
        description.parameters[0].spatial_defaults = Some(OpenFxSpatialDefaults::Normalised);
        description.parameters[0].double_type = Some(OpenFxDoubleType::Plain);
        assert!(
            validate_description(&description, "test.spatial").is_err(),
            "Plain cannot smuggle Normalised defaults"
        );
        description.parameters[0].double_type = Some(OpenFxDoubleType::XyAbsolute);
        for value in [
            OpenFxParameterValue::Double(0.5),
            OpenFxParameterValue::Double3([0.5; 3]),
            OpenFxParameterValue::Double2([f64::INFINITY, 0.25]),
        ] {
            description.parameters[0].default_value = value;
            assert!(
                validate_description(&description, "test.spatial").is_err(),
                "shape/finiteness remain strict"
            );
        }
    }

    #[test]
    fn compound_descriptors_preserve_shapes_and_reject_invalid_sibling_channels() {
        let values = [
            OpenFxParameterValue::Double2([0.12500000000000003, 0.75]),
            OpenFxParameterValue::Double3([-0.5000000000000001, 0.0, 0.75]),
            OpenFxParameterValue::Rgb([0.10000000000000002, 0.2, 0.3]),
            OpenFxParameterValue::Rgba([0.12500000000000003, 0.25, 0.5, 0.75]),
            OpenFxParameterValue::Integer2([i32::MIN, i32::MAX]),
            OpenFxParameterValue::Integer3([i32::MIN, 0, i32::MAX]),
        ];
        for (index, value) in values.into_iter().enumerate() {
            let (arity, integer) = value.numeric_layout().expect("numeric shape");
            assert_eq!(value.native_fields().0, index as c_int + 7);
            assert_eq!(
                serde_json::from_str::<OpenFxParameterValue>(
                    &serde_json::to_string(&value).expect("serialize")
                )
                .expect("deserialize"),
                value
            );
            let mut description = OpenFxFilterDescription {
                backend: OpenFxRenderBackend::Cpu,
                frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
                instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
                buttons: Vec::new(),
                group_layout: Vec::new(),
                clips: crate::openfx_host::openfx_description_clips_fixture(),
                identifier: "test.compound".into(),
                label: "Compound".into(),
                parameters: vec![OpenFxParameterDescription {
                    name: "compound".into(),
                    label: "Compound".into(),
                    hint: String::new(),
                    double_type: matches!(
                        value,
                        OpenFxParameterValue::Double2(_) | OpenFxParameterValue::Double3(_)
                    )
                    .then_some(OpenFxDoubleType::Plain),
                    spatial_defaults: None,
                    show_time_marker: false,
                    default_value: value,
                    choices: Vec::new(),
                    preferred_interpolation:
                        mondrian_core::automation::ParameterInterpolation::Linear,
                    string_mode: None,
                    parametric_channel_labels: Vec::new(),
                    parametric_background: false,
                    numeric_channels: (0..arity)
                        .map(|channel| OpenFxNumericChannel {
                            minimum: if integer {
                                f64::from(i32::MIN)
                            } else {
                                -(channel as f64 + 1.0)
                            },
                            maximum: if integer {
                                f64::from(i32::MAX)
                            } else {
                                channel as f64 + 1.0
                            },
                            display_minimum: if integer { f64::from(i32::MIN) } else { -1.0 },
                            display_maximum: if integer { f64::from(i32::MAX) } else { 1.0 },
                        })
                        .collect(),
                    can_animate: false,
                    secret: false,
                    persistent: true,
                    enabled: true,
                }],
            };
            assert!(validate_description(&description, "test.compound").is_ok());
            let original = description.clone();
            description.parameters[0].numeric_channels.pop();
            assert!(validate_description(&description, "test.compound").is_err());
            description = original.clone();
            description.parameters[0].numeric_channels[arity - 1].maximum = 0.0;
            assert!(validate_description(&description, "test.compound").is_err());
            description = original.clone();
            description.parameters[0].numeric_channels[arity - 1].display_minimum = f64::NAN;
            assert!(validate_description(&description, "test.compound").is_err());
            description = original;
            description.parameters[0].numeric_channels[arity - 1].minimum =
                if integer { -1.5 } else { 2.0 };
            assert!(validate_description(&description, "test.compound").is_err());
        }
        let invalid = BTreeMap::from([(
            "point".into(),
            OpenFxParameterValue::Double3([0.0, f64::NAN, 0.0]),
        )]);
        assert!(validate_parameter_values_map(&invalid).is_err());
    }

    #[test]
    fn integer_descriptor_rejects_fractional_nonfinite_and_out_of_range_bounds() {
        for value in [f64::from(i32::MIN), -1.0, 0.0, f64::from(i32::MAX)] {
            assert_eq!(checked_openfx_integer(value).map(f64::from), Some(value));
        }
        for value in [
            f64::NAN,
            f64::INFINITY,
            1.5,
            f64::from(i32::MIN) - 1.0,
            f64::from(i32::MAX) + 1.0,
        ] {
            assert_eq!(checked_openfx_integer(value), None);
        }
        let mut description = OpenFxFilterDescription {
            backend: OpenFxRenderBackend::Cpu,
            frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
            instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
            buttons: Vec::new(),
            group_layout: Vec::new(),
            clips: crate::openfx_host::openfx_description_clips_fixture(),
            identifier: "test.integer".into(),
            label: "Integer".into(),
            parameters: vec![OpenFxParameterDescription {
                name: "count".into(),
                label: "Count".into(),
                hint: String::new(),
                default_value: OpenFxParameterValue::Integer(2),
                choices: Vec::new(),
                preferred_interpolation: mondrian_core::automation::ParameterInterpolation::Linear,
                double_type: None,
                spatial_defaults: None,
                show_time_marker: false,
                string_mode: None,
                parametric_channel_labels: Vec::new(),
                parametric_background: false,
                numeric_channels: vec![OpenFxNumericChannel {
                    minimum: 0.0,
                    maximum: 9.0,
                    display_minimum: 0.0,
                    display_maximum: 9.0,
                }],
                can_animate: true,
                secret: false,
                persistent: true,
                enabled: true,
            }],
        };
        assert!(validate_description(&description, "test.integer").is_ok());
        for bound in [
            None,
            Some(0.5),
            Some(f64::NAN),
            Some(f64::from(i32::MIN) - 1.0),
            Some(3.0),
            Some(10.0),
        ] {
            description.parameters[0].numeric_channels = bound.map_or_else(Vec::new, |minimum| {
                vec![OpenFxNumericChannel {
                    minimum,
                    maximum: 9.0,
                    display_minimum: 0.0,
                    display_maximum: 9.0,
                }]
            });
            assert!(validate_description(&description, "test.integer").is_err());
        }
    }

    fn choice_description_fixture() -> OpenFxFilterDescription {
        OpenFxFilterDescription {
            backend: OpenFxRenderBackend::Cpu,
            frame_order: crate::openfx_host::OpenFxFrameOrder::Independent,
            instance_policy: crate::openfx_host::OpenFxInstancePolicy::MULTI_INSTANCE_FIXTURE,
            buttons: Vec::new(),
            group_layout: Vec::new(),
            clips: crate::openfx_host::openfx_description_clips_fixture(),
            identifier: "test.choice".into(),
            label: "Choice".into(),
            parameters: vec![OpenFxParameterDescription {
                name: "mode".into(),
                label: "Mode".into(),
                hint: String::new(),
                default_value: OpenFxParameterValue::Choice(1),
                choices: vec![
                    OpenFxChoiceOption {
                        key: "0".into(),
                        label: "同じ表示".into(),
                        display_rank: Some(i32::MAX),
                    },
                    OpenFxChoiceOption {
                        key: "1".into(),
                        label: "同じ表示".into(),
                        display_rank: Some(i32::MIN),
                    },
                ],
                preferred_interpolation: mondrian_core::automation::ParameterInterpolation::Hold,
                double_type: None,
                spatial_defaults: None,
                show_time_marker: false,
                string_mode: None,
                parametric_channel_labels: Vec::new(),
                parametric_background: false,
                numeric_channels: Vec::new(),
                can_animate: false,
                secret: false,
                persistent: true,
                enabled: true,
            }],
        }
    }

    #[test]
    fn parameter_hint_accepts_multiline_text_within_its_utf8_byte_limit() {
        let mut description = choice_description_fixture();
        description.parameters[0].hint = "a".repeat(MAX_PARAMETER_HINT_BYTES - 2);
        description.parameters[0].hint.push_str("\n\t");
        assert_eq!(
            description.parameters[0].hint.len(),
            MAX_PARAMETER_HINT_BYTES
        );
        validate_description(&description, "test.choice").unwrap();

        description.parameters[0].hint.pop();
        description.parameters[0].hint.push('é');
        assert!(validate_description(&description, "test.choice").is_err());

        description.parameters[0].hint = "Invalid\0help".into();
        assert!(validate_description(&description, "test.choice").is_err());
    }

    #[test]
    fn string_descriptor_requires_exact_metadata_and_bounded_utf8_snapshots() {
        let mut valid = choice_description_fixture();
        let parameter = &mut valid.parameters[0];
        parameter.choices.clear();
        parameter.default_value = OpenFxParameterValue::String("汉字🙂\r\n\t".into());
        for mode in [
            OpenFxStringMode::SingleLine,
            OpenFxStringMode::MultiLine,
            OpenFxStringMode::FilePath { must_exist: true },
            OpenFxStringMode::FilePath { must_exist: false },
            OpenFxStringMode::DirectoryPath { must_exist: true },
            OpenFxStringMode::DirectoryPath { must_exist: false },
            OpenFxStringMode::Label,
            OpenFxStringMode::RichTextFormat,
        ] {
            valid.parameters[0].string_mode = Some(mode);
            assert!(validate_description(&valid, "test.choice").is_ok());
            let json = serde_json::to_vec(&valid).expect("serialize String");
            assert_eq!(
                serde_json::from_slice::<OpenFxFilterDescription>(&json).expect("String metadata"),
                valid
            );
        }
        for scenario in 0..6 {
            let mut invalid = valid.clone();
            let parameter = &mut invalid.parameters[0];
            match scenario {
                0 => parameter.string_mode = None,
                1 => {
                    parameter.numeric_channels = vec![OpenFxNumericChannel {
                        minimum: 0.0,
                        maximum: 1.0,
                        display_minimum: 0.0,
                        display_maximum: 1.0,
                    }]
                }
                2 => parameter.double_type = Some(OpenFxDoubleType::Plain),
                3 => parameter.default_value = OpenFxParameterValue::String("a\0b".into()),
                4 => {
                    parameter.default_value =
                        OpenFxParameterValue::String("x".repeat(OPENFX_MAX_STRING_BYTES + 1))
                }
                _ => {
                    parameter.preferred_interpolation =
                        mondrian_core::automation::ParameterInterpolation::Linear
                }
            }
            assert!(
                validate_description(&invalid, "test.choice").is_err(),
                "scenario {scenario}"
            );
        }
        for json in [
            r#"{"mode":"file_path"}"#,
            r#"{"mode":"single_line","must_exist":true}"#,
            r#"{"mode":"unknown"}"#,
            r#"{"mode":"directory_path","must_exist":1}"#,
        ] {
            assert!(serde_json::from_str::<OpenFxStringMode>(json).is_err());
        }
        let mut values = BTreeMap::new();
        for index in 0..16 {
            values.insert(
                format!("string{index}"),
                OpenFxParameterValue::String("x".repeat(OPENFX_MAX_STRING_BYTES)),
            );
        }
        assert!(validate_parameter_values_map(&values).is_ok());
        values.insert("extra".into(), OpenFxParameterValue::String("x".into()));
        assert!(validate_parameter_values_map(&values).is_err());
        valid.parameters[0].default_value = OpenFxParameterValue::Boolean(false);
        assert!(validate_description(&valid, "test.choice").is_err());
    }

    #[test]
    fn choice_descriptor_preserves_indices_and_rejects_invalid_metadata() {
        let valid = choice_description_fixture();
        assert!(validate_description(&valid, "test.choice").is_ok());
        let restored: OpenFxFilterDescription =
            serde_json::from_slice(&serde_json::to_vec(&valid).expect("serialize descriptor"))
                .expect("restore descriptor");
        assert_eq!(restored.parameters[0].choices, valid.parameters[0].choices);
        assert_eq!(
            restored.parameters[0].default_value,
            OpenFxParameterValue::Choice(1)
        );
        for index in [-1, 2, i32::MAX] {
            let mut invalid = valid.clone();
            invalid.parameters[0].default_value = OpenFxParameterValue::Choice(index);
            assert!(validate_description(&invalid, "test.choice").is_err());
        }
        for scenario in 0..8 {
            let mut invalid = valid.clone();
            let parameter = &mut invalid.parameters[0];
            match scenario {
                0 => parameter.choices.clear(),
                1 => parameter.choices[1].display_rank = Some(i32::MAX),
                2 => parameter.choices[1].display_rank = None,
                3 => parameter.choices[1].label = " \t".into(),
                4 => parameter.choices[1].label = "bad\0label".into(),
                5 => {
                    parameter.numeric_channels = vec![OpenFxNumericChannel {
                        minimum: 0.0,
                        maximum: 1.0,
                        display_minimum: 0.0,
                        display_maximum: 1.0,
                    }]
                }
                6 => {
                    parameter.preferred_interpolation =
                        mondrian_core::automation::ParameterInterpolation::Linear
                }
                _ => parameter.default_value = OpenFxParameterValue::Boolean(false),
            }
            assert!(
                validate_description(&invalid, "test.choice").is_err(),
                "scenario {scenario}"
            );
        }
        let mut natural = valid.clone();
        for option in &mut natural.parameters[0].choices {
            option.display_rank = None;
        }
        assert!(validate_description(&natural, "test.choice").is_ok());
        assert!(validate_parameter_values_map(&BTreeMap::from([(
            "mode".into(),
            OpenFxParameterValue::Choice(-1)
        )]))
        .is_err());
        assert!(validate_parameter_values_map(&BTreeMap::from([(
            "mode".into(),
            OpenFxParameterValue::Choice(0)
        )]))
        .is_ok());
    }

    #[test]
    fn string_choice_descriptor_retains_declared_keys_and_rejects_invalid_metadata() {
        let mut valid = choice_description_fixture();
        valid.parameters[0].choices[0].key = "vendor.ä".into();
        valid.parameters[0].choices[1].key = "vendor.β".into();
        valid.parameters[0].default_value = OpenFxParameterValue::StrChoice("vendor.β".into());
        assert!(validate_description(&valid, "test.choice").is_ok());
        let restored: OpenFxFilterDescription =
            serde_json::from_slice(&serde_json::to_vec(&valid).expect("serialize string choice"))
                .expect("restore string choice");
        assert_eq!(restored, valid);
        for scenario in 0..5 {
            let mut invalid = valid.clone();
            let parameter = &mut invalid.parameters[0];
            match scenario {
                0 => {
                    parameter.default_value =
                        OpenFxParameterValue::StrChoice("vendor.unknown".into())
                }
                1 => parameter.choices[0].key = "vendor.β".into(),
                2 => parameter.choices[0].key.clear(),
                3 => parameter.choices[0].key = "bad\0key".into(),
                _ => parameter.choices[0].key = "x".repeat(257),
            }
            assert!(
                validate_description(&invalid, "test.choice").is_err(),
                "scenario {scenario}"
            );
        }
        for value in ["", "bad\0key", "\n", &"x".repeat(257)] {
            assert!(validate_parameter_values_map(&BTreeMap::from([(
                "mode".into(),
                OpenFxParameterValue::StrChoice(value.into())
            )]))
            .is_err());
        }
        assert!(validate_parameter_values_map(&BTreeMap::from([(
            "mode".into(),
            OpenFxParameterValue::StrChoice("vendor.β".into())
        )]))
        .is_ok());
    }

    // Each native qualification runs in its own bounded child; test threads never
    // change process-wide environment or load a native plugin in the supervisor.
    /// Run one named native qualification in a bounded child process.
    pub(crate) fn qualification_child(test: &str, environment: &[(&str, &str)]) -> bool {
        const CHILD: &str = "MONDRIAN_OPENFX_QUALIFICATION_CHILD";
        if std::env::var(CHILD).ok().as_deref() == Some(test) {
            // A test may supervise several fixture modes. Each child executes
            // only its selected mode, retaining process-local native state.
            let entered = environment
                .iter()
                .all(|(key, value)| std::env::var(key).ok().as_deref() == Some(*value));
            if entered && let Some(path) = std::env::var_os("MONDRIAN_OPENFX_QUALIFICATION_ENTRY") {
                std::fs::write(path, test).expect("native qualification entry receipt");
            }
            return entered;
        }
        let mut command = Command::new(std::env::current_exe().expect("test executable"));
        command
            .args(["--exact", test, "--ignored", "--nocapture"])
            .env(CHILD, test)
            .stdin(Stdio::null());
        for (key, value) in environment {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("isolated native qualification child");
        let deadline = Instant::now() + DEADLINE;
        loop {
            if let Some(status) = child.try_wait().expect("observe qualification child") {
                assert!(status.success(), "native qualification failed: {status}");
                return false;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("native qualification child exceeded deadline");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    #[ignore = "requires the owned SessionProbe native bundle"]
    fn native_compound_parameters_preserve_exact_defaults_and_atomic_sdk_updates() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_compound_parameters_preserve_exact_defaults_and_atomic_sdk_updates";
        qualify_native_compound_parameters(TEST, "compound");
    }

    #[test]
    #[ignore = "requires the owned SessionProbe native bundle"]
    fn native_animatable_constant_parameters_support_off_time_queries() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_animatable_constant_parameters_support_off_time_queries";
        qualify_native_compound_parameters(TEST, "compound_constant_animatable");
    }

    #[test]
    #[ignore = "requires the owned SessionProbe native bundle"]
    fn native_frame_sample_parameters_reject_unprovided_curve_queries() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_frame_sample_parameters_reject_unprovided_curve_queries";
        qualify_native_compound_parameters(TEST, "compound_frame_sample");
    }

    fn qualify_native_compound_parameters(test: &str, mode: &str) {
        if !qualification_child(test, &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", mode)]) {
            return;
        }
        let path = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").expect("probe binary"),
        );
        let path = resolve_openfx_binary(&path).expect("probe binary path");
        let bundle = path
            .ancestors()
            .find(|path| path.extension().is_some_and(|extension| extension == "bundle"))
            .expect("probe bundle");
        let described = describe_in_worker(&DescribeRequest {
            schema_version: description::DESCRIBE_SCHEMA,
            context: OpenFxContext::Filter,
            advertise_overlay_v2: false,
            preferred_backend: OpenFxRenderBackend::Cpu,
            binary_path: path.clone(),
            bundle_path: bundle.to_path_buf(),
            binary_sha256: sha256_file(&path).expect("fixture identity"),
            plugin: OpenFxPluginDescriptor {
                identifier: "uk.co.thefoundry.BasicGainPlugin".into(),
                api_version: 1,
                version_major: 1,
                version_minor: 0,
            },
        })
        .expect("actual SDK compound description");
        let DescribeResponse::Success { description, .. } = described else {
            panic!("all six SDK compound descriptions must be admitted");
        };
        let scale = description
            .parameters
            .iter()
            .find(|parameter| parameter.name == "scale")
            .expect("official gain with SDK default upper limit");
        assert_eq!(
            scale.numeric_channels[0].maximum,
            f64::MAX,
            "SDK default limits must preserve the complete Double domain"
        );
        let binary = native_string(&path).expect("native binary");
        let bundle = native_string(bundle).expect("native bundle");
        let identifier = CString::new("uk.co.thefoundry.BasicGainPlugin").expect("identifier");
        let info = NativeFrameInfo {
            callback_workers: 1,
            source_alpha: 0,
            width: 1,
            height: 1,
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 100.0,
            pixel_aspect_ratio: 1.0,
            render_scale: [1.0; 2],

            project_width: 1,
            project_height: 1,
            project_pixel_aspect_ratio: 1.0,
        };
        let input = [0.25_f32; 4].into_iter().flat_map(f32::to_ne_bytes).collect::<Vec<_>>();
        let specs = [
            (
                "point2",
                7,
                [0.12500000000000003, 10.000000000000002, 0.0, 0.0],
            ),
            (
                "point3",
                8,
                [
                    -0.5000000000000001,
                    1.0000000000000002,
                    2.0000000000000004,
                    0.0,
                ],
            ),
            (
                "rgb",
                9,
                [
                    0.10000000000000002,
                    0.20000000000000004,
                    0.30000000000000004,
                    0.0,
                ],
            ),
            (
                "rgba",
                10,
                [
                    0.12500000000000003,
                    0.25000000000000006,
                    0.5000000000000001,
                    0.7500000000000001,
                ],
            ),
            ("integer2", 11, [-123456789.0, 123456789.0, 0.0, 0.0]),
            (
                "integer3",
                12,
                [f64::from(i32::MIN), 0.0, f64::from(i32::MAX), 0.0],
            ),
        ];
        let names = specs
            .iter()
            .map(|(name, _, _)| CString::new(*name).expect("name"))
            .collect::<Vec<_>>();
        let parameters = specs
            .iter()
            .zip(&names)
            .map(|((key, kind, value), name)| {
                let parameter = description
                    .parameters
                    .iter()
                    .find(|parameter| parameter.name == *key)
                    .expect("declared tuple");
                assert_eq!(
                    parameter.can_animate,
                    matches!(
                        mode,
                        "compound_constant_animatable" | "compound_frame_sample"
                    )
                );
                let (native_kind, native_value) = parameter.default_value.native_fields();
                assert_eq!(native_kind, *kind);
                assert_eq!(
                    native_value, *value,
                    "description must preserve exact SDK defaults"
                );
                let (arity, _) = parameter.default_value.numeric_layout().expect("numeric tuple");
                assert_eq!(parameter.numeric_channels.len(), arity);
                assert_eq!(
                    parameter.preferred_interpolation,
                    mondrian_core::automation::ParameterInterpolation::Linear
                );
                assert!(
                    parameter.numeric_channels.windows(2).all(|pair| pair[0] != pair[1]),
                    "asymmetric component bounds must remain distinct"
                );
                NativeParameter {
                    query: None,
                    query_context: std::ptr::null(),
                    viewer_edit_confirmed: 0,
                    query_revision: 0,
                    query_mode: i32::from(mode == "compound_frame_sample"),
                    name: name.as_ptr(),
                    kind: native_kind,
                    value: native_value,
                    payload: std::ptr::null(),
                    payload_length: 0,
                }
            })
            .collect::<Vec<_>>();
        let mut session = NativeSession::create(
            mondrian_core::EffectProcessorOwnerId::new(),
            &binary,
            &bundle,
            &identifier,
            &input,
            &info,
            &parameters,
        )
        .expect("complete native tuple instance");
        let mut output = vec![0xa5; input.len()];
        assert_eq!(
            session.render(&input, &mut output, &info, &parameters),
            Ok(mondrian_core::ColorFrameAlpha::StraightFloat)
        );
        assert_eq!(output, input);
        let mut invalid = parameters;
        invalid[0].value[0] = 0.5;
        invalid[5].value[1] = 5.0;
        let mut unchanged = vec![0xa5; input.len()];
        assert!(session.render(&input, &mut unchanged, &info, &invalid).is_err());
        assert_eq!(unchanged, vec![0xa5; input.len()]);
        let mut recovered = vec![0xa5; input.len()];
        invalid[0].value[0] = 0.12500000000000003;
        invalid[5].value[1] = 0.0;
        assert_eq!(
            session.render(&input, &mut recovered, &info, &invalid),
            Ok(mondrian_core::ColorFrameAlpha::StraightFloat)
        );
        assert_eq!(recovered, input);
    }

    #[test]
    #[ignore = "set MONDRIAN_OPENFX_SESSION_PROBE_BINARY to SessionProbe.ofx.bundle"]
    fn native_session_enforces_independent_frame_and_action_contracts() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_session_enforces_independent_frame_and_action_contracts";
        const MODE: &str = "MONDRIAN_OPENFX_SESSION_PROBE_MODE";
        for mode in [
            "normal",
            "optional",
            "required",
            "temporal",
            "instance_required",
            "become_required",
            "unfetched",
            "leak_source",
        ] {
            if !qualification_child(TEST, &[(MODE, mode)]) {
                continue;
            }
            let mode = std::env::var(MODE).expect("probe scenario");
            let path = PathBuf::from(
                std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY")
                    .expect("SessionProbe binary is required"),
            );
            let path = resolve_openfx_binary(&path).expect("probe binary");
            let bundle_path = path
                .ancestors()
                .find(|path| path.extension().is_some_and(|extension| extension == "bundle"))
                .expect("probe bundle");
            let identifier = "uk.co.thefoundry.BasicGainPlugin";
            let description = describe_in_worker(&DescribeRequest {
                schema_version: description::DESCRIBE_SCHEMA,
                context: OpenFxContext::Filter,
                advertise_overlay_v2: false,
                preferred_backend: OpenFxRenderBackend::Cpu,
                binary_path: path.clone(),
                bundle_path: bundle_path.to_path_buf(),
                binary_sha256: sha256_file(&path).expect("probe fingerprint"),
                plugin: OpenFxPluginDescriptor {
                    identifier: identifier.to_owned(),
                    api_version: 1,
                    version_major: 1,
                    version_minor: 0,
                },
            })
            .expect("probe description");
            let DescribeResponse::Success { description, .. } = description else {
                panic!("valid frame-order declarations must survive selected Describe");
            };
            let expected_order = match mode.as_str() {
                "required" => OpenFxFrameOrder::Required,
                "optional" => OpenFxFrameOrder::Preferred,
                _ => OpenFxFrameOrder::Independent,
            };
            assert_eq!(description.frame_order, expected_order);
            let binary = native_string(&path).expect("binary path");
            let bundle = native_string(bundle_path).expect("bundle path");
            let identifier = CString::new(identifier).expect("identifier");
            let name = CString::new("scale").expect("parameter");
            let info = NativeFrameInfo {
                callback_workers: 1,
                source_alpha: 0,
                width: 1,
                height: 1,
                frame: 0.0,
                frame_rate: 24.0,
                first_frame: 0.0,
                last_frame: 100.0,
                pixel_aspect_ratio: 1.0,
                render_scale: [1.0; 2],

                project_width: 1,
                project_height: 1,
                project_pixel_aspect_ratio: 1.0,
            };
            let input =
                [0.25_f32; 4].iter().flat_map(|value| value.to_ne_bytes()).collect::<Vec<_>>();
            let parameters = |gain| {
                [NativeParameter {
                    query: None,
                    query_context: std::ptr::null(),
                    viewer_edit_confirmed: 0,
                    query_revision: 0,
                    query_mode: 0,
                    name: name.as_ptr(),
                    kind: 1,
                    value: [gain, 0.0, 0.0, 0.0],
                    payload: std::ptr::null(),
                    payload_length: 0,
                }]
            };
            let created = NativeSession::create(
                mondrian_core::EffectProcessorOwnerId::new(),
                &binary,
                &bundle,
                &identifier,
                &input,
                &info,
                &parameters(1.5),
            );
            if matches!(mode.as_str(), "required" | "instance_required") {
                assert_eq!(created.err(), Some(7));
                return;
            }
            let mut session = created.expect("admitted probe session");
            let mut output = vec![0xa5; input.len()];
            if mode == "leak_source" {
                let source_before = input.clone();
                assert_eq!(
                    session.render(&input, &mut output, &info, &parameters(1.5)),
                    Err(NativeRenderError::Rejected(5))
                );
                assert_eq!(input, source_before);
                assert_eq!(
                    session.render(&input, &mut output, &info, &parameters(1.5)),
                    Err(NativeRenderError::Rejected(2))
                );
                return;
            }

            assert_eq!(
                session.render(&input, &mut output, &info, &parameters(1.5)),
                Ok(mondrian_core::ColorFrameAlpha::StraightFloat)
            );
            assert_eq!(
                output,
                [0.375_f32; 4].iter().flat_map(|value| value.to_ne_bytes()).collect::<Vec<_>>()
            );
            output.fill(0xa5);
            let status = session.render(&input, &mut output, &info, &parameters(2.0));
            if matches!(mode.as_str(), "unfetched" | "become_required") {
                assert_eq!(
                    status,
                    Err(NativeRenderError::Rejected(if mode == "unfetched" {
                        5
                    } else {
                        7
                    }))
                );
                assert_eq!(output, vec![0xa5; input.len()]);
                assert_eq!(
                    session.render(&input, &mut output, &info, &parameters(1.0)),
                    Err(NativeRenderError::Rejected(2))
                );
            } else {
                assert_eq!(status, Ok(mondrian_core::ColorFrameAlpha::StraightFloat));
                assert_eq!(
                    output,
                    [0.5_f32; 4].iter().flat_map(|value| value.to_ne_bytes()).collect::<Vec<_>>()
                );
            }
            return;
        }
    }

    #[test]
    #[ignore = "set MONDRIAN_OPENFX_REFERENCE_BINARY to the official Basic.ofx.bundle"]
    fn official_basic_native_session_reuses_authored_frames_in_supervised_child() {
        if !qualification_child(
            "openfx_host::shared_frame_tests::official_basic_native_session_reuses_authored_frames_in_supervised_child", &[],
        ) { return; }
        let path = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY")
                .expect("official Basic binary is required"),
        );
        let path = resolve_openfx_binary(&path).expect("reference binary path");
        let bundle_path = path
            .ancestors()
            .find(|path| path.extension().is_some_and(|extension| extension == "bundle"))
            .expect("reference bundle");
        let binary = native_string(&path).expect("native binary path");
        let bundle = native_string(bundle_path).expect("native bundle path");
        let identifier = CString::new("uk.co.thefoundry.BasicGainPlugin").expect("identifier");
        let name = CString::new("scale").expect("parameter name");
        let mut info = NativeFrameInfo {
            callback_workers: 1,
            source_alpha: 0,
            width: 2,
            height: 3,
            frame: 1.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 100.0,
            pixel_aspect_ratio: 1.0,
            render_scale: [1.0; 2],

            project_width: 2,
            project_height: 3,
            project_pixel_aspect_ratio: 1.0,
        };
        let original = [[-0.25_f32, 0.5, 2.0, 0.25]; 6];
        let encode = |pixels: &[[f32; 4]]| {
            pixels
                .iter()
                .flat_map(|pixel| pixel.iter().flat_map(|value| value.to_ne_bytes()))
                .collect::<Vec<_>>()
        };
        let mut input = encode(&original);
        let parameters = |gain| {
            [NativeParameter {
                query: None,
                query_context: std::ptr::null(),
                viewer_edit_confirmed: 0,
                query_revision: 0,
                query_mode: 0,
                name: name.as_ptr(),
                kind: 1,
                value: [gain, 0.0, 0.0, 0.0],
                payload: std::ptr::null(),
                payload_length: 0,
            }]
        };
        // Repeated destruction/recreation also checks cache handler ownership.
        for _ in 0..3 {
            let mut session = NativeSession::create(
                mondrian_core::EffectProcessorOwnerId::new(),
                &binary,
                &bundle,
                &identifier,
                &input,
                &info,
                &parameters(1.5),
            )
            .expect("create native session");
            for (frame, gain, aspect) in [
                (1.0, 1.5, 1.0),
                (1.0, 2.0, 1.0),
                (42.0, 0.75, 1.2),
                (0.0, 1.25, 1.0),
            ] {
                info.frame = frame;
                info.pixel_aspect_ratio = aspect;
                let mut output = vec![0xa5; input.len()];
                assert_eq!(
                    session.render(&input, &mut output, &info, &parameters(gain)),
                    Ok(mondrian_core::ColorFrameAlpha::StraightFloat)
                );
                let expected = original.map(|mut pixel| {
                    for channel in &mut pixel {
                        *channel *= gain as f32;
                    }
                    pixel
                });
                assert_eq!(output, encode(&expected));
            }
            // Omitted controls use descriptor defaults, never prior-frame values.
            let replacement = [[0.5_f32, -1.0, 3.0, 0.75]; 6];
            let changed_input = encode(&replacement);
            let mut output = vec![0xa5; changed_input.len()];
            assert_eq!(
                session.render(&changed_input, &mut output, &info, &[]),
                Ok(mondrian_core::ColorFrameAlpha::StraightFloat)
            );
            assert_eq!(output, changed_input);
            info.width = 3;
            let mut output = vec![0xa5; input.len()];
            assert!(session.render(&input, &mut output, &info, &parameters(1.0)).is_err());
            assert_eq!(output, vec![0xa5; input.len()]);
            info.width = 2;
            assert!(
                session.render(&input, &mut output, &info, &parameters(1.0)).is_err(),
                "failed instance is retired"
            );
        }
        // The source remains finite. Basic overflows the final RGB sample
        // during Render, so the native output check must reject it.
        let mut overflowing = original;
        overflowing.last_mut().unwrap()[2] = f32::MAX;
        let overflowing = encode(&overflowing);
        let mut session = NativeSession::create(
            mondrian_core::EffectProcessorOwnerId::new(),
            &binary,
            &bundle,
            &identifier,
            &overflowing,
            &info,
            &parameters(2.0),
        )
        .expect("finite HDR source is admitted");
        assert_eq!(
            session.render(
                &overflowing,
                &mut vec![0xa5; overflowing.len()],
                &info,
                &parameters(2.0),
            ),
            Err(NativeRenderError::Rejected(5))
        );
        drop(session);
        // Nonfinite input at the end of the raster cannot create an instance.
        let last_sample = input.len() - size_of::<f32>();
        input[last_sample..].copy_from_slice(&f32::NAN.to_ne_bytes());
        assert!(NativeSession::create(
            mondrian_core::EffectProcessorOwnerId::new(),
            &binary,
            &bundle,
            &identifier,
            &input,
            &info,
            &parameters(1.0)
        )
        .is_err());

        // Straight alpha can vary, but an opaque input must remain canonical
        // on every invocation, including the last sample in a reused session.
        info.source_alpha = 2;
        let opaque = encode(&original.map(|[r, g, b, _]| [r, g, b, 1.0]));
        let mut session = NativeSession::create(
            mondrian_core::EffectProcessorOwnerId::new(),
            &binary,
            &bundle,
            &identifier,
            &opaque,
            &info,
            &parameters(1.0),
        )
        .expect("canonical opaque source is admitted");
        let mut bad_alpha = opaque.clone();
        bad_alpha[last_sample..].copy_from_slice(&0.5f32.to_ne_bytes());
        let sentinel = vec![0xa5; opaque.len()];
        let mut output = sentinel.clone();
        for source in [&bad_alpha, &opaque] {
            assert_eq!(
                session.render(source, &mut output, &info, &parameters(1.0)),
                Err(NativeRenderError::Rejected(2))
            );
            assert_eq!(output, sentinel);
        }
    }
    #[test]
    #[ignore = "requires current SessionProbe identity_output_clip and a new empty action directory"]
    fn native_identity_output_clip_refuses_without_writing_staging() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_identity_output_clip_refuses_without_writing_staging";
        qualify_native_noncurrent_identity(TEST, "identity_output_clip");
    }

    #[test]
    #[ignore = "requires current SessionProbe identity_other_time and a new empty action directory"]
    fn native_identity_other_time_refuses_without_writing_staging() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_identity_other_time_refuses_without_writing_staging";
        qualify_native_noncurrent_identity(TEST, "identity_other_time");
    }

    fn qualify_native_noncurrent_identity(test: &str, mode: &str) {
        use std::io::Read;
        if !qualification_child(test, &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", mode)]) {
            return;
        }
        let directory = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_DESCRIBE_ACTION_RECEIPT_DIRECTORY")
                .expect("independent empty action-receipt directory"),
        );
        assert!(directory.is_absolute() && directory.is_dir());
        assert!(std::fs::read_dir(&directory).expect("action directory").next().is_none());
        let path = resolve_openfx_binary(&PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY")
                .expect("current owned fixture"),
        ))
        .expect("fixture binary");
        let binary = native_string(&path).expect("native binary");
        let bundle = native_string(&bundle_for_binary(&path).expect("native bundle"))
            .expect("native bundle string");
        let identifier = CString::new("uk.co.thefoundry.BasicGainPlugin").expect("identifier");
        let scale = CString::new("scale").expect("original Basic parameter");
        let parameters = [NativeParameter {
            name: scale.as_ptr(),
            kind: 1,
            value: [1.0, 0.0, 0.0, 0.0],
            query: None,
            query_context: std::ptr::null(),
            viewer_edit_confirmed: 0,
            query_revision: 0,
            query_mode: 0,
            payload: std::ptr::null(),
            payload_length: 0,
        }];
        let info = NativeFrameInfo {
            callback_workers: 1,
            source_alpha: 0,
            width: 3,
            height: 2,
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 2.0,
            pixel_aspect_ratio: 2.0,
            render_scale: [1.0; 2],

            project_width: 3,
            project_height: 2,
            project_pixel_aspect_ratio: 2.0,
        };
        // Aligned, disjoint Float32 storage; signed/HDR RGB and varied straight
        // alpha make both an accidental copy and an Output clear observable.
        let source = [
            [-0.5_f32, 2.0, 0.125, 0.5],
            [3.0, -2.0, 0.25, 0.25],
            [0.125, 8.0, -4.0, 0.0],
            [1.5, -0.25, 4.0, 1.0],
            [-8.0, 0.5, 2.0, 0.75],
            [2.0, -4.0, 0.0625, 0.125],
        ];
        let original_source = bytemuck::cast_slice::<_, u8>(&source).to_vec();
        let mut output = [[f32::from_bits(0xa5a5_a5a5); 4]; 6];
        let sentinel = bytemuck::cast_slice::<_, u8>(&output).to_vec();
        let mut session = NativeSession::create(
            mondrian_core::EffectProcessorOwnerId::new(),
            &binary,
            &bundle,
            &identifier,
            bytemuck::cast_slice(&source),
            &info,
            &parameters,
        )
        .expect("real current-source-compatible native session");
        let result = session.render(
            bytemuck::cast_slice(&source),
            bytemuck::cast_slice_mut(&mut output),
            &info,
            &parameters,
        );
        let completion = session.report.completion;
        let output_alpha = session.report.output_alpha;
        let feedback = session.take_feedback();
        // Always retire the actual native session before any target assertion.
        // This raw CABI test has no Product worker or shutdown-timing claim.
        drop(session);

        assert!(
            matches!(result, Err(NativeRenderError::Rejected(7))),
            "{mode}: unsupported current-raster identity must return exact CABI 7: {result:?}"
        );
        assert_eq!(
            completion, 0,
            "rejected identity keeps Render completion UNSET"
        );
        assert_eq!(
            output_alpha, -1,
            "rejected identity has no output-alpha publication"
        );
        assert!(
            feedback.is_none(),
            "rejected identity has no successful frame feedback"
        );
        assert_eq!(bytemuck::cast_slice::<_, u8>(&output), sentinel);
        assert_eq!(bytemuck::cast_slice::<_, u8>(&source), original_source);

        let entries = std::fs::read_dir(&directory)
            .expect("actual native action directory")
            .take(2)
            .collect::<Result<Vec<_>, _>>()
            .expect("bounded directory entries");
        assert_eq!(
            entries.len(),
            1,
            "only the actual qualification process emits actions"
        );
        let expected_path = directory.join(format!("actions-{}.txt", std::process::id()));
        assert_eq!(entries[0].path(), expected_path);
        let mut bytes = Vec::new();
        std::fs::File::open(expected_path)
            .expect("actual native action receipt")
            .take(4097)
            .read_to_end(&mut bytes)
            .expect("bounded complete action receipt");
        assert!(!bytes.is_empty() && bytes.len() <= 4096 && bytes.is_ascii());
        let text = std::str::from_utf8(&bytes).expect("fixed ASCII action rows");
        assert!(text.ends_with('\n'));
        let rows = text.lines().collect::<Vec<_>>();
        assert!(rows.len() <= 32);
        let mut selected = Vec::new();
        let mut queries = 0;
        let mut renders = 0;
        for (index, row) in rows.into_iter().enumerate() {
            let fields = row.split_whitespace().collect::<Vec<_>>();
            assert_eq!(fields.len(), 9);
            assert_eq!(
                fields[0].parse::<usize>().expect("action ordinal"),
                index + 1
            );
            assert_eq!(&fields[1..3], ["D=0", "I=0"]);
            assert_eq!(fields[8], "complete=1");
            assert_ne!(fields[3], "overflow");
            queries +=
                usize::from(fields[3] == "OfxImageEffectActionIsIdentity" && fields[4] == "enter");
            renders +=
                usize::from(fields[3] == "OfxImageEffectActionRender" && fields[4] == "enter");
            if fields[3] == "OfxImageEffectActionIsIdentity"
                || fields[3] == "identity-current"
                || fields[3] == mode
            {
                selected.push(fields[3..].join(" "));
            }
        }
        assert_eq!(
            (queries, renders),
            (1, 0),
            "real query without any Render fallback"
        );
        assert_eq!(
            selected,
            [
                "OfxImageEffectActionIsIdentity enter attempted=0 accepted=0 status=0 complete=1"
                    .to_owned(),
                "identity-current contract attempted=1 accepted=1 status=0 complete=1".to_owned(),
                format!("{mode} contract attempted=1 accepted=1 status=0 complete=1"),
                "OfxImageEffectActionIsIdentity return attempted=0 accepted=0 status=0 complete=1"
                    .to_owned(),
            ],
            "the original Basic OK is followed only by the actual outArgs selection change"
        );
    }

    #[test]
    #[ignore = "set MONDRIAN_OPENFX_SESSION_PROBE_BINARY to the owned output_alpha wrapper"]
    fn native_session_output_alpha_reports_negotiated_clip_and_image_metadata() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_session_output_alpha_reports_negotiated_clip_and_image_metadata";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "output_alpha")],
        ) {
            return;
        }
        let path = resolve_openfx_binary(&PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY")
                .expect("owned alpha probe binary"),
        ))
        .expect("probe binary");
        let bundle_path = path
            .ancestors()
            .find(|path| path.extension().is_some_and(|extension| extension == "bundle"))
            .expect("probe bundle");
        let binary = native_string(&path).expect("binary");
        let bundle = native_string(bundle_path).expect("bundle");
        let identifier = CString::new("uk.co.thefoundry.BasicGainPlugin").expect("identifier");
        let scale = CString::new("scale").expect("scale");
        let alpha = CString::new("alphaMode").expect("alpha mode");
        let original = [
            [-0.25_f32, 0.5, 2.0, 0.0],
            [2.0, -4.0, 8.0, f32::MIN_POSITIVE],
            [-0.5, 0.75, 4.0, 0.25],
            [1.0, -2.0, 0.5, 1.0],
        ];
        let encode = |pixels: &[[f32; 4]]| {
            pixels
                .iter()
                .flat_map(|pixel| pixel.iter().flat_map(|channel| channel.to_ne_bytes()))
                .collect::<Vec<_>>()
        };
        let input = encode(&original);
        let parameters = |choice: i32, gain: f64| {
            [
                NativeParameter {
                    name: scale.as_ptr(),
                    kind: 1,
                    value: [gain, 0.0, 0.0, 0.0],
                    query: None,
                    query_context: std::ptr::null(),
                    viewer_edit_confirmed: 0,
                    query_revision: 0,
                    query_mode: 0,
                    payload: std::ptr::null(),
                    payload_length: 0,
                },
                NativeParameter {
                    name: alpha.as_ptr(),
                    kind: 4,
                    value: [f64::from(choice), 0.0, 0.0, 0.0],
                    query: None,
                    query_context: std::ptr::null(),
                    viewer_edit_confirmed: 0,
                    query_revision: 0,
                    query_mode: 0,
                    payload: std::ptr::null(),
                    payload_length: 0,
                },
            ]
        };
        let mut info = NativeFrameInfo {
            callback_workers: 1,
            source_alpha: 0,
            width: 2,
            height: 2,
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 100.0,
            pixel_aspect_ratio: 2.0,
            render_scale: [1.0; 2],

            project_width: 2,
            project_height: 2,
            project_pixel_aspect_ratio: 2.0,
        };
        for _ in 0..2 {
            let mut session = NativeSession::create(
                mondrian_core::EffectProcessorOwnerId::new(),
                &binary,
                &bundle,
                &identifier,
                &input,
                &info,
                &parameters(0, 0.5),
            )
            .expect("create owned alpha session");
            for (frame, choice, gain) in [
                (0.0, 0, 0.5_f64),
                (0.0, 1, 0.5),
                (42.0, 2, 0.75),
                (0.0, 8, 0.5),
                (0.0, 1, 0.75),
                (0.0, 0, 0.5),
            ] {
                info.frame = frame;
                let mut output = vec![0xa5; input.len()];
                assert_eq!(session.render(&input, &mut output, &info, &parameters(choice, gain)), Ok(match choice {
                        0 => mondrian_core::ColorFrameAlpha::StraightFloat,
                        2 => mondrian_core::ColorFrameAlpha::Opaque,
                        _ => mondrian_core::ColorFrameAlpha::PremultipliedFloat,
                    }),
                    "probe independently checks Source Straight and negotiated Output clip/image metadata");
                let expected = original.map(|source| {
                    let mut pixel = source.map(|value| value * gain as f32);
                    if choice == 1 || choice == 8 {
                        pixel[0] *= pixel[3];
                        pixel[1] *= pixel[3];
                        pixel[2] *= pixel[3];
                        if choice == 8 && pixel[3] == 0.0 {
                            pixel[0] = 7.0;
                            pixel[1] = -3.0;
                            pixel[2] = 11.0;
                        }
                    } else if choice == 2 {
                        pixel[3] = 123.0;
                    }
                    pixel
                });
                assert_eq!(
                    output,
                    encode(&expected),
                    "direct native staging must retain the requested representation"
                );
            }
        }
    }

    #[test]
    #[ignore = "set MONDRIAN_OPENFX_SESSION_PROBE_BINARY to the owned output_alpha wrapper"]
    fn native_session_output_alpha_rejects_unknown_preference_before_render() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_session_output_alpha_rejects_unknown_preference_before_render";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "output_alpha")],
        ) {
            return;
        }
        let path = resolve_openfx_binary(&PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY")
                .expect("owned alpha probe binary"),
        ))
        .expect("probe binary");
        let bundle_path = path
            .ancestors()
            .find(|path| path.extension().is_some_and(|extension| extension == "bundle"))
            .expect("probe bundle");
        let binary = native_string(&path).expect("binary");
        let bundle = native_string(bundle_path).expect("bundle");
        let identifier = CString::new("uk.co.thefoundry.BasicGainPlugin").expect("identifier");
        let name = CString::new("alphaMode").expect("alpha mode");
        let parameters = [NativeParameter {
            name: name.as_ptr(),
            kind: 4,
            value: [3.0, 0.0, 0.0, 0.0],
            query: None,
            query_context: std::ptr::null(),
            viewer_edit_confirmed: 0,
            query_revision: 0,
            query_mode: 0,
            payload: std::ptr::null(),
            payload_length: 0,
        }];
        let info = NativeFrameInfo {
            callback_workers: 1,
            source_alpha: 0,
            width: 1,
            height: 1,
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 100.0,
            pixel_aspect_ratio: 1.0,
            render_scale: [1.0; 2],

            project_width: 1,
            project_height: 1,
            project_pixel_aspect_ratio: 1.0,
        };
        let input = [0.25_f32; 4]
            .iter()
            .flat_map(|channel| channel.to_ne_bytes())
            .collect::<Vec<_>>();
        let mut session = NativeSession::create(
            mondrian_core::EffectProcessorOwnerId::new(),
            &binary,
            &bundle,
            &identifier,
            &input,
            &info,
            &parameters,
        )
        .expect("preference negotiation is deferred until render");
        let mut output = vec![0xa5; input.len()];
        // The owned fixture aborts if Render is called for this invalid request.
        assert_eq!(
            session.render(&input, &mut output, &info, &parameters),
            Err(NativeRenderError::Rejected(7))
        );
        assert_eq!(
            output,
            vec![0xa5; input.len()],
            "refusal precedes any staging fetch/write"
        );
        assert_eq!(
            session.render(&input, &mut output, &info, &parameters),
            Err(NativeRenderError::Rejected(2)),
            "unsupported negotiated instance remains poisoned"
        );
    }

    #[test]
    #[ignore = "requires the owned SessionProbe image_uid native bundle"]
    fn native_actual_image_identifiers_are_stable_distinct_and_invalidate_analysis() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_actual_image_identifiers_are_stable_distinct_and_invalidate_analysis";
        if !qualification_child(TEST, &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "image_uid")]) {
            return;
        }
        native_actual_image_metadata_cases(true);
    }

    #[test]
    #[ignore = "requires the owned SessionProbe image_field native bundle"]
    fn native_actual_progressive_images_report_field_none() {
        const TEST: &str =
            "openfx_host::shared_frame_tests::native_actual_progressive_images_report_field_none";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "image_field")],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }

    fn native_actual_image_metadata_cases(identifiers: bool) {
        let path = resolve_openfx_binary(&PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY")
                .expect("owned image probe binary"),
        ))
        .expect("probe binary");
        let bundle_path = path
            .ancestors()
            .find(|path| path.extension().is_some_and(|extension| extension == "bundle"))
            .expect("probe bundle");
        let binary = native_string(&path).expect("binary");
        let bundle = native_string(bundle_path).expect("bundle");
        let identifier = CString::new("uk.co.thefoundry.BasicGainPlugin").expect("identifier");
        let name = CString::new("scale").expect("scale");
        let parameters = [NativeParameter {
            name: name.as_ptr(),
            query_mode: 0,
            kind: 1,
            value: [1.0, 0.0, 0.0, 0.0],
            payload: std::ptr::null(),
            payload_length: 0,
            query: None,
            query_context: std::ptr::null(),
            viewer_edit_confirmed: 0,
            query_revision: 0,
        }];
        // The fixture analysis cache deliberately stays loaded across native
        // session teardown. This independent handle invokes no host callback.
        let library = unsafe { libloading::Library::new(&path) }
            .expect("retain owned fixture analysis module");
        type Identifier = unsafe extern "C" fn(c_int, *mut c_char, usize, *mut usize) -> c_int;
        let get_identifier: libloading::Symbol<'_, Identifier> =
            unsafe { library.get(b"SessionProbeImageIdentifier\0") }
                .expect("fixture-only metadata export");
        let read_identifier = |output| {
            let mut buffer = [0_u8; 128];
            let mut length = 0;
            assert_eq!(
                unsafe {
                    get_identifier(
                        output,
                        buffer.as_mut_ptr().cast(),
                        buffer.len(),
                        &mut length,
                    )
                },
                0
            );
            assert!(length <= buffer.len());
            String::from_utf8(buffer[..length].to_vec()).expect("host image UID is ASCII")
        };
        let encode = |pixel: [f32; 4]| {
            pixel.iter().flat_map(|value| value.to_ne_bytes()).collect::<Vec<_>>()
        };
        let mut info = NativeFrameInfo {
            callback_workers: 1,
            source_alpha: 0,
            width: 1,
            height: 1,
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 100.0,
            pixel_aspect_ratio: 2.0,
            render_scale: [1.0; 2],

            project_width: 1,
            project_height: 1,
            project_pixel_aspect_ratio: 2.0,
        };
        let mut previous = None;
        for owner in 0..2 {
            let initial = encode([0.25, -0.5, 1.5, 0.75]);
            let mut session = NativeSession::create(
                mondrian_core::EffectProcessorOwnerId::new(),
                &binary,
                &bundle,
                &identifier,
                &initial,
                &info,
                &parameters,
            )
            .expect("create supervised actual-image session");
            for (frame, pixel) in [
                (0.0, [0.25, -0.5, 1.5, 0.75]),
                (0.0, [0.5, -0.25, 2.0, 0.75]),
                (42.0, [0.125, -1.0, 4.0, 0.75]),
                (0.0, [0.75, -0.125, 8.0, 0.75]),
            ] {
                info.frame = frame;
                let input = encode(pixel);
                let mut output = vec![0xa5; input.len()];
                session.render(&input, &mut output, &info, &parameters).expect(
                    "actual Source and Output metadata satisfy their independent fixture oracle",
                );
                assert_eq!(output, input, "analysis cache must use the changed raster, equal time, seek and new owner ({owner})");
                if identifiers {
                    let source = read_identifier(0);
                    let output = read_identifier(1);
                    assert!(!source.is_empty() && source.is_ascii());
                    assert!(!output.is_empty() && output.is_ascii());
                    assert_ne!(source, output);
                    if let Some((prior_source, prior_output)) = previous.as_ref() {
                        assert_ne!(
                            &source, prior_source,
                            "changed binding/new owner invalidates Source analysis"
                        );
                        assert_ne!(
                            &output, prior_output,
                            "Output has an independent binding identity"
                        );
                    }
                    previous = Some((source, output));
                }
            }
            drop(session);
        }
    }

    // The existing NativeSession supervision and independent pixel/rebind
    // oracle are reused. Only SessionProbe's suite-contract mode changes.
    #[test]
    fn native_curve_query_snapshot_is_safe_for_shared_callback_reads() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<super::curves::QueryContext>();
    }
    #[test]
    #[ignore = "requires the owned SessionProbe mutex_contract native bundle"]
    fn native_mutex_suite_protects_foreign_threads_and_recursive_initial_count() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_mutex_suite_protects_foreign_threads_and_recursive_initial_count";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "mutex_contract")],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }
    #[test]
    #[ignore = "requires the owned SessionProbe mutex_negative native bundle"]
    fn native_mutex_suite_accepts_signed_initial_counts_without_fake_credits() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_mutex_suite_accepts_signed_initial_counts_without_fake_credits";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "mutex_negative")],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }
    #[test]
    #[ignore = "requires the owned SessionProbe mutex_lifecycle native bundle"]
    fn native_mutex_destruction_invalidates_waiters_without_dangling_state() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_mutex_destruction_invalidates_waiters_without_dangling_state";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "mutex_lifecycle")],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }
    #[test]
    #[ignore = "requires the owned SessionProbe thread_contract native bundle"]
    fn native_thread_suite_reports_real_spawned_callback_and_rejects_nesting() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_thread_suite_reports_real_spawned_callback_and_rejects_nesting";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "thread_contract")],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }
    #[test]
    #[ignore = "requires the owned SessionProbe thread_concurrent native bundle"]
    fn native_thread_suite_keeps_completion_owned_until_accepted_caller_returns() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_thread_suite_keeps_completion_owned_until_accepted_caller_returns";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "thread_concurrent")],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }
    #[test]
    #[ignore = "requires the owned SessionProbe mutex_capacity native bundle"]
    fn native_mutex_suite_releases_bounded_owner_slots_after_admission_refusal() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_mutex_suite_releases_bounded_owner_slots_after_admission_refusal";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "mutex_capacity")],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }

    #[test]
    fn callback_thread_and_mutex_storage_are_charged_before_native_loading() {
        let suite = native_thread_resident_bytes(1).expect("supported platform reservation");
        let one_worker = native_thread_resident_bytes(2).unwrap() - suite;
        assert!(one_worker >= 8 * 1024 * 1024);
        assert_eq!(
            native_thread_resident_bytes(4).unwrap(),
            suite + 3 * one_worker
        );
        assert!(native_thread_resident_bytes(0).is_err());
        assert!(native_thread_resident_bytes(u32::MAX).is_err());
        assert!(
            suite > 8 * 1024 * 1024,
            "stack, guard and fixed owner state are charged"
        );
        let native_session = native_session_resident_bytes().expect("known session policy");
        let pixel_bytes = std::mem::size_of::<[f32; 4]>();
        let small = OpenFxFilterSession::storage(1, 1).expect("small charge").active_peak_bytes();
        let large = OpenFxFilterSession::storage(2, 3).expect("large charge").active_peak_bytes();
        let small_shared = expected_viewport_extent(2 * pixel_bytes);
        let large_shared = expected_viewport_extent(2 * 6 * pixel_bytes);
        assert_eq!(
            small,
            suite
                + native_session
                + 3 * std::mem::size_of::<mondrian_core::EffectProcessorOwnerId>()
                + 2 * std::mem::size_of::<VerifiedBinaryContent>()
                + 2 * std::mem::size_of::<OpenFxInputLayout>()
                + small_shared
                + pixel_bytes
        );
        assert_eq!(
            large - small,
            large_shared - small_shared + (6 - 1) * pixel_bytes,
            "owner reservation is charged once, independent of raster extent"
        );
    }
    #[test]
    #[ignore = "requires owned SessionProbe persisted image-analysis fixture"]
    fn native_image_identifiers_invalidate_persisted_analysis_across_fresh_children() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_image_identifiers_invalidate_persisted_analysis_across_fresh_children";
        const CACHE: &str = "MONDRIAN_OPENFX_IMAGE_ANALYSIS_FILE";
        const PHASE: &str = "MONDRIAN_OPENFX_IMAGE_ANALYSIS_PHASE";
        if std::env::var("MONDRIAN_OPENFX_QUALIFICATION_CHILD").ok().as_deref() != Some(TEST) {
            let directory = tempfile::tempdir().expect("owned plugin-private analysis directory");
            let cache = directory.path().join("image-analysis.bin");
            let cache = cache.to_str().expect("test fixture analysis pathname");
            for phase in ["first", "replacement", "reopen"] {
                assert!(!qualification_child(
                    TEST,
                    &[
                        ("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "image_uid_persisted"),
                        (CACHE, cache),
                        (PHASE, phase)
                    ]
                ));
            }
            return;
        }
        let path = resolve_openfx_binary(&PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").expect("owned probe binary"),
        ))
        .expect("fixture selection");
        let bundle = path
            .ancestors()
            .find(|path| path.extension().is_some_and(|extension| extension == "bundle"))
            .expect("bundle");
        let binary = native_string(&path).expect("binary");
        let bundle = native_string(bundle).expect("bundle");
        let identifier = CString::new("uk.co.thefoundry.BasicGainPlugin").expect("identifier");
        let name = CString::new("scale").expect("scale");
        let parameters = [NativeParameter {
            name: name.as_ptr(),
            query_mode: 0,
            kind: 1,
            value: [2.0, 0.0, 0.0, 0.0],
            payload: std::ptr::null(),
            payload_length: 0,
            query: None,
            query_context: std::ptr::null(),
            viewer_edit_confirmed: 0,
            query_revision: 0,
        }];
        let info = NativeFrameInfo {
            callback_workers: 1,
            source_alpha: 0,
            width: 1,
            height: 1,
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 100.0,
            pixel_aspect_ratio: 1.0,
            render_scale: [1.0; 2],

            project_width: 1,
            project_height: 1,
            project_pixel_aspect_ratio: 1.0,
        };
        let phase = std::env::var(PHASE).expect("actual process lifecycle phase");
        let pixel = if phase == "replacement" {
            [5.0, -7.0, 11.0, 0.75]
        } else {
            [0.25, -0.5, 1.5, 0.25]
        };
        let encode =
            |pixel: [f32; 4]| pixel.into_iter().flat_map(f32::to_ne_bytes).collect::<Vec<_>>();
        let input = encode(pixel);
        let mut output = vec![0xa5; input.len()];
        let mut session = NativeSession::create(
            mondrian_core::EffectProcessorOwnerId::new(),
            &binary,
            &bundle,
            &identifier,
            &input,
            &info,
            &parameters,
        )
        .expect("fresh native owner");
        session
            .render(&input, &mut output, &info, &parameters)
            .expect("valid plugin analysis survives a fresh process");
        assert_eq!(
            output,
            encode(pixel.map(|channel| channel * 2.0)),
            "same raster/time in a fresh child must not reuse different-image analysis"
        );
    }

    #[test]
    #[ignore = "requires owned SessionProbe image_uid fixture"]
    fn native_namespace_is_parent_issued_copied_once_and_nil_rejected_before_host() {
        const TEST:&str="openfx_host::shared_frame_tests::native_namespace_is_parent_issued_copied_once_and_nil_rejected_before_host";
        if !qualification_child(TEST, &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "image_uid")]) {
            return;
        }
        let path = resolve_openfx_binary(&PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").expect("fixture"),
        ))
        .expect("binary");
        let bundle = path
            .ancestors()
            .find(|path| path.extension().is_some_and(|extension| extension == "bundle"))
            .expect("bundle");
        let binary = native_string(&path).expect("binary");
        let bundle = native_string(bundle).expect("bundle");
        let identifier = CString::new("uk.co.thefoundry.BasicGainPlugin").expect("identifier");
        let info = NativeFrameInfo {
            callback_workers: 1,
            source_alpha: 0,
            width: 1,
            height: 1,
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 10.0,
            pixel_aspect_ratio: 1.0,
            render_scale: [1.0; 2],

            project_width: 1,
            project_height: 1,
            project_pixel_aspect_ratio: 1.0,
        };
        let input = [0.25f32, -0.5, 1.5, 0.25]
            .into_iter()
            .flat_map(f32::to_ne_bytes)
            .collect::<Vec<_>>();
        assert_eq!(
            NativeSession::create(
                mondrian_core::EffectProcessorOwnerId(uuid::Uuid::nil()),
                &binary,
                &bundle,
                &identifier,
                &input,
                &info,
                &[]
            )
            .err(),
            Some(2)
        );
        let nil = [0u8; 16];
        for namespace in [std::ptr::null(), nil.as_ptr()] {
            let mut handle = std::ptr::null_mut();
            // SAFETY: all non-null ranges are complete borrowed initialization
            // facts; namespace is either explicitly null or sixteen bytes.
            let status = unsafe {
                mondrian_openfx_session_create(
                    binary.as_ptr(),
                    bundle.as_ptr(),
                    identifier.as_ptr(),
                    1,
                    0,
                    OpenFxContext::Filter.native(),
                    namespace,
                    input.as_ptr().cast(),
                    input.len(),
                    &info,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    &mut handle,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                )
            };
            assert_eq!(status, 2);
            assert!(handle.is_null(), "invalid identity acquires no SDK owner");
        }
        let owner = mondrian_core::EffectProcessorOwnerId::new();
        let mut copied_owner = owner;
        let mut session = NativeSession::create(
            copied_owner,
            &binary,
            &bundle,
            &identifier,
            &input,
            &info,
            &[],
        )
        .expect("exact parent-owned namespace");
        copied_owner = mondrian_core::EffectProcessorOwnerId::new();
        assert_ne!(copied_owner, owner);
        let mut output = vec![0; input.len()];
        session
            .render(&input, &mut output, &info, &[])
            .expect("actual native image fetch");
        let library =
            unsafe { libloading::Library::new(&path) }.expect("read owned image-oracle export");
        type Identifier = unsafe extern "C" fn(c_int, *mut c_char, usize, *mut usize) -> c_int;
        let identifier: libloading::Symbol<'_, Identifier> =
            unsafe { library.get(b"SessionProbeImageIdentifier\0") }.expect("actual UID export");
        let mut text = [0u8; 256];
        let mut length = 0;
        assert_eq!(
            unsafe { identifier(0, text.as_mut_ptr().cast(), text.len(), &mut length) },
            0
        );
        let actual = std::str::from_utf8(&text[..length]).expect("ASCII UID");
        assert!(
            actual.starts_with(&format!("mondrian-ofx:{}:", owner.0.simple())),
            "namespace is the copied parent identity: {actual}"
        );
        assert!(!actual.contains(&copied_owner.0.simple().to_string()));
    }

    // S02 controls use the existing NativeSession API and owned pixel oracle.
    #[test]
    #[ignore = "requires the owned SessionProbe aux_transient_null native bundle"]
    fn native_message_suite_accepts_null_transient_target() {
        const TEST: &str =
            "openfx_host::shared_frame_tests::native_message_suite_accepts_null_transient_target";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "aux_transient_null")],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }
    #[test]
    #[ignore = "requires the owned SessionProbe aux_transient_descriptor native bundle"]
    fn native_message_suite_accepts_descriptor_transient_target() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_message_suite_accepts_descriptor_transient_target";
        if !qualification_child(
            TEST,
            &[(
                "MONDRIAN_OPENFX_SESSION_PROBE_MODE",
                "aux_transient_descriptor",
            )],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }
    #[test]
    #[ignore = "requires the owned SessionProbe aux_transient_instance native bundle"]
    fn native_message_suite_formats_utf8_instance_notices() {
        const TEST: &str =
            "openfx_host::shared_frame_tests::native_message_suite_formats_utf8_instance_notices";
        if !qualification_child(
            TEST,
            &[(
                "MONDRIAN_OPENFX_SESSION_PROBE_MODE",
                "aux_transient_instance",
            )],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }
    #[test]
    #[ignore = "requires the owned SessionProbe aux_transient_destroy native bundle"]
    fn native_message_suite_preserves_live_target_through_sdk_base_destruction() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_message_suite_preserves_live_target_through_sdk_base_destruction";
        if !qualification_child(
            TEST,
            &[(
                "MONDRIAN_OPENFX_SESSION_PROBE_MODE",
                "aux_transient_destroy",
            )],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }
    #[test]
    #[ignore = "requires the owned SessionProbe aux_question native bundle"]
    fn native_message_suite_refuses_questions_in_noninteractive_worker() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_message_suite_refuses_questions_in_noninteractive_worker";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "aux_question")],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }
    #[test]
    #[ignore = "requires the owned SessionProbe aux_invalid_handles native bundle"]
    fn native_auxiliary_suites_reject_wrong_object_and_rubbish_handles() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_auxiliary_suites_reject_wrong_object_and_rubbish_handles";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "aux_invalid_handles")],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }
    #[test]
    #[ignore = "requires the owned SessionProbe aux_progress native bundle"]
    fn native_progress_suite_owns_begin_update_end_lifecycle() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_progress_suite_owns_begin_update_end_lifecycle";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "aux_progress")],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }
    #[test]
    #[ignore = "requires the owned SessionProbe aux_timeline native bundle"]
    fn native_timeline_suite_reads_snapshot_and_refuses_unsatisfied_navigation() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_timeline_suite_reads_snapshot_and_refuses_unsatisfied_navigation";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "aux_timeline")],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }
    #[test]
    #[ignore = "requires the owned SessionProbe aux_warning native bundle"]
    fn native_persistent_warning_and_information_allow_actual_output() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_persistent_warning_and_information_allow_actual_output";
        if !qualification_child(
            TEST,
            &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "aux_warning")],
        ) {
            return;
        }
        native_actual_image_metadata_cases(false);
    }
    fn qualify_native_render_outcome(test: &str, selected: &str) {
        if !qualification_child(test, &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", selected)]) {
            return;
        }
        let path = resolve_openfx_binary(&PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY")
                .expect("owned priority fixture"),
        ))
        .expect("fixture module");
        let bundle_path = path
            .ancestors()
            .find(|path| path.extension().is_some_and(|extension| extension == "bundle"))
            .expect("fixture bundle");
        let binary = native_string(&path).expect("module path");
        let bundle = native_string(bundle_path).expect("bundle path");
        let identifier = CString::new("uk.co.thefoundry.BasicGainPlugin").expect("identifier");
        let scale = CString::new("scale").expect("fixture parameter");
        let mut parameters = [NativeParameter {
            name: scale.as_ptr(),
            kind: 1,
            value: [1.5, 0.0, 0.0, 0.0],
            query: None,
            query_context: std::ptr::null(),
            viewer_edit_confirmed: 0,
            query_revision: 0,
            query_mode: 0,
            payload: std::ptr::null(),
            payload_length: 0,
        }];
        let pixels = [
            [-0.0_f32, -0.25, 2.0, 0.0],
            [2.0, -4.0, 8.0, f32::MIN_POSITIVE],
            [-0.5, 0.75, 4.0, 0.25],
            [1.0, -2.0, 0.5, 1.0],
        ];
        let encode = |pixels: &[[f32; 4]]| {
            pixels
                .iter()
                .flat_map(|pixel| pixel.iter().flat_map(|lane| lane.to_ne_bytes()))
                .collect::<Vec<_>>()
        };
        let input = encode(&pixels);
        let expected = |gain: f32| encode(&pixels.map(|pixel| pixel.map(|lane| lane * gain)));
        let info = NativeFrameInfo {
            callback_workers: 1,
            source_alpha: 0,
            width: 2,
            height: 2,
            frame: 3.5,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 100.0,
            pixel_aspect_ratio: 1.5,
            render_scale: [1.0; 2],

            project_width: 2,
            project_height: 2,
            project_pixel_aspect_ratio: 1.5,
        };
        if selected.starts_with("render_purge_") {
            use std::sync::atomic::{AtomicUsize, Ordering};

            unsafe extern "C" fn admit_suite_bytes(context: *const c_void, total: usize) -> bool {
                // SAFETY: the test lends this meter through both serialized C ABI
                // calls and keeps it alive until all native callbacks return.
                let peak = unsafe { &*context.cast::<AtomicUsize>() };
                peak.fetch_max(total, Ordering::Relaxed);
                true
            }

            let peak = AtomicUsize::new(0);
            let control = NativeInvocationControl {
                context: std::ptr::from_ref(&peak).cast(),
                abort: None,
                progress: None,
                gui_open: 0,
                interactive_render: 0,
                question_work: 0,
                question: None,
                acquire_memory: None,
                device_backing_released: None,
                acquire_suite_memory: Some(admit_suite_bytes),
                admit_instance: None,
                render_access: None,
            };
            let control = (selected == "render_purge_recover").then_some(&control);
            let mut session = NativeSession::open(
                NativeSessionDefinition::filter_fixture(
                    mondrian_core::EffectProcessorOwnerId::new(),
                    &binary,
                    &bundle,
                    &identifier,
                ),
                NativeInitialInputs::Linear { input: &input, control },
                &info,
                &parameters,
            )
            .expect("native memory recovery owner");
            let creation_peak = peak.load(Ordering::Relaxed);
            unsafe extern "C" fn refuse_source_geometry(
                _: *const c_void,
                _: f64,
                _: *mut NativeSourceGeometry,
            ) -> c_int {
                8 // kOfxStatErrMemory
            }
            let provider = NativeSourceProvider {
                context: std::ptr::null(),
                fetch: None,
                geometry: Some(refuse_source_geometry),
                fetch_region: None,
                repack_only: 0,
            };
            let mut output = vec![0xa5; input.len()];
            let result = session.render_with_source_provider(
                &input,
                &mut output,
                &info,
                &parameters,
                control,
                None,
                &[],
                (selected == "render_purge_source_refused").then_some(&provider),
            );
            if control.is_some() {
                let render_peak = peak.load(Ordering::Relaxed);
                assert!(
                    render_peak > creation_peak,
                    "Render acquired backing for the plugin cache",
                );
                assert_eq!(
                    session.report.retained_suite_memory_bytes, creation_peak,
                    "PurgeCaches returned to the empty suite-registry baseline",
                );
            }
            let completion = session.report.completion;
            let feedback = session.take_feedback();
            drop(session);

            let directory = std::env::var_os("MONDRIAN_OPENFX_DESCRIBE_ACTION_RECEIPT_DIRECTORY")
                .expect("memory recovery action directory");
            let receipt = std::fs::read_to_string(
                PathBuf::from(directory).join(format!("actions-{}.txt", std::process::id())),
            )
            .expect("actual native action receipt");
            let returned = receipt
                .lines()
                .filter_map(|line| {
                    let parts = line.split_ascii_whitespace().collect::<Vec<_>>();
                    assert_eq!(parts[8], "complete=1");
                    (parts[4] == "return").then(|| {
                        let action = parts[3].trim_start_matches("Ofx");
                        let status = parts[7].trim_start_matches("status=");
                        (action, status.parse::<i32>().expect("numeric OFX status"))
                    })
                })
                .collect::<Vec<_>>();
            assert_eq!(
                returned.first().map(|row| row.0),
                Some("ActionCreateInstance")
            );
            assert_eq!(
                returned.last().map(|row| row.0),
                Some("ActionDestroyInstance")
            );
            let mut expected_actions = vec![
                ("ImageEffectActionBeginSequenceRender", 14),
                ("ImageEffectActionRender", 8),
                (
                    "ImageEffectActionEndSequenceRender",
                    if selected == "render_purge_end_failed" {
                        1
                    } else {
                        14
                    },
                ),
            ];
            if !matches!(
                selected,
                "render_purge_end_failed" | "render_purge_source_refused"
            ) {
                expected_actions.push((
                    "ActionPurgeCaches",
                    if selected == "render_purge_default" {
                        14
                    } else {
                        0
                    },
                ));
            }
            if matches!(
                selected,
                "render_purge_recover" | "render_purge_second_failure"
            ) {
                expected_actions.extend([
                    ("ImageEffectActionBeginSequenceRender", 14),
                    (
                        "ImageEffectActionRender",
                        if selected == "render_purge_recover" {
                            0
                        } else {
                            8
                        },
                    ),
                    ("ImageEffectActionEndSequenceRender", 14),
                ]);
            }
            assert_eq!(&returned[1..returned.len() - 1], expected_actions);
            if selected == "render_purge_recover" {
                assert_eq!(result, Ok(mondrian_core::ColorFrameAlpha::StraightFloat));
                assert_eq!(completion, 1);
                assert_eq!(output, expected(1.5));
                assert!(feedback.is_some());
            } else {
                assert_eq!(result, Err(NativeRenderError::Rejected(5)));
                assert_eq!(completion, 0);
                assert!(feedback.is_none());
            }
            assert_eq!(input, encode(&pixels), "immutable Source bits");
            return;
        }
        for _ in 0..2 {
            parameters[0].value[0] = 1.5;
            let mut session = NativeSession::create(
                mondrian_core::EffectProcessorOwnerId::new(),
                &binary,
                &bundle,
                &identifier,
                &input,
                &info,
                &parameters,
            )
            .expect("native owner");
            let mut output = vec![0xa5; input.len()];
            let result = session.render(&input, &mut output, &info, &parameters);
            if selected == "legacy_priority_error_only" {
                let Err(NativeRenderError::UserBlocked(first)) = result else {
                    panic!("complete frame plus Error remains recoverable: {result:?}");
                };
                assert!(first.is_blocked());
                assert_eq!(
                    first.persistent().expect("actual Error").id(),
                    "render.repair"
                );
                assert_eq!(
                    first.persistent().expect("actual Error").text(),
                    "Change scale to recover render"
                );
                assert_eq!(session.report.completion, 2);
                assert_eq!(session.report.output_alpha, -1);
                assert_eq!(
                    output,
                    expected(1.5),
                    "private staging is complete but unpublished"
                );
                assert!(
                    session.take_feedback().is_none(),
                    "no successful frame feedback"
                );
                output.fill(0xa5);
                let again = session.render(&input, &mut output, &info, &parameters);
                let Err(NativeRenderError::UserBlocked(second)) = again else {
                    panic!("unchanged author remains blocked without Render: {again:?}");
                };
                assert_eq!(second.native_owner(), first.native_owner());
                assert_eq!(second.persistent_revision(), first.persistent_revision());
                assert_eq!(
                    output,
                    vec![0xa5; input.len()],
                    "early blocking performs no Output fetch"
                );
                parameters[0].value[0] = 2.0;
                assert_eq!(
                    session.render(&input, &mut output, &info, &parameters),
                    Ok(mondrian_core::ColorFrameAlpha::StraightFloat)
                );
                assert_eq!(session.report.completion, 1);
                assert_eq!(session.report.output_alpha, 0);
                assert_eq!(output, expected(2.0));
                let recovered = session.take_feedback().expect("completed repaired frame");
                assert_eq!(recovered.native_owner(), first.native_owner());
                assert!(!recovered.is_blocked());
                assert!(recovered.persistent().is_none());
            } else {
                assert_eq!(result, Err(NativeRenderError::Rejected(5)), "{selected}");
                assert_eq!(
                    session.report.completion, 0,
                    "failure cannot publish a blocked/frame completion"
                );
                assert_eq!(
                    session.report.output_alpha, -1,
                    "failure cannot publish an output representation"
                );
                let native = session.report.feedback.decode().expect("actual conjunction report");
                assert!(
                    native.is_blocked(),
                    "actual Error remains in report despite rejected native action"
                );
                assert_eq!(
                    native.persistent().expect("actual Error").kind(),
                    mondrian_effects::EffectProcessorNoticeKind::Error
                );
                assert_eq!(
                    native.persistent().expect("actual Error").id(),
                    "render.repair"
                );
                assert_eq!(
                    native.persistent().expect("actual Error").text(),
                    "Change scale to recover render"
                );
                if selected == "legacy_priority_end_failed_error" {
                    assert_eq!(
                        output,
                        expected(1.5),
                        "End failure follows complete finite Basic output"
                    );
                } else {
                    assert_eq!(
                        output,
                        vec![0xa5; input.len()],
                        "ROI/Render failure precedes Output fetch"
                    );
                }
                assert!(
                    session.take_feedback().is_none(),
                    "rejected frame has no successful feedback"
                );
            }
            assert_eq!(input, encode(&pixels), "immutable Source bits");
        }
    }

    #[test]
    #[ignore = "requires the owned SessionProbe and its action receipt directory"]
    fn native_render_recovers_once_from_plugin_cache_pressure() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_render_recovers_once_from_plugin_cache_pressure";
        for selected in [
            "render_purge_recover",
            "render_purge_default",
            "render_purge_second_failure",
            "render_purge_end_failed",
            "render_purge_source_refused",
        ] {
            qualify_native_render_outcome(TEST, selected);
        }
    }

    #[test]
    #[ignore = "requires newly built owned legacy Render priority SessionProbe"]
    fn native_render_failures_dominate_persistent_error_without_publication() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_render_failures_dominate_persistent_error_without_publication";
        for selected in [
            "legacy_priority_render_fatal_error",
            "legacy_priority_roi_failed_error",
            "legacy_priority_end_failed_error",
        ] {
            qualify_native_render_outcome(TEST, selected);
        }
    }

    #[test]
    #[ignore = "requires newly built owned complete-frame Error/recovery SessionProbe"]
    fn native_complete_render_error_recovers_same_owner_after_author_change() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_complete_render_error_recovers_same_owner_after_author_change";
        qualify_native_render_outcome(TEST, "legacy_priority_error_only");
    }

    #[test]
    #[ignore = "requires the owned SessionProbe aux_error native bundle"]
    fn native_persistent_error_blocks_render_and_recovers_same_owner_after_author_change() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_persistent_error_blocks_render_and_recovers_same_owner_after_author_change";
        if !qualification_child(TEST, &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "aux_error")]) {
            return;
        }
        let path = resolve_openfx_binary(&PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY")
                .expect("owned auxiliary suite probe binary"),
        ))
        .expect("probe binary");
        let bundle_path = path
            .ancestors()
            .find(|path| path.extension().is_some_and(|extension| extension == "bundle"))
            .expect("probe bundle");
        let binary = native_string(&path).expect("binary");
        let bundle = native_string(bundle_path).expect("bundle");
        let identifier = CString::new("uk.co.thefoundry.BasicGainPlugin").expect("identifier");
        let name = CString::new("scale").expect("scale");
        let mut parameters = [NativeParameter {
            name: name.as_ptr(),
            query_mode: 0,
            kind: 1,
            value: [1.0, 0.0, 0.0, 0.0],
            payload: std::ptr::null(),
            payload_length: 0,
            query: None,
            query_context: std::ptr::null(),
            viewer_edit_confirmed: 0,
            query_revision: 0,
        }];
        let info = NativeFrameInfo {
            callback_workers: 1,
            source_alpha: 0,
            width: 1,
            height: 1,
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 100.0,
            pixel_aspect_ratio: 2.0,
            render_scale: [1.0; 2],

            project_width: 1,
            project_height: 1,
            project_pixel_aspect_ratio: 2.0,
        };
        let encode = |pixel: [f32; 4]| {
            pixel.iter().flat_map(|value| value.to_ne_bytes()).collect::<Vec<_>>()
        };
        let input = encode([0.25, -0.5, 1.5, 0.25]);
        let library =
            unsafe { libloading::Library::new(&path) }.expect("retain fixture counter module");
        type RenderCount = unsafe extern "C" fn() -> c_int;
        let count: libloading::Symbol<'_, RenderCount> =
            unsafe { library.get(b"SessionProbeAuxRenderCount\0") }
                .expect("fixture-only render counter");
        let mut session = NativeSession::create(
            mondrian_core::EffectProcessorOwnerId::new(),
            &binary,
            &bundle,
            &identifier,
            &input,
            &info,
            &parameters,
        )
        .expect("persistent Error leaves a valid native instance");
        let mut output = vec![0xa5; input.len()];
        let Err(NativeRenderError::UserBlocked(blocked)) =
            session.render(&input, &mut output, &info, &parameters)
        else {
            panic!("actual persistent Error is a recoverable typed disposition");
        };
        assert_eq!(blocked.invocation(), 1);
        assert_eq!(blocked.persistent_revision(), 1);
        let persistent = blocked.persistent().expect("actual persistent Error");
        assert_eq!(
            persistent.kind(),
            mondrian_effects::EffectProcessorNoticeKind::Error
        );
        assert_eq!(persistent.text(), "Change scale to recover");
        assert_eq!(persistent.id(), "user.repair");
        assert_eq!(
            unsafe { count() },
            0,
            "Render must not run while the persistent Error remains"
        );
        assert_eq!(
            output,
            vec![0xa5; input.len()],
            "no blocked frame bytes are published"
        );
        parameters[0].value[0] = 2.0;
        session
            .render(&input, &mut output, &info, &parameters)
            .expect("same instance recovers after authored InstanceChanged clears Error");
        assert_eq!(
            unsafe { count() },
            1,
            "recovery processes once without replay or owner replacement"
        );
        assert_eq!(
            output,
            encode([0.5, -1.0, 3.0, 0.5]),
            "independent official Basic analytic output"
        );
        let recovered = session.take_feedback().expect("actual same-owner clear");
        assert_eq!(recovered.native_owner(), blocked.native_owner());
        assert_eq!(recovered.invocation(), 2);
        assert!(recovered.persistent_revision() > blocked.persistent_revision());
        assert!(recovered.persistent().is_none());
    }

    #[test]
    #[ignore = "requires the owned SessionProbe aux_transient_instance bundle"]
    fn native_report_carries_exact_bounded_utf8_and_current_invocation() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_report_carries_exact_bounded_utf8_and_current_invocation";
        if !qualification_child(
            TEST,
            &[(
                "MONDRIAN_OPENFX_SESSION_PROBE_MODE",
                "aux_transient_instance",
            )],
        ) {
            return;
        }
        let path = resolve_openfx_binary(&PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").expect("owned fixture"),
        ))
        .expect("binary");
        let bundle = path
            .ancestors()
            .find(|path| path.extension().is_some_and(|extension| extension == "bundle"))
            .expect("bundle");
        let binary = native_string(&path).expect("binary");
        let bundle = native_string(bundle).expect("bundle");
        let identifier = CString::new("uk.co.thefoundry.BasicGainPlugin").expect("identifier");
        let name = CString::new("scale").expect("scale");
        let parameters = [NativeParameter {
            name: name.as_ptr(),
            query_mode: 0,
            kind: 1,
            value: [2.0, 0.0, 0.0, 0.0],
            payload: std::ptr::null(),
            payload_length: 0,
            query: None,
            query_context: std::ptr::null(),
            viewer_edit_confirmed: 0,
            query_revision: 0,
        }];
        let info = NativeFrameInfo {
            callback_workers: 1,
            source_alpha: 0,
            width: 1,
            height: 1,
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 100.0,
            pixel_aspect_ratio: 2.0,
            render_scale: [1.0; 2],

            project_width: 1,
            project_height: 1,
            project_pixel_aspect_ratio: 2.0,
        };
        let encode =
            |pixel: [f32; 4]| pixel.into_iter().flat_map(f32::to_ne_bytes).collect::<Vec<_>>();
        let input = encode([0.25, -0.5, 1.5, 0.25]);
        let mut output = vec![0xa5; input.len()];
        let mut session = NativeSession::create(
            mondrian_core::EffectProcessorOwnerId::new(),
            &binary,
            &bundle,
            &identifier,
            &input,
            &info,
            &parameters,
        )
        .expect("actual owner");
        let mut native_owner = None;
        for invocation in 1..=2 {
            assert_eq!(
                session.render(&input, &mut output, &info, &parameters),
                Ok(mondrian_core::ColorFrameAlpha::StraightFloat)
            );
            assert_eq!(output, encode([0.5, -1.0, 3.0, 0.5]));
            let snapshot = session.take_feedback().expect("actual matching report");
            assert_eq!(snapshot.invocation(), invocation);
            assert_eq!(snapshot.notices().len(), 6);
            assert!(!snapshot.is_blocked());
            for pair in snapshot.notices().chunks_exact(2) {
                assert_eq!(pair[0].text(), "说明🙂 7 1.250");
                assert_eq!(pair[0].id(), "");
                assert_eq!(pair[1].text(), "第二条通知✓");
                assert_eq!(pair[1].id(), "");
            }
            let kinds: Vec<_> = snapshot.notices().iter().map(|notice| notice.kind()).collect();
            use mondrian_effects::EffectProcessorNoticeKind as Kind;
            assert_eq!(
                kinds,
                [
                    Kind::Information,
                    Kind::Information,
                    Kind::Warning,
                    Kind::Warning,
                    Kind::Log,
                    Kind::Log
                ]
            );
            if let Some(owner) = native_owner {
                assert_eq!(snapshot.native_owner(), owner);
            } else {
                native_owner = Some(snapshot.native_owner());
            }
            assert!(
                session.take_feedback().is_none(),
                "one report is consumed once"
            );
        }
    }
    #[test]
    #[ignore = "requires current product and owned SessionProbe cooperative_abort mode"]
    fn native_public_owner_cancellation_reaches_live_abort_before_worker_retirement() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_public_owner_cancellation_reaches_live_abort_before_worker_retirement";
        const STARTED: &str = "MONDRIAN_OPENFX_COOPERATIVE_STARTED";
        const ABORTED: &str = "MONDRIAN_OPENFX_COOPERATIVE_ABORTED";
        let directory = tempfile::tempdir().expect("owned cooperative receipts");
        let started = directory.path().join("started.tsv");
        let aborted = directory.path().join("aborted.tsv");
        if !qualification_child(
            TEST,
            &[
                ("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "cooperative_abort"),
                (STARTED, started.to_str().expect("UTF-8 started path")),
                (ABORTED, aborted.to_str().expect("UTF-8 aborted path")),
            ],
        ) {
            return;
        }
        let helper = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").expect("pinned current product"),
        );
        let probe = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY")
                .expect("owned live-control probe"),
        );
        let started = PathBuf::from(std::env::var_os(STARTED).expect("actual receipt path"));
        let aborted = PathBuf::from(std::env::var_os(ABORTED).expect("actual receipt path"));
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &probe)
            .expect("actual isolated discovery");
        let format = mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let frame = mondrian_effects::EffectFloatFrame::from_pixels(
            mondrian_effects::EffectFrameExtent::new(1, 1),
            format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.25, -0.5, 1.5, 0.25]],
        )
        .expect("complete finite input");
        let mut session = OpenFxFilterSession::prepare(
            &helper,
            &inspection,
            "uk.co.thefoundry.BasicGainPlugin",
            1,
            1,
            format,
            mondrian_effects::EffectProjectGeometry::new(
                1,
                1,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect("explicit owner project geometry"),
            &mut || Ok(()),
        )
        .expect("same supervised native owner");
        let process = session.worker_process_id();
        let owner = session.processor_owner();
        let timing = OpenFxRenderTiming {
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 100.0,
        };
        let mut canceled_after_started = false;
        let result = session.render(&timing, &BTreeMap::new(), &frame, &mut || {
            if started.is_file() {
                let receipt =
                    std::fs::read_to_string(&started).expect("actual callback started record");
                if receipt.ends_with('\n') {
                    canceled_after_started = true;
                    return Err(OpenFxHostError::Canceled);
                }
            }
            Ok(())
        });
        assert!(
            canceled_after_started,
            "actual Render reached the fixture before owner cancellation"
        );
        assert!(
            matches!(result, Err(OpenFxHostError::Canceled)),
            "exact owner cancel, no frame/native fault: {result:?}"
        );
        assert_eq!(
            frame.pixels(),
            [[0.25, -0.5, 1.5, 0.25]],
            "no canceled pixels are published"
        );
        session.shutdown().expect("same bounded retirement authority");
        let started = std::fs::read_to_string(&started).expect("actual Render observation");
        let aborted = std::fs::read_to_string(&aborted)
            .expect("cooperative native abort must be observed before supervisor retirement");
        assert_eq!(
            started, aborted,
            "same live request/image/worker observed the signal, no DSP replay"
        );
        let (pid, uid) = aborted.trim_end().split_once('\t').expect("actual PID and Source UID");
        assert_eq!(pid.parse::<u32>().expect("actual PID"), process);
        let parts: Vec<_> = uid.split(':').collect();
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0], "mondrian-ofx");
        assert_eq!(parts[1], owner.0.simple().to_string());
        assert_eq!(parts[3], "Source");
        assert!(
            parts[2].parse::<std::num::NonZeroU64>().is_ok(),
            "actual image generation"
        );
        assert_eq!(started.lines().count(), 1, "one actual Render, no replay");
    }
    #[test]
    #[ignore = "requires current Stage B product and owned cooperative_progress fixture"]
    fn native_live_progress_precedes_completion_on_the_public_owner_thread() {
        const TEST: &str = "openfx_host::shared_frame_tests::native_live_progress_precedes_completion_on_the_public_owner_thread";
        const STARTED: &str = "MONDRIAN_OPENFX_COOPERATIVE_STARTED";
        const RELEASE: &str = "MONDRIAN_OPENFX_COOPERATIVE_RELEASE";
        let directory = tempfile::tempdir().expect("owned progress receipts");
        let started = directory.path().join("started.tsv");
        let release = directory.path().join("release");
        if !qualification_child(
            TEST,
            &[
                ("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "cooperative_progress"),
                (STARTED, started.to_str().expect("UTF-8 started path")),
                (RELEASE, release.to_str().expect("UTF-8 release path")),
            ],
        ) {
            return;
        }
        let helper = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").expect("pinned current product"),
        );
        let probe = PathBuf::from(
            std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY")
                .expect("owned live-control probe"),
        );
        let started = PathBuf::from(std::env::var_os(STARTED).expect("actual started path"));
        let release = PathBuf::from(std::env::var_os(RELEASE).expect("actual release path"));
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &probe)
            .expect("real isolated discovery");
        let format = mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let pixels = [[0.25_f32, -0.5, 1.5, 0.25]];
        let frame = mondrian_effects::EffectFloatFrame::from_pixels(
            mondrian_effects::EffectFrameExtent::new(1, 1),
            format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            pixels.to_vec(),
        )
        .expect("independent finite HDR input");
        let mut session = OpenFxFilterSession::prepare(
            &helper,
            &inspection,
            "uk.co.thefoundry.BasicGainPlugin",
            1,
            1,
            format,
            mondrian_effects::EffectProjectGeometry::new(
                1,
                1,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .expect("explicit owner project geometry"),
            &mut || Ok(()),
        )
        .expect("same supervised owner");
        let parent_thread = std::thread::current().id();
        let owner = session.processor_owner();
        let process_id = session.worker_process_id();
        let timing = OpenFxRenderTiming {
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 100.0,
        };
        let mut saw_live = false;
        let mut last_revision = 0;
        let output = session
            .render_observed(
                &timing,
                &BTreeMap::new(),
                &frame,
                Some(Instant::now() + Duration::from_secs(5)),
                mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                &mut |observation| {
                    assert_eq!(
                        std::thread::current().id(),
                        parent_thread,
                        "borrowed owner control never runs on a foreign callback thread"
                    );
                    if let OpenFxRenderObservation::Progress(progress) = observation {
                        assert_eq!(progress.owner, owner);
                        assert_eq!(progress.invocation, 1);
                        assert_eq!(
                            progress.origin,
                            mondrian_effects::EffectProcessorExecutionOrigin::SupervisedChild {
                                process_id: std::num::NonZeroU32::new(process_id)
                                    .expect("actual PID"),
                            }
                        );
                        assert!(progress.revision > last_revision);
                        last_revision = progress.revision;
                        if progress.progress.active() && progress.progress.fraction() == 0.375 {
                            assert_eq!(progress.progress.label().text(), "Live native render");
                            assert!(
                                !release.exists(),
                                "fixture remains inside Render until this observation"
                            );
                            let receipt =
                                std::fs::read_to_string(&started).expect("actual Render receipt");
                            assert_eq!(
                                receipt.lines().count(),
                                1,
                                "one stateful action, no replay"
                            );
                            saw_live = true;
                            std::fs::write(&release, b"release this actual render")
                                .expect("independent continuation");
                        }
                    }
                    Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                },
            )
            .expect("one completed real output");
        assert!(
            saw_live,
            "terminal-only snapshots cannot satisfy this oracle"
        );
        assert_eq!(
            output.pixels(),
            pixels,
            "independent Basic unit-gain pixel oracle"
        );
        assert_eq!(
            output.alpha(),
            mondrian_core::ColorFrameAlpha::StraightFloat
        );
        let feedback = session.take_feedback().expect("same terminal receipt");
        assert_eq!(feedback.owner, owner);
        assert!(!feedback.snapshot.progress().expect("actual end generation").active());
        session.shutdown().expect("joined same-owner teardown");
    }
}

#[cfg(test)]
mod native_gui_qualification;
