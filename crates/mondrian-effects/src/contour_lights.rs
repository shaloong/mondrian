//! Full-frame Float32 contour strokes (`builtin.contour_lights`, GEN-16).
//!
//! Image analysis uses the scalar path. Native masks additionally support
//! device rasterization from the exact same ordered dash geometry.
//! Both modes are stateless and deterministic.
//!
//! Image mode (`stroke = "1"`) gathers a scalar field from the primary frame
//! (unbound `input_layer`) or from the graph-resolved auxiliary frame, applies
//! an optional scalar Gaussian pre-blur, optional inversion and a `>= T/255`
//! threshold, traces pixel-square boundary loops with a right-turn rule at
//! degree-4 vertices, simplifies with closed-loop Ramer-Douglas-Peucker, then
//! orders loops lexicographically. Mask mode (`stroke = "2"`) reuses the
//! existing `mask_path_stroke::flatten_shape` geometry in authored order.
//!
//! Slots, dash arclength, deterministic SplitMix64 jitter/weights, cyclic
//! phase, midpoint rotation about the visible interval, distance-to-polyline
//! coverage, the piecewise opacity profile and straight-alpha source-over
//! blending all follow the design document. All geometry/profile arithmetic is
//! f64; the canvas is straight RGBA f32.

use std::hash::{Hash, Hasher};

use glam::DVec2;
use mondrian_core::VisualSourceReference;

use crate::auxiliary::{sample_auxiliary_f32, AuxiliaryFloatFrame};
use crate::mask::MaskShape;
use crate::mask_path_stroke::{ControlledMaskPathStrokeError, MaskPathStrokeError};
use crate::AuxiliarySampling;

mod path_layout;
pub use path_layout::ContourLightsPathLayout;

// ---------------------------------------------------------------------------
// Authored defaults, ranges and units
// ---------------------------------------------------------------------------

/// Default `invert_input`: do not invert the scalar field.
pub const CONTOUR_LIGHTS_DEFAULT_INVERT_INPUT: bool = false;
/// Default `stroke` key: image contour strokes.
pub const CONTOUR_LIGHTS_DEFAULT_STROKE: &str = "1";
/// Default `if_layer_size_differs` key: stretch.
pub const CONTOUR_LIGHTS_DEFAULT_IF_LAYER_SIZE_DIFFERS: &str = "1";
/// Default `channel` key: luminance.
pub const CONTOUR_LIGHTS_DEFAULT_CHANNEL: &str = "1";
/// Default threshold, raw 8-bit code.
pub const CONTOUR_LIGHTS_DEFAULT_THRESHOLD: f64 = 127.0;
/// Lowest threshold.
pub const CONTOUR_LIGHTS_MIN_THRESHOLD: f64 = 0.0;
/// Highest threshold.
pub const CONTOUR_LIGHTS_MAX_THRESHOLD: f64 = 255.0;
/// Default pre-blur sigma in pixels.
pub const CONTOUR_LIGHTS_DEFAULT_PREBLUR: f64 = 0.0;
/// Highest pre-blur sigma in pixels.
pub const CONTOUR_LIGHTS_MAX_PREBLUR: f64 = 50.0;
/// Default simplification tolerance in pixels.
pub const CONTOUR_LIGHTS_DEFAULT_TOLERANCE: f64 = 0.5;
/// Highest simplification tolerance in pixels.
pub const CONTOUR_LIGHTS_MAX_TOLERANCE: f64 = 5.0;
/// Default `render` key: selected contour.
pub const CONTOUR_LIGHTS_DEFAULT_RENDER: &str = "1";
/// Default `selected_contour`, 1-based.
pub const CONTOUR_LIGHTS_DEFAULT_SELECTED_CONTOUR: u32 = 1;
/// Highest `selected_contour`.
pub const CONTOUR_LIGHTS_MAX_SELECTED_CONTOUR: u32 = 1_000;
/// Default `if_shorter_contour` key: reduce segment count.
pub const CONTOUR_LIGHTS_DEFAULT_IF_SHORTER_CONTOUR: &str = "1";
/// Default `segments`.
pub const CONTOUR_LIGHTS_DEFAULT_SEGMENTS: u32 = 32;
/// Highest `segments`.
pub const CONTOUR_LIGHTS_MAX_SEGMENTS: u32 = 250;
/// Default `length` fraction.
pub const CONTOUR_LIGHTS_DEFAULT_LENGTH: f64 = 1.0;
/// Default `segment_distribution` key: random slots.
pub const CONTOUR_LIGHTS_DEFAULT_SEGMENT_DISTRIBUTION: &str = "2";
/// Default `random_phase` bound.
pub const CONTOUR_LIGHTS_DEFAULT_RANDOM_PHASE: f64 = 0.0;
/// Highest `random_phase`.
pub const CONTOUR_LIGHTS_MAX_RANDOM_PHASE: f64 = 1.0;
/// Default `random_seed`.
pub const CONTOUR_LIGHTS_DEFAULT_RANDOM_SEED: u32 = 1;
/// Highest `random_seed`.
pub const CONTOUR_LIGHTS_MAX_RANDOM_SEED: u32 = 1_000;
/// Default `blend_mode` key: Add.
pub const CONTOUR_LIGHTS_DEFAULT_BLEND_MODE: &str = "2";
/// Default ink RGB, its alpha slot is ignored.
pub const CONTOUR_LIGHTS_DEFAULT_COLOR: [f32; 3] = [1.0, 1.0, 0.0];
/// Default stroke width in pixels.
pub const CONTOUR_LIGHTS_DEFAULT_WIDTH: f64 = 2.0;
/// Lowest stroke width in pixels.
pub const CONTOUR_LIGHTS_MIN_WIDTH: f64 = 0.5;
/// Highest stroke width in pixels.
pub const CONTOUR_LIGHTS_MAX_WIDTH: f64 = 100.0;
/// Default hardness.
pub const CONTOUR_LIGHTS_DEFAULT_HARDNESS: f64 = 0.0;
/// Highest hardness.
pub const CONTOUR_LIGHTS_MAX_HARDNESS: f64 = 1.0;
/// Default start opacity.
pub const CONTOUR_LIGHTS_DEFAULT_START_OPACITY: f64 = 1.0;
/// Default midpoint opacity (raw range is -1..=1).
pub const CONTOUR_LIGHTS_DEFAULT_MID_OPACITY: f64 = 0.0;
/// Default midpoint position.
pub const CONTOUR_LIGHTS_DEFAULT_MID_POSITION: f64 = 0.5;
/// Lowest midpoint position: the dump-rounded envelope lower bound.
pub const CONTOUR_LIGHTS_MIN_MID_POSITION: f64 = 0.0009918;
/// Highest midpoint position.
pub const CONTOUR_LIGHTS_MAX_MID_POSITION: f64 = 0.999;
/// Default end opacity.
pub const CONTOUR_LIGHTS_DEFAULT_END_OPACITY: f64 = 0.0;

/// Fixed deterministic salt for per-slot weights, ASCII "CONTOUR_LIGHTSLOT".
const CONTOUR_LIGHTS_SLOT_SALT: u64 = 0x5645_4741_534C_4F54;
/// Fixed deterministic salt for per-dash phase jitter, ASCII "CONTOUR_LIGHTSPHAS".
const CONTOUR_LIGHTS_PHASE_SALT: u64 = 0x5645_4741_5048_4153;

/// Checked scalar pass stride in pixels/edges.
const CONTOUR_LIGHTS_SCALAR_CHECKPOINT_STRIDE: usize = 4_096;
/// Checked dash candidate stride.
const CONTOUR_LIGHTS_DASH_CANDIDATE_CHECKPOINT_STRIDE: usize = 64;

// ---------------------------------------------------------------------------
// Option tables and typed enums
// ---------------------------------------------------------------------------

/// One bilingual enum option in authoritative code order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContourLightsOption {
    /// Stable schema code (and enum key) for this option, 1-based.
    pub code: u8,
    /// Chinese display label.
    pub zh: &'static str,
    /// English display label.
    pub en: &'static str,
}

/// `stroke` options: where contours come from.
pub const CONTOUR_LIGHTS_STROKE_OPTIONS: [ContourLightsOption; 2] = [
    ContourLightsOption {
        code: 1,
        zh: "等高线描边",
        en: "Image contour strokes",
    },
    ContourLightsOption {
        code: 2,
        zh: "蒙版路径描边",
        en: "Mask-path strokes",
    },
];

/// `if_layer_size_differs` options: auxiliary sampling transform.
pub const CONTOUR_LIGHTS_SIZE_OPTIONS: [ContourLightsOption; 2] = [
    ContourLightsOption { code: 1, zh: "拉伸适配", en: "Stretch" },
    ContourLightsOption { code: 2, zh: "中心裁剪", en: "Center crop" },
];

/// `channel` options: scalar selector in image mode.
pub const CONTOUR_LIGHTS_CHANNEL_OPTIONS: [ContourLightsOption; 9] = [
    ContourLightsOption { code: 1, zh: "亮度", en: "Luminance" },
    ContourLightsOption { code: 2, zh: "红", en: "Red" },
    ContourLightsOption { code: 3, zh: "绿", en: "Green" },
    ContourLightsOption { code: 4, zh: "蓝", en: "Blue" },
    ContourLightsOption { code: 5, zh: "透明度", en: "Alpha" },
    ContourLightsOption { code: 6, zh: "最大通道", en: "Max RGB" },
    ContourLightsOption { code: 7, zh: "最小通道", en: "Min RGB" },
    ContourLightsOption { code: 8, zh: "平均通道", en: "Mean RGB" },
    ContourLightsOption { code: 9, zh: "饱和度", en: "Saturation" },
];

/// `render` options.
pub const CONTOUR_LIGHTS_RENDER_OPTIONS: [ContourLightsOption; 2] = [
    ContourLightsOption {
        code: 1, zh: "选定等高线", en: "Selected contour"
    },
    ContourLightsOption { code: 2, zh: "所有等高线", en: "All contours" },
];

/// `if_shorter_contour` options.
pub const CONTOUR_LIGHTS_SHORTER_OPTIONS: [ContourLightsOption; 2] = [
    ContourLightsOption {
        code: 1,
        zh: "缩减片段数",
        en: "Reduce segment count",
    },
    ContourLightsOption { code: 2, zh: "跳过", en: "Skip" },
];

/// `segment_distribution` options.
pub const CONTOUR_LIGHTS_DISTRIBUTION_OPTIONS: [ContourLightsOption; 2] = [
    ContourLightsOption { code: 1, zh: "等长", en: "Even slots" },
    ContourLightsOption { code: 2, zh: "随机", en: "Random slots" },
];

/// `blend_mode` options.
pub const CONTOUR_LIGHTS_BLEND_OPTIONS: [ContourLightsOption; 4] = [
    ContourLightsOption { code: 1, zh: "正常", en: "Normal" },
    ContourLightsOption { code: 2, zh: "添加", en: "Add" },
    ContourLightsOption { code: 3, zh: "屏幕", en: "Screen" },
    ContourLightsOption { code: 4, zh: "叠加", en: "Overlay" },
];

macro_rules! contour_lights_enum {
    ($(#[$doc:meta])* $name:ident { $(($variant:ident, $code:literal, $key:literal)),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $(
                #[doc = concat!("Option key `", $key, "`.")]
                $variant,
            )+
        }

        impl $name {
            /// The stable schema key for this option.
            #[must_use]
            pub const fn key(self) -> &'static str {
                match self { $(Self::$variant => $key,)+ }
            }

            /// The stable schema code for this option.
            #[must_use]
            pub const fn code(self) -> u8 {
                match self { $(Self::$variant => $code,)+ }
            }

            /// Parse a schema enum key; unknown keys are rejected.
            #[must_use]
            pub fn from_key(key: &str) -> Option<Self> {
                match key { $($key => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

contour_lights_enum! {
    /// Source of contour geometry for the ContourLights effect.
    ContourLightsStrokeSource {
        (ImageContours, 1, "1"),
        (MaskPaths, 2, "2"),
    }
}

contour_lights_enum! {
    /// Auxiliary frame normalization when layer sizes differ.
    ContourLightsSizeFit {
        (Stretch, 1, "1"),
        (CenterCrop, 2, "2"),
    }
}

contour_lights_enum! {
    /// Scalar selector used to build the image-mode field.
    ContourLightsChannel {
        (Luminance, 1, "1"),
        (Red, 2, "2"),
        (Green, 3, "3"),
        (Blue, 4, "4"),
        (Alpha, 5, "5"),
        (MaxRgb, 6, "6"),
        (MinRgb, 7, "7"),
        (MeanRgb, 8, "8"),
        (Saturation, 9, "9"),
    }
}

contour_lights_enum! {
    /// Which canonical contours are painted.
    ContourLightsRender {
        (Selected, 1, "1"),
        (All, 2, "2"),
    }
}

contour_lights_enum! {
    /// Behavior for a contour whose mean slot is shorter than the stroke width.
    ContourLightsShortRule {
        (Reduce, 1, "1"),
        (Skip, 2, "2"),
    }
}

contour_lights_enum! {
    /// Slot weight distribution.
    ContourLightsDistribution {
        (Even, 1, "1"),
        (Random, 2, "2"),
    }
}

contour_lights_enum! {
    /// Project-defined dash compositing blend modes.
    ContourLightsBlend {
        (Normal, 1, "1"),
        (Add, 2, "2"),
        (Screen, 3, "3"),
        (Overlay, 4, "4"),
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why a [`ContourLightsGrade`] or one ContourLights execution was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ContourLightsError {
    /// A named authored field is not finite.
    #[error("contour_lights {0} must be finite")]
    NonFinite(&'static str),
    /// A named authored field is outside its inclusive authored range.
    #[error("contour_lights {0} is outside its authored range")]
    OutOfRange(&'static str),
    /// A frame's pixel slice does not have exactly `width * height` samples.
    #[error("contour_lights pixel buffer does not match the frame extent")]
    InvalidPixelBuffer,
    /// The frame extent overflows the addressable u32 pixel range.
    #[error("contour_lights frame extent overflows the addressable range")]
    ExtentOverflow,
    /// A bounded kernel allocation could not be made.
    #[error("contour_lights could not allocate {resource}")]
    AllocationFailed {
        /// The allocation that failed.
        resource: &'static str,
    },
    /// A source, auxiliary or canvas sample contains a non-finite channel.
    #[error("contour_lights source pixel contains a non-finite channel")]
    NonFiniteInput,
    /// The grade binds an analysis source but the graph supplied no auxiliary frame.
    #[error("contour_lights auxiliary frame is missing for its bound input layer")]
    MissingAuxiliary,
    /// The mask flattener rejected one shape's geometry.
    #[error("contour_lights invalid mask geometry: {0}")]
    InvalidMaskGeometry(MaskPathStrokeError),
    /// A fixed flattener budget was exceeded.
    #[error("contour_lights {resource} exceeded the fixed limit of {limit}")]
    BudgetExceeded {
        /// The exhausted resource.
        resource: &'static str,
        /// The fixed limit.
        limit: usize,
    },
    /// A traced boundary did not produce a closed cycle (invariant failure).
    #[error("contour_lights boundary traversal did not close")]
    InvalidBoundary,
}

/// Error from the cancellable ContourLights adapter, preserving the caller's checkpoint error.
#[derive(Debug)]
pub enum ContourLightsControlledError<E> {
    /// Domain, geometry or frame validation failed.
    ContourLights(ContourLightsError),
    /// The caller's cancellation/deadline checkpoint returned its own error.
    Checkpoint(E),
}

impl<E> From<ContourLightsError> for ContourLightsControlledError<E> {
    fn from(error: ContourLightsError) -> Self {
        Self::ContourLights(error)
    }
}

// ---------------------------------------------------------------------------
// Validated authored grade
// ---------------------------------------------------------------------------

/// Contour source, detection and selection in author units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContourLightsContours {
    /// Source of contours (image threshold or native mask paths).
    pub stroke: ContourLightsStrokeSource,
    /// Authored analysis source binding; only meaningful in image mode.
    pub input_layer: VisualSourceReference,
    /// Whether the scalar field is inverted before the threshold.
    pub invert_input: bool,
    /// How a bound auxiliary frame is normalized to the primary extent.
    pub if_layer_size_differs: ContourLightsSizeFit,
    /// Scalar channel selector.
    pub channel: ContourLightsChannel,
    /// Raw threshold code, `0..=255`.
    pub threshold: f64,
    /// Scalar Gaussian pre-blur sigma in pixels.
    pub preblur: f64,
    /// Closed-loop RDP tolerance in pixels.
    pub tolerance: f64,
    /// Selected/all canonical contour rendering.
    pub render: ContourLightsRender,
    /// 1-based selected canonical contour index.
    pub selected_contour: u32,
    /// Short-contour policy.
    pub if_shorter_contour: ContourLightsShortRule,
}

impl Default for ContourLightsContours {
    fn default() -> Self {
        Self {
            stroke: ContourLightsStrokeSource::ImageContours,
            input_layer: VisualSourceReference::Unbound,
            invert_input: CONTOUR_LIGHTS_DEFAULT_INVERT_INPUT,
            if_layer_size_differs: ContourLightsSizeFit::Stretch,
            channel: ContourLightsChannel::Luminance,
            threshold: CONTOUR_LIGHTS_DEFAULT_THRESHOLD,
            preblur: CONTOUR_LIGHTS_DEFAULT_PREBLUR,
            tolerance: CONTOUR_LIGHTS_DEFAULT_TOLERANCE,
            render: ContourLightsRender::Selected,
            selected_contour: CONTOUR_LIGHTS_DEFAULT_SELECTED_CONTOUR,
            if_shorter_contour: ContourLightsShortRule::Reduce,
        }
    }
}

/// Dash distribution along a contour, including deterministic jitter.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContourLightsDashes {
    /// Signed cyclic phase in turns.
    pub path: f64,
    /// Authored segments before short-contour adaptation.
    pub segments: u32,
    /// Fraction of each slot occupied by its dash.
    pub length: f64,
    /// Slot weight distribution.
    pub segment_distribution: ContourLightsDistribution,
    /// Dash rotation in degrees, positive clockwise.
    pub rotation: f64,
    /// Bounded per-dash arclength jitter amount.
    pub random_phase: f64,
    /// Integer PRNG domain separator.
    pub random_seed: u32,
}

impl Default for ContourLightsDashes {
    fn default() -> Self {
        Self {
            path: 0.0,
            segments: CONTOUR_LIGHTS_DEFAULT_SEGMENTS,
            length: CONTOUR_LIGHTS_DEFAULT_LENGTH,
            segment_distribution: ContourLightsDistribution::Random,
            rotation: 0.0,
            random_phase: CONTOUR_LIGHTS_DEFAULT_RANDOM_PHASE,
            random_seed: CONTOUR_LIGHTS_DEFAULT_RANDOM_SEED,
        }
    }
}

/// Stroke color, opacity profile and compositing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContourLightsInk {
    /// Dash blend mode.
    pub blend_mode: ContourLightsBlend,
    /// Ink RGB, unbounded finite HDR values in authored order.
    pub ink_rgb: [f32; 3],
    /// Full stroke width in pixels.
    pub width: f64,
    /// Edge hardness in `0..=1`.
    pub hardness: f64,
    /// Opacity profile value at `t=0`.
    pub start_opacity: f64,
    /// Raw signed midpoint opacity in `-1..=1`.
    pub mid_opacity: f64,
    /// Opacity profile knot `p` in `(0,1)`.
    pub mid_position: f64,
    /// Opacity profile value at `t=1`.
    pub end_opacity: f64,
}

impl Default for ContourLightsInk {
    fn default() -> Self {
        Self {
            blend_mode: ContourLightsBlend::Add,
            ink_rgb: CONTOUR_LIGHTS_DEFAULT_COLOR,
            width: CONTOUR_LIGHTS_DEFAULT_WIDTH,
            hardness: CONTOUR_LIGHTS_DEFAULT_HARDNESS,
            start_opacity: CONTOUR_LIGHTS_DEFAULT_START_OPACITY,
            mid_opacity: CONTOUR_LIGHTS_DEFAULT_MID_OPACITY,
            mid_position: CONTOUR_LIGHTS_DEFAULT_MID_POSITION,
            end_opacity: CONTOUR_LIGHTS_DEFAULT_END_OPACITY,
        }
    }
}

/// ContourLights controls. Inactive contour and stroke fields also participate in identity.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ContourLightsParameters {
    /// Input and contour extraction.
    pub contours: ContourLightsContours,
    /// Placement, phasing and distribution.
    pub dashes: ContourLightsDashes,
    /// Stroke appearance.
    pub ink: ContourLightsInk,
}

/// Validated authored parameters of one `builtin.contour_lights` node.
///
/// Fields are private so only a fully validated value can reach the kernel.
/// Validation never clamps authored values. All authored doubles are stored as
/// canonical f64 bits (`-0` becomes `+0`); enum fields are typed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContourLightsGrade {
    stroke: ContourLightsStrokeSource,
    input_layer: VisualSourceReference,
    invert_input: bool,
    if_layer_size_differs: ContourLightsSizeFit,
    channel: ContourLightsChannel,
    threshold: f64,
    preblur: f64,
    tolerance: f64,
    render: ContourLightsRender,
    selected_contour: u32,
    if_shorter_contour: ContourLightsShortRule,
    path: f64,
    segments: u32,
    length: f64,
    segment_distribution: ContourLightsDistribution,
    rotation: f64,
    random_phase: f64,
    random_seed: u32,
    blend_mode: ContourLightsBlend,
    ink_rgb: [f64; 3],
    width: f64,
    hardness: f64,
    start_opacity: f64,
    mid_opacity: f64,
    mid_position: f64,
    end_opacity: f64,
}

fn validate_finite(value: f64, field: &'static str) -> Result<f64, ContourLightsError> {
    if !value.is_finite() {
        return Err(ContourLightsError::NonFinite(field));
    }
    // Make +0 and -0 one content identity as well as one physical value.
    Ok(if value == 0.0 { 0.0 } else { value })
}

fn validate_bounded(
    value: f64,
    field: &'static str,
    min: f64,
    max: f64,
) -> Result<f64, ContourLightsError> {
    let value = validate_finite(value, field)?;
    if !(min..=max).contains(&value) {
        return Err(ContourLightsError::OutOfRange(field));
    }
    Ok(value)
}

impl ContourLightsGrade {
    /// Validate all controls, retaining the original precision of the authored geometry.
    ///
    /// `ink_rgb` is the ink color's RGB triplet; its alpha slot is ignored and
    /// cannot be passed here. Integers are validated against the schema's
    /// inclusive domains. No authored value is clamped.
    pub fn new(parameters: ContourLightsParameters) -> Result<Self, ContourLightsError> {
        let ContourLightsParameters {
            contours:
                ContourLightsContours {
                    stroke,
                    input_layer,
                    invert_input,
                    if_layer_size_differs,
                    channel,
                    threshold,
                    preblur,
                    tolerance,
                    render,
                    selected_contour,
                    if_shorter_contour,
                },
            dashes:
                ContourLightsDashes {
                    path,
                    segments,
                    length,
                    segment_distribution,
                    rotation,
                    random_phase,
                    random_seed,
                },
            ink:
                ContourLightsInk {
                    blend_mode,
                    ink_rgb,
                    width,
                    hardness,
                    start_opacity,
                    mid_opacity,
                    mid_position,
                    end_opacity,
                },
        } = parameters;
        let threshold = validate_bounded(
            threshold,
            "threshold",
            CONTOUR_LIGHTS_MIN_THRESHOLD,
            CONTOUR_LIGHTS_MAX_THRESHOLD,
        )?;
        let preblur = validate_bounded(preblur, "preblur", 0.0, CONTOUR_LIGHTS_MAX_PREBLUR)?;
        let tolerance =
            validate_bounded(tolerance, "tolerance", 0.0, CONTOUR_LIGHTS_MAX_TOLERANCE)?;
        let length = validate_bounded(length, "length", 0.0, 1.0)?;
        let width = validate_bounded(
            width,
            "width",
            CONTOUR_LIGHTS_MIN_WIDTH,
            CONTOUR_LIGHTS_MAX_WIDTH,
        )?;
        let hardness = validate_bounded(hardness, "hardness", 0.0, CONTOUR_LIGHTS_MAX_HARDNESS)?;
        let start_opacity = validate_bounded(start_opacity, "start_opacity", 0.0, 1.0)?;
        let mid_opacity = validate_bounded(mid_opacity, "mid_opacity", -1.0, 1.0)?;
        let mid_position = validate_bounded(
            mid_position,
            "mid_position",
            CONTOUR_LIGHTS_MIN_MID_POSITION,
            CONTOUR_LIGHTS_MAX_MID_POSITION,
        )?;
        let end_opacity = validate_bounded(end_opacity, "end_opacity", 0.0, 1.0)?;
        let path = validate_finite(path, "path")?;
        let rotation = validate_finite(rotation, "rotation")?;
        let random_phase = validate_bounded(random_phase, "random_phase", 0.0, 1.0)?;
        if selected_contour == 0 || selected_contour > CONTOUR_LIGHTS_MAX_SELECTED_CONTOUR {
            return Err(ContourLightsError::OutOfRange("selected_contour"));
        }
        if segments == 0 || segments > CONTOUR_LIGHTS_MAX_SEGMENTS {
            return Err(ContourLightsError::OutOfRange("segments"));
        }
        if random_seed == 0 || random_seed > CONTOUR_LIGHTS_MAX_RANDOM_SEED {
            return Err(ContourLightsError::OutOfRange("random_seed"));
        }
        let mut ink = [0.0_f64; 3];
        for (index, slot) in ink.iter_mut().enumerate() {
            let channel = ink_rgb[index];
            if !channel.is_finite() {
                return Err(ContourLightsError::NonFinite("color"));
            }
            *slot = f64::from(channel);
            if *slot == 0.0 {
                *slot = 0.0;
            }
        }
        Ok(Self {
            stroke,
            input_layer,
            invert_input,
            if_layer_size_differs,
            channel,
            threshold,
            preblur,
            tolerance,
            render,
            selected_contour,
            if_shorter_contour,
            path,
            segments,
            length,
            segment_distribution,
            rotation,
            random_phase,
            random_seed,
            blend_mode,
            ink_rgb: ink,
            width,
            hardness,
            start_opacity,
            mid_opacity,
            mid_position,
            end_opacity,
        })
    }

    /// Source of contours (image threshold or native mask paths).
    #[must_use]
    pub const fn stroke(&self) -> ContourLightsStrokeSource {
        self.stroke
    }
    /// Authored analysis source binding; only meaningful in image mode.
    #[must_use]
    pub const fn input_layer(&self) -> VisualSourceReference {
        self.input_layer
    }
    /// Whether the scalar field is inverted before the threshold.
    #[must_use]
    pub const fn invert_input(&self) -> bool {
        self.invert_input
    }
    /// How a bound auxiliary frame is normalized to the primary extent.
    #[must_use]
    pub const fn if_layer_size_differs(&self) -> ContourLightsSizeFit {
        self.if_layer_size_differs
    }
    /// Scalar channel selector.
    #[must_use]
    pub const fn channel(&self) -> ContourLightsChannel {
        self.channel
    }
    /// Raw threshold code, `0..=255`.
    #[must_use]
    pub const fn threshold(&self) -> f64 {
        self.threshold
    }
    /// Scalar Gaussian pre-blur sigma in pixels.
    #[must_use]
    pub const fn preblur(&self) -> f64 {
        self.preblur
    }
    /// Closed-loop RDP tolerance in pixels.
    #[must_use]
    pub const fn tolerance(&self) -> f64 {
        self.tolerance
    }
    /// Selected/all canonical contour rendering.
    #[must_use]
    pub const fn render(&self) -> ContourLightsRender {
        self.render
    }
    /// 1-based selected canonical contour index.
    #[must_use]
    pub const fn selected_contour(&self) -> u32 {
        self.selected_contour
    }
    /// Short-contour policy.
    #[must_use]
    pub const fn if_shorter_contour(&self) -> ContourLightsShortRule {
        self.if_shorter_contour
    }
    /// Signed cyclic phase in turns.
    #[must_use]
    pub const fn path(&self) -> f64 {
        self.path
    }
    /// Authored segments before short-contour adaptation.
    #[must_use]
    pub const fn segments(&self) -> u32 {
        self.segments
    }
    /// Fraction of each slot occupied by its dash.
    #[must_use]
    pub const fn length(&self) -> f64 {
        self.length
    }
    /// Slot weight distribution.
    #[must_use]
    pub const fn segment_distribution(&self) -> ContourLightsDistribution {
        self.segment_distribution
    }
    /// Dash rotation in degrees, positive clockwise.
    #[must_use]
    pub const fn rotation(&self) -> f64 {
        self.rotation
    }
    /// Bounded per-dash arclength jitter amount.
    #[must_use]
    pub const fn random_phase(&self) -> f64 {
        self.random_phase
    }
    /// Integer PRNG domain separator.
    #[must_use]
    pub const fn random_seed(&self) -> u32 {
        self.random_seed
    }
    /// Dash blend mode.
    #[must_use]
    pub const fn blend_mode(&self) -> ContourLightsBlend {
        self.blend_mode
    }
    /// Ink RGB, unbounded finite HDR values in authored order.
    #[must_use]
    pub const fn ink_rgb(&self) -> [f64; 3] {
        self.ink_rgb
    }
    /// Full stroke width in pixels.
    #[must_use]
    pub const fn width(&self) -> f64 {
        self.width
    }
    /// Edge hardness in `0..=1`.
    #[must_use]
    pub const fn hardness(&self) -> f64 {
        self.hardness
    }
    /// Opacity profile value at `t=0`.
    #[must_use]
    pub const fn start_opacity(&self) -> f64 {
        self.start_opacity
    }
    /// Raw signed midpoint opacity in `-1..=1`.
    #[must_use]
    pub const fn mid_opacity(&self) -> f64 {
        self.mid_opacity
    }
    /// Midpoint opacity mapped with `q = clamp((v+1)/2, 0, 1)`.
    #[must_use]
    pub fn mapped_mid_opacity(&self) -> f64 {
        ((self.mid_opacity + 1.0) * 0.5).clamp(0.0, 1.0)
    }
    /// Opacity profile knot `p` in `(0,1)`.
    #[must_use]
    pub const fn mid_position(&self) -> f64 {
        self.mid_position
    }
    /// Opacity profile value at `t=1`.
    #[must_use]
    pub const fn end_opacity(&self) -> f64 {
        self.end_opacity
    }

    /// Whether the authored controls are guaranteed to ink nothing before geometry.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.length == 0.0
            || (self.start_opacity == 0.0 && self.mid_opacity == -1.0 && self.end_opacity == 0.0)
    }

    /// Hash of all 26 authored fields in workbook order, including fields that
    /// are inactive in the selected mode. `input_layer` is included through its
    /// stable `VisualSourceReference` hash; the graph separately carries the
    /// auxiliary dependency. `path`/`rotation` are hashed raw, never reduced.
    pub fn hash_signature<H: Hasher>(&self, state: &mut H) {
        self.stroke.code().hash(state);
        self.input_layer.hash(state);
        self.invert_input.hash(state);
        self.if_layer_size_differs.code().hash(state);
        self.channel.code().hash(state);
        self.threshold.to_bits().hash(state);
        self.preblur.to_bits().hash(state);
        self.tolerance.to_bits().hash(state);
        self.render.code().hash(state);
        self.selected_contour.hash(state);
        self.if_shorter_contour.code().hash(state);
        self.path.to_bits().hash(state);
        self.segments.hash(state);
        self.length.to_bits().hash(state);
        self.segment_distribution.code().hash(state);
        self.rotation.to_bits().hash(state);
        self.random_phase.to_bits().hash(state);
        self.random_seed.hash(state);
        self.blend_mode.code().hash(state);
        self.ink_rgb[0].to_bits().hash(state);
        self.ink_rgb[1].to_bits().hash(state);
        self.ink_rgb[2].to_bits().hash(state);
        self.width.to_bits().hash(state);
        self.hardness.to_bits().hash(state);
        self.start_opacity.to_bits().hash(state);
        self.mid_opacity.to_bits().hash(state);
        self.mid_position.to_bits().hash(state);
        self.end_opacity.to_bits().hash(state);
    }

    /// Opacity profile `o(t)` for a dash-local parameter `t in [0,1]`.
    #[must_use]
    pub fn profile_opacity(&self, t: f64) -> f64 {
        let s = self.start_opacity;
        let q = self.mapped_mid_opacity();
        let e = self.end_opacity;
        let p = self.mid_position;
        if t <= p {
            s + (q - s) * (t / p)
        } else {
            q + (e - q) * ((t - p) / (1.0 - p))
        }
    }
}

// ---------------------------------------------------------------------------
// Frame extents, deterministic PRNG, geometry containers
// ---------------------------------------------------------------------------

fn frame_pixel_count(width: usize, height: usize) -> Result<usize, ContourLightsError> {
    if width > u32::MAX as usize || height > u32::MAX as usize {
        return Err(ContourLightsError::ExtentOverflow);
    }
    let total = (width as u64)
        .checked_mul(height as u64)
        .ok_or(ContourLightsError::ExtentOverflow)?;
    if total > u64::from(u32::MAX) {
        return Err(ContourLightsError::ExtentOverflow);
    }
    usize::try_from(total).map_err(|_| ContourLightsError::ExtentOverflow)
}

/// The SplitMix64 finalizer used for every one-shot deterministic draw.
const fn mix64_once_stateful(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// One independent deterministic draw in `[0,1)` from (seed, ordinal, index, salt).
fn seeded_unit(seed: u32, ordinal: u32, index: u32, salt: u64) -> f64 {
    // Absorb every input through a full mixing step. Packing the fields with
    // bitwise OR made low seed bits collide with the draw index, so ordinal
    // draws with different indices could return identical values.
    let seeded = mix64_once_stateful(u64::from(seed) ^ salt);
    let key = ((u64::from(ordinal) << 32) | u64::from(index)) ^ seeded;
    let mixed = mix64_once_stateful(key);
    (mixed >> 11) as f64 * (1.0 / 9_007_199_254_740_992.0)
}

/// A boundary vertex lies on a straight run when both neighboring edges point
/// the same way. Exact collinearity is tested in integers so zero tolerance
/// never removes a corner because of floating-point noise.
fn is_collinear_vertex(previous: (u32, u32), current: (u32, u32), next: (u32, u32)) -> bool {
    let first = (
        i128::from(current.0) - i128::from(previous.0),
        i128::from(current.1) - i128::from(previous.1),
    );
    let second = (
        i128::from(next.0) - i128::from(current.0),
        i128::from(next.1) - i128::from(current.1),
    );
    first.0 * second.1 == first.1 * second.0 && first.0 * second.0 + first.1 * second.1 >= 0
}

#[derive(Clone, Copy, Debug)]
struct Tip {
    point: DVec2,
    t: f64,
}

/// One arclength parameterized polyline: closed boundary loop or flattened mask path.
#[derive(Debug)]
struct Contour {
    points: Vec<DVec2>,
    /// Cumulative arclength at each vertex; `prefix[0] == 0`.
    prefix: Vec<f64>,
    length: f64,
    closed: bool,
    /// Canonical sorted index (image) or enabled-mask author index (mask).
    ordinal: usize,
}

fn make_contour(
    points: Vec<DVec2>,
    closed: bool,
    ordinal: usize,
) -> Result<Contour, ContourLightsError> {
    let n = points.len();
    let mut prefix: Vec<f64> = Vec::new();
    prefix.try_reserve_exact(n).map_err(|_| ContourLightsError::AllocationFailed {
        resource: "contour arclength prefix",
    })?;
    if n > 0 {
        prefix.push(0.0);
    }
    let mut accumulated = 0.0_f64;
    for index in 1..n {
        accumulated += points[index].distance(points[index - 1]);
        prefix.push(accumulated);
    }
    let length = if closed && n > 1 {
        accumulated + points[n - 1].distance(points[0])
    } else {
        accumulated
    };
    Ok(Contour { points, prefix, length, closed, ordinal })
}

impl Contour {
    fn point_at(&self, arclength: f64) -> DVec2 {
        let n = self.points.len();
        if n == 0 {
            return DVec2::ZERO;
        }
        if n == 1 {
            return self.points[0];
        }
        let s = if self.closed {
            let mut r = arclength.rem_euclid(self.length);
            if r == self.length {
                r = 0.0;
            }
            r
        } else {
            arclength.clamp(0.0, self.length)
        };
        let index = match self.prefix.partition_point(|&p| p <= s) {
            0 => 0,
            i => i - 1,
        };
        if index >= n - 1 {
            if self.closed {
                let last = self.prefix[n - 1];
                let span = self.length - last;
                let u = if span > 0.0 {
                    ((s - last) / span).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                return self.points[n - 1].lerp(self.points[0], u);
            }
            return self.points[n - 1];
        }
        let span = self.prefix[index + 1] - self.prefix[index];
        let u = if span > 0.0 {
            ((s - self.prefix[index]) / span).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.points[index].lerp(self.points[index + 1], u)
    }
}

// ---------------------------------------------------------------------------
// Image-mode scalar field, threshold and boundary tracing
// ---------------------------------------------------------------------------

/// Compute the chosen scalar channel, in f64, from one straight RGBA sample.
fn scalar_channel(sample: [f32; 4], channel: ContourLightsChannel) -> f64 {
    let r = f64::from(sample[0]);
    let g = f64::from(sample[1]);
    let b = f64::from(sample[2]);
    let a = f64::from(sample[3]);
    match channel {
        ContourLightsChannel::Luminance => 0.2126 * r + 0.7152 * g + 0.0722 * b,
        ContourLightsChannel::Red => r,
        ContourLightsChannel::Green => g,
        ContourLightsChannel::Blue => b,
        ContourLightsChannel::Alpha => a,
        ContourLightsChannel::MaxRgb => r.max(g).max(b),
        ContourLightsChannel::MinRgb => r.min(g).min(b),
        ContourLightsChannel::MeanRgb => (r + g + b) / 3.0,
        ContourLightsChannel::Saturation => {
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            if max > 0.0 {
                (max - min) / max
            } else {
                0.0
            }
        }
    }
}

/// Validate that every channel of a row-major RGBA frame is finite.
fn validate_frame_finite<E>(
    frame: &[[f32; 4]],
    strided_tick: &mut usize,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), ContourLightsControlledError<E>> {
    for pixel in frame {
        *strided_tick += 1;
        if *strided_tick >= CONTOUR_LIGHTS_SCALAR_CHECKPOINT_STRIDE {
            *strided_tick = 0;
            checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
        }
        if !pixel.iter().all(|value| value.is_finite()) {
            return Err(ContourLightsError::NonFiniteInput.into());
        }
    }
    Ok(())
}

/// Gather the scalar field from `analysis`, apply pre-blur, inversion, threshold.
fn build_high_field<E>(
    analysis: &[[f32; 4]],
    width: usize,
    height: usize,
    grade: &ContourLightsGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<bool>, ContourLightsControlledError<E>> {
    let total = width * height;
    let mut field: Vec<f64> = Vec::new();
    field
        .try_reserve_exact(total)
        .map_err(|_| ContourLightsError::AllocationFailed { resource: "scalar field" })?;
    for chunk in analysis.chunks(CONTOUR_LIGHTS_SCALAR_CHECKPOINT_STRIDE) {
        checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
        field.extend(chunk.iter().map(|pixel| scalar_channel(*pixel, grade.channel())));
    }

    let sigma = grade.preblur();
    if sigma > 0.0 {
        let radius = (3.0 * sigma).ceil() as usize;
        let support = 2 * radius + 1;
        let mut weights: Vec<f64> = Vec::new();
        weights
            .try_reserve_exact(support)
            .map_err(|_| ContourLightsError::AllocationFailed { resource: "pre-blur weights" })?;
        let mut sum = 0.0_f64;
        for offset in 0..support {
            let d = offset as f64 - radius as f64;
            let weight = (-(d * d) / (2.0 * sigma * sigma)).exp();
            sum += weight;
            weights.push(weight);
        }
        for weight in &mut weights {
            *weight /= sum;
        }
        let mut temporary: Vec<f64> = Vec::new();
        temporary
            .try_reserve_exact(total)
            .map_err(|_| ContourLightsError::AllocationFailed { resource: "pre-blur temporary" })?;
        temporary.resize(total, 0.0);
        // Horizontal pass: one checkpoint per output row.
        for y in 0..height {
            let row = y * width;
            for x in 0..width {
                let mut accumulated = 0.0_f64;
                for (offset, weight) in weights.iter().enumerate() {
                    let sample_x = (x as isize + offset as isize - radius as isize)
                        .clamp(0, width as isize - 1) as usize;
                    accumulated += weight * field[row + sample_x];
                }
                temporary[row + x] = accumulated;
            }
            checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
        }
        // Vertical pass: one checkpoint per output row.
        for y in 0..height {
            for x in 0..width {
                let mut accumulated = 0.0_f64;
                for (offset, weight) in weights.iter().enumerate() {
                    let sample_y = (y as isize + offset as isize - radius as isize)
                        .clamp(0, height as isize - 1) as usize;
                    accumulated += weight * temporary[sample_y * width + x];
                }
                field[y * width + x] = accumulated;
            }
            checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
        }
    }

    let threshold = grade.threshold() / 255.0;
    let invert = grade.invert_input();
    let mut high: Vec<bool> = Vec::new();
    high.try_reserve_exact(total)
        .map_err(|_| ContourLightsError::AllocationFailed { resource: "threshold mask" })?;
    for (index, &sample) in field.iter().enumerate() {
        if index % CONTOUR_LIGHTS_SCALAR_CHECKPOINT_STRIDE == 0 {
            checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
        }
        let mut value = sample;
        if invert {
            value = 1.0 - value;
        }
        high.push(value >= threshold);
    }
    Ok(high)
}

/// True when the high pixel at `(x,y)` participates in the outgoing edge `dir`
/// at vertex `(vx,vy)` where dirs are 0=E, 1=S, 2=W, 3=N in y-down coordinates.
fn outgoing_mask(high: &[bool], width: usize, height: usize, vx: usize, vy: usize) -> u8 {
    let x = vx as isize;
    let y = vy as isize;
    let is_high = |px: isize, py: isize| -> bool {
        px >= 0
            && py >= 0
            && (px as usize) < width
            && (py as usize) < height
            && high[py as usize * width + px as usize]
    };
    let mut mask = 0u8;
    // E: top edge of the SE pixel.
    if is_high(x, y) && !is_high(x, y - 1) {
        mask |= 1 << 0;
    }
    // S: right edge of the SW pixel.
    if is_high(x - 1, y) && !is_high(x, y) {
        mask |= 1 << 1;
    }
    // W: bottom edge of the NW pixel.
    if is_high(x - 1, y - 1) && !is_high(x - 1, y) {
        mask |= 1 << 2;
    }
    // N: left edge of the NE pixel.
    if is_high(x, y - 1) && !is_high(x - 1, y - 1) {
        mask |= 1 << 3;
    }
    mask
}

/// Distance from `p` to the closed segment `a..=b` (clamped projection).
fn point_segment_distance(p: DVec2, a: DVec2, b: DVec2) -> f64 {
    let ab = b - a;
    let length_squared = ab.length_squared();
    let t = if length_squared > 0.0 {
        ((p - a).dot(ab) / length_squared).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p - (a + ab * t)).length()
}

fn vertex_dvec(vertex: (u32, u32)) -> DVec2 {
    DVec2::new(f64::from(vertex.0), f64::from(vertex.1))
}

/// Rotates a loop so its first element is the lexicographically smallest `(y,x)` vertex.
fn rotate_to_lexicographic_min(vertices: &mut [(u32, u32)]) {
    let mut best: Option<usize> = None;
    for (index, vertex) in vertices.iter().enumerate() {
        match best {
            None => best = Some(index),
            Some(current) if *vertex < vertices[current] => best = Some(index),
            _ => {}
        }
    }
    if let Some(position) = best {
        vertices.rotate_left(position);
    }
}

fn at_least_three_distinct(vertices: &[(u32, u32)]) -> bool {
    let mut seen: Vec<(u32, u32)> = Vec::new();
    for vertex in vertices {
        if !seen.contains(vertex) {
            seen.push(*vertex);
            if seen.len() >= 3 {
                return true;
            }
        }
    }
    false
}

fn dedup_consecutive(vertices: &mut Vec<(u32, u32)>) {
    vertices.dedup();
}

/// Iterative RDP over one index chain; marks kept indices in `keep`.
fn rdp_chain<E>(
    chain: &[(u32, u32)],
    tolerance: f64,
    keep: &mut [bool],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), ContourLightsControlledError<E>> {
    let n = chain.len();
    if n < 2 || keep.len() != n {
        return Ok(());
    }
    keep[0] = true;
    keep[n - 1] = true;
    let mut stack: Vec<(usize, usize)> = Vec::new();
    if n > 2 {
        stack
            .try_reserve_exact(1)
            .map_err(|_| ContourLightsError::AllocationFailed { resource: "RDP stack" })?;
        stack.push((0, n - 1));
    }
    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 {
            continue;
        }
        let a = vertex_dvec(chain[start]);
        let b = vertex_dvec(chain[end]);
        let mut max_distance = -1.0_f64;
        let mut max_index = start + 1;
        for (offset, &vertex) in chain[(start + 1)..end].iter().enumerate() {
            let index = start + 1 + offset;
            let distance = point_segment_distance(vertex_dvec(vertex), a, b);
            if distance > max_distance {
                max_distance = distance;
                max_index = index;
            }
        }
        if max_distance > tolerance {
            keep[max_index] = true;
            checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
            stack
                .try_reserve(2)
                .map_err(|_| ContourLightsError::AllocationFailed { resource: "RDP stack" })?;
            // Process the left chain before the right chain in a deterministic order.
            stack.push((max_index, end));
            stack.push((start, max_index));
        }
    }
    Ok(())
}

/// Closed-loop simplification for one traced boundary loop.
fn simplify_loop<E>(
    vertices: &[(u32, u32)],
    tolerance: f64,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Option<Vec<(u32, u32)>>, ContourLightsControlledError<E>> {
    let n = vertices.len();
    if n < 3 {
        return Ok(None);
    }
    let allocate = |resource: &'static str| ContourLightsError::AllocationFailed { resource };
    if tolerance == 0.0 {
        let mut simplified: Vec<(u32, u32)> = Vec::new();
        simplified.try_reserve_exact(n).map_err(|_| allocate("simplified loop"))?;
        // Tracing visits every unit boundary edge. Collapse maximal straight
        // runs without changing the region's geometry or traversal direction.
        for &vertex in vertices {
            while simplified.len() >= 2
                && is_collinear_vertex(
                    simplified[simplified.len() - 2],
                    simplified[simplified.len() - 1],
                    vertex,
                )
            {
                simplified.pop();
            }
            simplified.push(vertex);
        }
        // Close the cyclic seam: the first and last runs may also be straight.
        loop {
            let before = simplified.len();
            while simplified.len() >= 3
                && is_collinear_vertex(
                    simplified[simplified.len() - 2],
                    simplified[simplified.len() - 1],
                    simplified[0],
                )
            {
                simplified.pop();
            }
            while simplified.len() >= 3
                && is_collinear_vertex(
                    simplified[simplified.len() - 1],
                    simplified[0],
                    simplified[1],
                )
            {
                simplified.remove(0);
            }
            if simplified.len() == before {
                break;
            }
        }
        dedup_consecutive(&mut simplified);
        if simplified.len() >= 2 && simplified.first() == simplified.last() {
            simplified.pop();
        }
        if !at_least_three_distinct(&simplified) {
            return Ok(None);
        }
        rotate_to_lexicographic_min(&mut simplified);
        return Ok(Some(simplified));
    }

    // Rotate to the canonical anchor: the lexicographically smallest vertex.
    let anchor_index = {
        let mut best = 0usize;
        for index in 1..n {
            if vertices[index] < vertices[best] {
                best = index;
            }
        }
        best
    };
    let mut rotated: Vec<(u32, u32)> = Vec::new();
    rotated.try_reserve_exact(n).map_err(|_| allocate("rotated loop"))?;
    rotated.extend(vertices[anchor_index..].iter().copied());
    rotated.extend(vertices[..anchor_index].iter().copied());

    // Split vertex: farthest (squared) from the anchor; ties keep the lowest index.
    let anchor = vertex_dvec(rotated[0]);
    let mut split_index = 1usize;
    let mut best_distance = -1.0_f64;
    for (offset, &vertex) in rotated[1..].iter().enumerate() {
        let index = offset + 1;
        let distance = (vertex_dvec(vertex) - anchor).length_squared();
        if distance > best_distance {
            best_distance = distance;
            split_index = index;
        }
    }
    if split_index == 0 {
        return Ok(None);
    }
    let mut chain_a: Vec<(u32, u32)> = Vec::new();
    chain_a.try_reserve_exact(split_index + 1).map_err(|_| allocate("RDP chain"))?;
    chain_a.extend_from_slice(&rotated[..=split_index]);
    let mut chain_b: Vec<(u32, u32)> = Vec::new();
    chain_b
        .try_reserve_exact(n - split_index + 1)
        .map_err(|_| allocate("RDP chain"))?;
    chain_b.extend_from_slice(&rotated[split_index..]);
    chain_b.push(rotated[0]);

    let mut keep_a: Vec<bool> = Vec::new();
    keep_a
        .try_reserve_exact(chain_a.len())
        .map_err(|_| allocate("RDP kept flags"))?;
    keep_a.resize(chain_a.len(), false);
    let mut keep_b: Vec<bool> = Vec::new();
    keep_b
        .try_reserve_exact(chain_b.len())
        .map_err(|_| allocate("RDP kept flags"))?;
    keep_b.resize(chain_b.len(), false);
    rdp_chain(&chain_a, tolerance, &mut keep_a, checkpoint)?;
    rdp_chain(&chain_b, tolerance, &mut keep_b, checkpoint)?;
    checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;

    let mut joined: Vec<(u32, u32)> = Vec::new();
    joined.try_reserve_exact(n).map_err(|_| allocate("simplified loop"))?;
    for (index, &vertex) in chain_a.iter().enumerate() {
        if keep_a[index] {
            joined.push(vertex);
        }
    }
    // Rejoin at `b` and `a` without duplicating them: only chain_b's interior.
    let last_b = chain_b.len() - 1;
    for (index, &vertex) in chain_b.iter().enumerate() {
        if index != 0 && index != last_b && keep_b[index] {
            joined.push(vertex);
        }
    }
    dedup_consecutive(&mut joined);
    if joined.len() >= 2 && joined.first() == joined.last() {
        joined.pop();
    }
    if !at_least_three_distinct(&joined) {
        return Ok(None);
    }
    rotate_to_lexicographic_min(&mut joined);
    Ok(Some(joined))
}

/// Trace every boundary edge once in deterministic generation order, simplify
/// each loop, drop collapsed loops and return canonical sorted contours.
fn trace_image_contours<E>(
    high: &[bool],
    width: usize,
    height: usize,
    tolerance: f64,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<Contour>, ContourLightsControlledError<E>> {
    let vertex_width = width + 1;
    let vertex_height = height + 1;
    let visited_len_u64 = (vertex_width as u64)
        .checked_mul(vertex_height as u64)
        .and_then(|value| value.checked_mul(4))
        .ok_or(ContourLightsError::ExtentOverflow)?;
    let visited_len =
        usize::try_from(visited_len_u64).map_err(|_| ContourLightsError::ExtentOverflow)?;
    let mut visited: Vec<bool> = Vec::new();
    visited
        .try_reserve_exact(visited_len)
        .map_err(|_| ContourLightsError::AllocationFailed { resource: "boundary edge visits" })?;
    visited.resize(visited_len, false);

    let mut loops: Vec<Vec<(u32, u32)>> = Vec::new();
    let mut edge_ticks = 0usize;
    for y in 0..height {
        for x in 0..width {
            if !high[y * width + x] {
                continue;
            }
            let x32 = x as u32;
            let y32 = y as u32;
            // (start vertex, direction, boundary condition) in top, right, bottom, left order.
            let top_boundary = y == 0 || !high[(y - 1) * width + x];
            let right_boundary = x + 1 == width || !high[y * width + x + 1];
            let bottom_boundary = y + 1 == height || !high[(y + 1) * width + x];
            let left_boundary = x == 0 || !high[y * width + x - 1];
            let candidates: [(u32, u32, u32, bool); 4] = [
                (x32, y32, 0, top_boundary),
                (x32 + 1, y32, 1, right_boundary),
                (x32 + 1, y32 + 1, 2, bottom_boundary),
                (x32, y32 + 1, 3, left_boundary),
            ];
            for &(start_x, start_y, start_dir, is_boundary) in &candidates {
                if !is_boundary {
                    continue;
                }
                let start_index =
                    (start_y as usize * vertex_width + start_x as usize) * 4 + start_dir as usize;
                if visited[start_index] {
                    continue;
                }
                let mut loop_vertices: Vec<(u32, u32)> = Vec::new();
                let mut vx = start_x;
                let mut vy = start_y;
                let mut dir = start_dir;
                loop {
                    let index = (vy as usize * vertex_width + vx as usize) * 4 + dir as usize;
                    if visited[index] {
                        return Err(ContourLightsError::InvalidBoundary.into());
                    }
                    visited[index] = true;
                    loop_vertices.push((vx, vy));
                    edge_ticks += 1;
                    if edge_ticks >= CONTOUR_LIGHTS_SCALAR_CHECKPOINT_STRIDE {
                        edge_ticks = 0;
                        checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
                    }
                    if loop_vertices.len() > visited_len {
                        return Err(ContourLightsError::InvalidBoundary.into());
                    }
                    match dir {
                        0 => vx += 1,
                        1 => vy += 1,
                        2 => vx -= 1,
                        3 => vy -= 1,
                        _ => unreachable!(),
                    }
                    let mask = outgoing_mask(high, width, height, vx as usize, vy as usize);
                    // Sharpest right turn first, then straight, then left.
                    let mut next = u32::MAX;
                    for candidate in [(dir + 1) % 4, dir, (dir + 3) % 4] {
                        if mask & (1 << candidate) != 0 {
                            next = candidate;
                            break;
                        }
                    }
                    if next == u32::MAX {
                        return Err(ContourLightsError::InvalidBoundary.into());
                    }
                    dir = next;
                    if vx == start_x && vy == start_y && dir == start_dir {
                        break;
                    }
                }
                if let Some(simplified) = simplify_loop(&loop_vertices, tolerance, checkpoint)?
                    && simplified.len() >= 3
                {
                    loops.push(simplified);
                }
            }
        }
    }
    // The stored vertex tuples determine lexicographic order, after rotation.
    loops.sort();
    let mut contours: Vec<Contour> = Vec::new();
    contours
        .try_reserve_exact(loops.len())
        .map_err(|_| ContourLightsError::AllocationFailed { resource: "contour list" })?;
    for (ordinal, loop_vertices) in loops.into_iter().enumerate() {
        let mut points: Vec<DVec2> = Vec::new();
        points
            .try_reserve_exact(loop_vertices.len())
            .map_err(|_| ContourLightsError::AllocationFailed { resource: "contour points" })?;
        for vertex in loop_vertices {
            points.push(vertex_dvec(vertex));
        }
        let contour = make_contour(points, true, ordinal)?;
        if contour.length > 0.0 {
            contours.push(contour);
        }
    }
    Ok(contours)
}

// ---------------------------------------------------------------------------
// Mask-mode flattening reuse
// ---------------------------------------------------------------------------

fn map_flatten_error<E>(
    error: ControlledMaskPathStrokeError<E>,
) -> ContourLightsControlledError<E> {
    match error {
        ControlledMaskPathStrokeError::Layout(error) => {
            let mapped = match error {
                MaskPathStrokeError::BudgetExceeded { resource, limit } => {
                    ContourLightsError::BudgetExceeded { resource, limit }
                }
                MaskPathStrokeError::AllocationFailed { resource } => {
                    ContourLightsError::AllocationFailed { resource }
                }
                other => ContourLightsError::InvalidMaskGeometry(other),
            };
            ContourLightsControlledError::ContourLights(mapped)
        }
        ControlledMaskPathStrokeError::Checkpoint(error) => {
            ContourLightsControlledError::Checkpoint(error)
        }
    }
}

fn flatten_mask_path<E>(
    shape: &MaskShape,
    extent: DVec2,
    ordinal: usize,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Contour, ContourLightsControlledError<E>> {
    use crate::mask_path_stroke::{flatten_shape, Vertex, Work};
    checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
    let mut vertices: Vec<Vertex> = Vec::new();
    let mut work = Work::new(checkpoint);
    let flat = flatten_shape(shape, extent, &mut vertices, &mut work).map_err(map_flatten_error)?;
    work.check().map_err(map_flatten_error)?;
    let _ = flat.start;
    let mut points: Vec<DVec2> = Vec::new();
    points
        .try_reserve_exact(vertices.len())
        .map_err(|_| ContourLightsError::AllocationFailed { resource: "mask contour points" })?;
    for vertex in &vertices {
        points.push(vertex.point);
    }
    if flat.closed && points.len() >= 2 && points.first() == points.last() {
        points.pop();
    }
    let contour = make_contour(points, flat.closed, ordinal)?;
    Ok(contour)
}

/// Flatten enabled mask shapes in author order using the existing Mask Path
/// Stroke flattener (shape geometry only, no mask rasterization semantics).
fn flatten_mask_contours<E>(
    masks: &[MaskShape],
    width: usize,
    height: usize,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<Contour>, ContourLightsControlledError<E>> {
    let extent = DVec2::new(width as f64, height as f64);
    let mut contours: Vec<Contour> = Vec::new();
    contours
        .try_reserve_exact(masks.len())
        .map_err(|_| ContourLightsError::AllocationFailed { resource: "contour list" })?;
    for (ordinal, shape) in masks.iter().enumerate() {
        let contour = flatten_mask_path(shape, extent, ordinal, checkpoint)?;
        contours.push(contour);
    }
    Ok(contours)
}

// ---------------------------------------------------------------------------
// Grading helpers, dash materialization and rasterization
// ---------------------------------------------------------------------------

fn contour_point_count_bounds(points: &[Tip], support: f64) -> Option<(f64, f64, f64, f64)> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for tip in points {
        if !tip.point.is_finite() {
            return None;
        }
        min_x = min_x.min(tip.point.x - support);
        max_x = max_x.max(tip.point.x + support);
        min_y = min_y.min(tip.point.y - support);
        max_y = max_y.max(tip.point.y + support);
    }
    Some((min_x, max_x, min_y, max_y))
}

fn candidate_bounds(min: f64, max: f64, extent: usize) -> Option<(usize, usize)> {
    // Pixel center i+0.5 in [min, max]  <=>  i in [min-0.5, max-0.5].
    let low = (min - 0.5).ceil();
    let high = (max - 0.5).floor();
    if !(low.is_finite() && high.is_finite()) {
        return None;
    }
    let last = (extent - 1) as f64;
    if high < 0.0 || low > last || low > high {
        return None;
    }
    let low_index = low.max(0.0) as usize;
    let high_index = high.min(last) as usize;
    if low_index > high_index {
        None
    } else {
        Some((low_index, high_index))
    }
}

fn composite_pixel(
    destination: &mut [f32; 4],
    ink: [f64; 3],
    alpha: f64,
    blend: ContourLightsBlend,
) {
    let behind = f64::from(destination[3]);
    let premultiplied_behind = behind * (1.0 - alpha);
    let out_alpha = alpha + premultiplied_behind;
    if out_alpha.is_nan() || out_alpha <= 0.0 {
        return;
    }
    let mut rgb = [0.0_f64; 3];
    for channel in 0..3 {
        let d = f64::from(destination[channel]);
        let s = ink[channel];
        let blended = match blend {
            ContourLightsBlend::Normal => s,
            ContourLightsBlend::Add => d + s,
            ContourLightsBlend::Screen => d + s - d * s,
            ContourLightsBlend::Overlay => {
                if d <= 0.5 {
                    2.0 * d * s
                } else {
                    1.0 - 2.0 * (1.0 - d) * (1.0 - s)
                }
            }
        };
        rgb[channel] = (blended * alpha + d * premultiplied_behind) / out_alpha;
    }
    destination[0] = rgb[0] as f32;
    destination[1] = rgb[1] as f32;
    destination[2] = rgb[2] as f32;
    destination[3] = out_alpha.clamp(0.0, 1.0) as f32;
}

#[allow(clippy::too_many_arguments)]
fn append_piece<E>(
    tips: &mut Vec<Tip>,
    contour: &Contour,
    lo: f64,
    hi: f64,
    t_origin: f64,
    dash_length: f64,
    vertices_tick: &mut usize,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), ContourLightsControlledError<E>> {
    if hi <= lo {
        return Ok(());
    }
    let allocate = |resource: &'static str| ContourLightsError::AllocationFailed { resource };
    let prefix = &contour.prefix;
    let start_index = prefix.partition_point(|&p| p <= lo);
    let end_index = prefix.partition_point(|&p| p < hi);
    if tips.len() == tips.capacity() {
        tips.try_reserve(64).map_err(|_| allocate("dash polyline"))?;
    }
    tips.push(Tip {
        point: contour.point_at(lo),
        t: (lo - t_origin) / dash_length,
    });
    for (&prefix, &point) in prefix.iter().zip(&contour.points).take(end_index).skip(start_index) {
        if tips.len() == tips.capacity() {
            tips.try_reserve(64).map_err(|_| allocate("dash polyline"))?;
        }
        tips.push(Tip { point, t: (prefix - t_origin) / dash_length });
        *vertices_tick += 1;
        if *vertices_tick >= CONTOUR_LIGHTS_SCALAR_CHECKPOINT_STRIDE {
            *vertices_tick = 0;
            checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
        }
    }
    if tips.len() == tips.capacity() {
        tips.try_reserve(4).map_err(|_| allocate("dash polyline"))?;
    }
    tips.push(Tip {
        point: contour.point_at(hi),
        t: (hi - t_origin) / dash_length,
    });
    Ok(())
}

/// Materialize dash geometry once for either the scalar rasterizer or
/// the device layout. The visitor only borrows a single polyline at a time.
fn visit_dashes<E, F>(
    contour: &Contour,
    grade: &ContourLightsGrade,
    checkpoint: &mut F,
    mut visit: impl FnMut(&[Tip], &mut F) -> Result<(), ContourLightsControlledError<E>>,
) -> Result<(), ContourLightsControlledError<E>>
where
    F: FnMut() -> Result<(), E>,
{
    let total_arc = contour.length;
    if total_arc.is_nan() || total_arc <= 0.0 {
        return Ok(());
    }
    let authored_segments = grade.segments() as usize;
    let width_f64 = grade.width();
    let mut effective_segments = authored_segments;
    if total_arc / (authored_segments as f64) < width_f64 {
        if grade.if_shorter_contour() == ContourLightsShortRule::Skip {
            return Ok(());
        }
        // N_eff = max(1, floor(S / width)); the formula is guaranteed < N
        // for a short contour and never silently clamps authored controls.
        effective_segments = ((total_arc / width_f64).floor() as usize).max(1);
    }

    let mut weights: Vec<f64> = Vec::new();
    weights
        .try_reserve_exact(effective_segments)
        .map_err(|_| ContourLightsError::AllocationFailed { resource: "slot weights" })?;
    if grade.segment_distribution() == ContourLightsDistribution::Even {
        let each = total_arc / effective_segments as f64;
        for _ in 0..effective_segments {
            weights.push(each);
        }
    } else {
        let mut sum = 0.0_f64;
        for index in 0..effective_segments {
            let u = seeded_unit(
                grade.random_seed(),
                contour.ordinal as u32,
                index as u32,
                CONTOUR_LIGHTS_SLOT_SALT,
            );
            let g = 1.0 + u;
            sum += g;
            weights.push(g);
        }
        for weight in &mut weights {
            *weight = total_arc * *weight / sum;
        }
    }

    let phase = grade.path().rem_euclid(1.0);
    let length_fraction = grade.length();
    let random_phase = grade.random_phase();
    let mean_slot = total_arc / effective_segments as f64;
    let rotation = grade.rotation().rem_euclid(360.0);
    let radians = rotation.to_radians();
    let (sin_theta, cos_theta) = radians.sin_cos();
    let mut cumulative = 0.0_f64;
    let mut vertices_tick = 0usize;
    let mut tips: Vec<Tip> = Vec::new();

    for (index, &slot_weight) in weights.iter().enumerate() {
        checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
        let dash_length = length_fraction * slot_weight;
        let slot_origin = cumulative;
        cumulative += slot_weight;
        if dash_length.is_nan() || dash_length <= 0.0 {
            continue;
        }
        // Draw v_i independently of u_i; a zero phase needs no draw and gives
        // jitter exactly zero by construction.
        let v = if random_phase > 0.0 {
            seeded_unit(
                grade.random_seed(),
                contour.ordinal as u32,
                index as u32,
                CONTOUR_LIGHTS_PHASE_SALT,
            )
        } else {
            0.5
        };
        let jitter = (v - 0.5) * random_phase * mean_slot;
        let interval_start =
            slot_origin + (slot_weight - dash_length) * 0.5 + jitter + phase * total_arc;

        tips.clear();
        let visible_start: f64;
        let visible_length: f64;
        if contour.closed {
            let start = interval_start.rem_euclid(total_arc);
            if dash_length >= total_arc {
                // Whole ring exactly once, starting at `start`.
                visible_start = start;
                visible_length = total_arc;
                if start > 0.0 {
                    append_piece(
                        &mut tips,
                        contour,
                        start,
                        total_arc,
                        start,
                        dash_length,
                        &mut vertices_tick,
                        checkpoint,
                    )?;
                    append_piece(
                        &mut tips,
                        contour,
                        0.0,
                        start,
                        start - total_arc,
                        dash_length,
                        &mut vertices_tick,
                        checkpoint,
                    )?;
                } else {
                    append_piece(
                        &mut tips,
                        contour,
                        0.0,
                        total_arc,
                        0.0,
                        dash_length,
                        &mut vertices_tick,
                        checkpoint,
                    )?;
                }
            } else {
                visible_start = start;
                visible_length = dash_length;
                let end = start + dash_length;
                if end <= total_arc {
                    append_piece(
                        &mut tips,
                        contour,
                        start,
                        end,
                        start,
                        dash_length,
                        &mut vertices_tick,
                        checkpoint,
                    )?;
                } else {
                    append_piece(
                        &mut tips,
                        contour,
                        start,
                        total_arc,
                        start,
                        dash_length,
                        &mut vertices_tick,
                        checkpoint,
                    )?;
                    append_piece(
                        &mut tips,
                        contour,
                        0.0,
                        end - total_arc,
                        start - total_arc,
                        dash_length,
                        &mut vertices_tick,
                        checkpoint,
                    )?;
                }
            }
        } else {
            // Open mask path: intersect [a, a+L) with [0,S]; never bridge ends.
            let lo = interval_start.max(0.0);
            let hi = (interval_start + dash_length).min(total_arc);
            if hi.is_nan() || hi <= lo {
                continue;
            }
            visible_start = lo;
            visible_length = hi - lo;
            append_piece(
                &mut tips,
                contour,
                lo,
                hi,
                interval_start,
                dash_length,
                &mut vertices_tick,
                checkpoint,
            )?;
        }
        if tips.len() < 2 {
            continue;
        }
        // Rotation center: arclength midpoint of the visible drawn interval.
        let midpoint_arclength = if contour.closed {
            (visible_start + visible_length * 0.5).rem_euclid(total_arc)
        } else {
            visible_start + visible_length * 0.5
        };
        let midpoint = contour.point_at(midpoint_arclength);

        if rotation != 0.0 {
            for tip in &mut tips {
                let delta = tip.point - midpoint;
                tip.point = midpoint
                    + DVec2::new(
                        delta.x * cos_theta - delta.y * sin_theta,
                        delta.x * sin_theta + delta.y * cos_theta,
                    );
            }
        }
        visit(&tips, checkpoint)?;
    }
    // Once per contour after trace/simplify/schedule/raster.
    checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
    Ok(())
}

/// Schedule and rasterize one selected contour into `output`.
fn paint_contour<E>(
    output: &mut [[f32; 4]],
    width: usize,
    height: usize,
    contour: &Contour,
    grade: &ContourLightsGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), ContourLightsControlledError<E>> {
    let width_f64 = grade.width();
    let support = width_f64 * 0.5 + 0.5;
    let ink = grade.ink_rgb();
    let blend = grade.blend_mode();
    let mut candidate_tick = 0usize;
    visit_dashes(contour, grade, checkpoint, |tips, checkpoint| {
        let Some((min_x, max_x, min_y, max_y)) = contour_point_count_bounds(tips, support) else {
            return Err(ContourLightsError::NonFiniteInput.into());
        };
        let Some((low_x, high_x)) = candidate_bounds(min_x, max_x, width) else {
            return Ok(());
        };
        let Some((low_y, high_y)) = candidate_bounds(min_y, max_y, height) else {
            return Ok(());
        };
        let radius = width_f64 * 0.5;
        let hardness = grade.hardness();
        let coverage_span = radius * (1.0 - hardness) + 0.5;
        for pixel_y in low_y..=high_y {
            let center_y = pixel_y as f64 + 0.5;
            for pixel_x in low_x..=high_x {
                candidate_tick += 1;
                if candidate_tick >= CONTOUR_LIGHTS_DASH_CANDIDATE_CHECKPOINT_STRIDE {
                    candidate_tick = 0;
                    checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
                }
                let p = DVec2::new(pixel_x as f64 + 0.5, center_y);
                let mut best_distance_squared = f64::INFINITY;
                let mut best_t = 0.0_f64;
                for pair in tips.windows(2) {
                    let a = pair[0];
                    let b = pair[1];
                    let ab = b.point - a.point;
                    let length_squared = ab.length_squared();
                    let u = if length_squared > 0.0 {
                        ((p - a.point).dot(ab) / length_squared).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let projected = a.point + ab * u;
                    let distance_squared = (p - projected).length_squared();
                    let candidate_t = a.t + (b.t - a.t) * u;
                    if distance_squared < best_distance_squared
                        || (distance_squared == best_distance_squared && candidate_t < best_t)
                    {
                        best_distance_squared = distance_squared;
                        best_t = candidate_t;
                    }
                }
                let distance = best_distance_squared.sqrt();
                let coverage = ((radius + 0.5 - distance) / coverage_span).clamp(0.0, 1.0);
                if coverage <= 0.0 {
                    continue;
                }
                let opacity = grade.profile_opacity(best_t);
                let alpha = (coverage * opacity).clamp(0.0, 1.0);
                if alpha <= 0.0 {
                    continue;
                }
                composite_pixel(&mut output[pixel_y * width + pixel_x], ink, alpha, blend);
            }
        }
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Top-level kernels
// ---------------------------------------------------------------------------

/// Full-frame, non-cancellable-by-itself kernel entry: writes a complete fresh
/// output frame; `input` is never modified. `output` may alias no input.
/// The optional auxiliary is a full-primary-size straight RGBA frame already
/// mapped by the graph (only when `stroke=1` and `input_layer` is bound).
/// Returns `false` only for a valid empty extent; every non-empty valid call
/// returns `true` (a fresh output buffer was produced).
#[allow(clippy::too_many_arguments)]
pub fn apply_contour_lights_f32_controlled<E>(
    output: &mut [[f32; 4]],
    input: &[[f32; 4]],
    width: usize,
    height: usize,
    auxiliary: Option<&[[f32; 4]]>,
    grade: &ContourLightsGrade,
    masks: &[MaskShape],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, ContourLightsControlledError<E>> {
    if width == 0 || height == 0 {
        return Ok(false);
    }
    let total = frame_pixel_count(width, height)?;
    if input.len() != total || output.len() != total {
        return Err(ContourLightsError::InvalidPixelBuffer.into());
    }
    checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
    let mut tick = 0usize;
    validate_frame_finite(input, &mut tick, checkpoint)?;
    if let Some(aux) = auxiliary
        && aux.len() != total
    {
        return Err(ContourLightsError::InvalidPixelBuffer.into());
    }
    output.copy_from_slice(input);
    if grade.is_identity() {
        return Ok(true);
    }

    let contours = match grade.stroke() {
        ContourLightsStrokeSource::ImageContours => {
            let bound = grade.input_layer() != VisualSourceReference::Unbound;
            let analysis: &[[f32; 4]] = if bound {
                let aux = auxiliary.ok_or(ContourLightsError::MissingAuxiliary)?;
                let mut aux_tick = 0usize;
                validate_frame_finite(aux, &mut aux_tick, checkpoint)?;
                aux
            } else {
                input
            };
            let high = build_high_field(analysis, width, height, grade, checkpoint)?;
            trace_image_contours(&high, width, height, grade.tolerance(), checkpoint)?
        }
        ContourLightsStrokeSource::MaskPaths => {
            flatten_mask_contours(masks, width, height, checkpoint)?
        }
    };
    if contours.is_empty() {
        return Ok(true);
    }
    match grade.render() {
        ContourLightsRender::Selected => {
            let selected = (grade.selected_contour() - 1) as usize;
            if let Some(contour) = contours.get(selected) {
                paint_contour(output, width, height, contour, grade, checkpoint)?;
            }
        }
        ContourLightsRender::All => {
            for contour in &contours {
                paint_contour(output, width, height, contour, grade, checkpoint)?;
            }
        }
    }
    Ok(true)
}

/// Cancellable in-place adapter for the full-frame CPU dispatcher.
///
/// Input and output are staged so an error or cancellation never publishes a
/// partial frame: the caller's frame is replaced only after the whole pipeline
/// succeeded.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_contour_lights_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    auxiliary: Option<&[[f32; 4]]>,
    grade: &ContourLightsGrade,
    masks: &[MaskShape],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, ContourLightsControlledError<E>> {
    if width == 0 || height == 0 {
        return Ok(false);
    }
    let total = frame_pixel_count(width, height)?;
    if pixels.len() != total {
        return Err(ContourLightsError::InvalidPixelBuffer.into());
    }
    // Keep the caller's immutable source until the staged result succeeds.
    let mut output: Vec<[f32; 4]> = Vec::new();
    output
        .try_reserve_exact(total)
        .map_err(|_| ContourLightsError::AllocationFailed { resource: "output staging" })?;
    output.resize(total, [0.0; 4]);
    let changed = apply_contour_lights_f32_controlled(
        &mut output,
        pixels,
        width,
        height,
        auxiliary,
        grade,
        masks,
        checkpoint,
    )?;
    pixels.copy_from_slice(&output);
    Ok(changed)
}

/// Auxiliary-frame dispatch for image mode: samples the graph-resolved
/// auxiliary raster at primary pixel centers with the authored sampling, then
/// runs the same staged pipeline with the primary frame as the canvas.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_contour_lights_auxiliary_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    raster: AuxiliaryFloatFrame<'_>,
    sampling: AuxiliarySampling,
    grade: &ContourLightsGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, ContourLightsControlledError<E>> {
    if width == 0 || height == 0 {
        return Ok(false);
    }
    let total = frame_pixel_count(width, height)?;
    if pixels.len() != total {
        return Err(ContourLightsError::InvalidPixelBuffer.into());
    }
    checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
    let mut auxiliary: Vec<[f32; 4]> = Vec::new();
    auxiliary
        .try_reserve_exact(total)
        .map_err(|_| ContourLightsError::AllocationFailed {
            resource: "sampled auxiliary frame",
        })?;
    let inverse_width = 1.0_f32 / width as f32;
    let inverse_height = 1.0_f32 / height as f32;
    let extent = raster.frame.extent();
    let (crop_width, crop_height) = match grade.if_layer_size_differs() {
        ContourLightsSizeFit::CenterCrop if !extent.is_empty() => {
            let primary_aspect = width as f32 / height as f32;
            let reference_aspect = extent.width() as f32 / extent.height() as f32;
            (
                (primary_aspect / reference_aspect).min(1.0),
                (reference_aspect / primary_aspect).min(1.0),
            )
        }
        _ => (1.0_f32, 1.0_f32),
    };
    for y in 0..height {
        for x in 0..width {
            let mut uv = [
                (x as f32 + 0.5) * inverse_width,
                (y as f32 + 0.5) * inverse_height,
            ];
            if crop_width < 1.0 || crop_height < 1.0 {
                uv[0] = 0.5 + (uv[0] - 0.5) / crop_width;
                uv[1] = 0.5 + (uv[1] - 0.5) / crop_height;
            }
            auxiliary.push(sample_auxiliary_f32(raster, uv, sampling));
        }
        checkpoint().map_err(ContourLightsControlledError::Checkpoint)?;
    }
    execute_contour_lights_f32_controlled(
        pixels,
        width,
        height,
        Some(&auxiliary),
        grade,
        &[],
        checkpoint,
    )
}

#[cfg(test)]
#[path = "contour_lights_tests.rs"]
mod tests;
