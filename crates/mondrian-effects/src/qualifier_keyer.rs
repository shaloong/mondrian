//! KEY-14 HSL Keyer: additive v2 dialect on `builtin.qualifier`.
//!
//! This module is a clean-room product contract. The workbook, local effects
//! database and public manual supply control names, intent, defaults and some
//! ranges only; every pixel formula below is Mondrian's own arithmetic and is
//! not a claim of DaVinci Resolve pixel parity.
//!
//! # Dialect boundary
//!
//! A stored 19-key Qualifier bag is the frozen legacy dialect and keeps
//! [`crate::PreparedQualifier`], hash tag 14, shape tag 15, the old CPU/GPU
//! kernels and the old pixels. A bag carrying any of the twenty-two KEY-14
//! Stage-A/B keys must be the complete 41-key fresh bag, or the frozen 39-key
//! Stage-A bag whose two absent filter controls read `0.0`. A 40-key bag with
//! only one filter, or any partial, mixed, duplicate, unknown or malformed bag,
//! fails closed. Classification is by stable parameter identity only, never by
//! values or defaults.
//!
//! # Pixel contract (Stage A, CPU Float32, full frame)
//!
//! Input is straight scene-linear working RGBA `[r,g,b,a]`; output is the
//! canonical AlphaMask matte `[0,0,0,matte]`, or the preview carrier
//! `[m,m,m,m]` for `matte_preview` (the following `MattePreview { invert: false }`
//! node expands the carried matte into opaque `[m,m,m,1]`). Pixel centres are
//! `((x+0.5)/W, (y+0.5)/H)`. Eligible pixels
//! have finite RGB and `a > 0`. Ineligible pixels select nothing (`raw = 0`),
//! are forced to working matte `1.0` at the invert step so hidden RGB cannot
//! seed transparency into spatial neighbours, are forced to `1.0` again at the
//! tone step without reading their RGB. Like every AlphaMask producer, this
//! op carries the matte and leaves source coverage to the following Mask:
//! its `MaskOp::Add` applies `clamp(a,0,1)` exactly once, so the final graph
//! alpha is `clamp(a,0,1) * matte` (zero for zero-alpha pixels; a non-finite
//! RGB pixel with positive coverage keeps `clamp(a) * 1` and its RGB is
//! untouched). Matte preview shows the forced `1.0` under neutral bank controls.
//!
//! Stage B adds two bounded clean-room approximations, both disabled at their
//! `0.0` default and both bit-identical to Stage A at zero:
//!
//! - `pre_filter`: before selection, take the arithmetic mean of positive
//!   clamped RGB over the eligible 3x3 neighbours (centre included) and use
//!   `rgb' = mix(original, mean, pre_filter)` for selection only. The original
//!   source RGB remains the tone and post-filter guide and is never rewritten.
//! - `post_filter`: after the tone step and before garbage matte, average the
//!   current matte over eligible 3x3 neighbours (centre included) with joint
//!   bilateral weights `exp(-||rgb_j - rgb_i||^2 / (2 * 0.1^2))` taken from
//!   the original source RGB, then `m = mix(m, m_guided, post_filter)`.
//!
//! Both windows are the in-bounds part of the 3x3 neighbourhood (no repeat
//! edge): a centre pixel has at most nine neighbours and frame edges have
//! fewer. Ineligible pixels never contribute to a mean or a bilateral weight,
//! and an ineligible centre is left at its forced `1.0` matte. All arithmetic
//! is f32 in fixed row-major neighbourhood order. These filters are not a
//! claim of Resolve guided-filter mathematics or hair recovery.
//!
//! Selection is the legacy HSL formula with each disabled axis replaced by
//! `1.0` (all three disabled selects nothing), or the legacy 3D sampled-volume
//! formula, evaluated on `rgb'` when `pre_filter > 0`. Invert is applied
//! **before** finesse: `m = invert ? 1-raw : raw`. Stage-A finesse then runs in
//! this fixed order:
//!
//! 1. clean black: `(m - cb)/(1 - cb)` for `cb > 0`
//! 2. clean white: `m/(1 - cw)` for `cw > 0`
//! 3. black clip: `m * (1 - black_clip/100)` for `black_clip > 0`
//! 4. white clip: `m/(white_clip/100)` for `white_clip < 100`, with
//!    `white_clip == 0` mapping `m > 0` to `1`
//! 5. blur: three-pass fractional box Gaussian approximation, `sigma =
//!    blur_radius/3`, horizontal then vertical per pass, repeat-edge clamped
//! 6. in/out ratio: `clamp(m + 4*r*m*(1-m), 0, 1)`, `r = in_out_ratio/100`
//! 7. morphology: `R = round(morph_radius) * morph_iterations`; square,
//!    diamond or circle structuring element; grow = max, shrink = min,
//!    opening = dilate(erode), closing = erode(dilate); `R == 0` is identity
//! 8. denoise: separable repeat-edge box average of radius `denoise_radius`
//! 9. shadow/midtone/highlight: gain from the original RGB tone weights;
//!    defaults give identity; ineligible pixels are forced to `1.0`
//! 10. post filter: 3x3 joint-bilateral matte refinement using the original
//!     source RGB as guide; `0` is identity
//! 11. garbage matte: rectangle/ellipse gate with normalised centre,
//!     width/height, rotation and smoothstep softness; `none` is identity
//! 12. output as described above.
//!
//! All spatial passes use only the current frame. The pre filter reads the
//! source frame directly and the post filter writes into the existing matte
//! scratch plane, so the kernel still reserves at most two scalar f32 planes
//! (8 bytes/pixel) through checked `try_reserve_exact`; the planner
//! conservatively charges one RGBA-f32 scratch frame (16 bytes/pixel). The
//! kernel is deterministic, stateless and checkpointed at entry, per row band
//! and per 4096-pixel output chunk.

use std::sync::Arc;

use mondrian_core::automation::{QualifierSampleOperation, QualifierSampleSet};
use mondrian_core::effect_data::{EffectNode, EffectType};
use mondrian_core::{TimelineTime, WorkingColorSpace};
use sha2::{Digest, Sha256};

use crate::qualifier::QualifierMode;

/// Maximum authored blur radius in pixels (workbook/manual range `0..=2000`).
pub const MAX_QUALIFIER_KEYER_BLUR_RADIUS: f32 = 2000.0;
/// Maximum authored morph radius in pixels (`0..=8`).
pub const MAX_QUALIFIER_KEYER_MORPH_RADIUS: f32 = 8.0;
/// Maximum authored morph iteration multiplier (`1..=4`).
pub const MAX_QUALIFIER_KEYER_MORPH_ITERATIONS: u32 = 4;
/// Fixed planning cost of one KEY-14 Stage-A/B keyer op.
pub const QUALIFIER_KEYER_ESTIMATED_COST: u32 = 8;
/// Domain separator of the fresh semantic fingerprint.
const FINGERPRINT_DOMAIN: &[u8] = b"mondrian.qualifier-keyer.v1";
/// Pixel count per cooperative checkpoint chunk while writing output.
const CHECKPOINT_PIXELS: usize = 4096;
/// Number of separable fractional-box passes used by the blur approximation.
const GAUSSIAN_BOX_PASS_COUNT: usize = 3;

/// The 20 Stage-A plus 2 Stage-B properties that select the fresh HSL Keyer
/// dialect.
pub(crate) const KEY14_NEW_PARAMETERS: [&str; 22] = [
    "use_hue",
    "use_saturation",
    "use_luminance",
    "pre_filter",
    "black_clip",
    "white_clip",
    "in_out_ratio",
    "morph_operation",
    "morph_shape",
    "morph_radius",
    "morph_iterations",
    "shadow",
    "midtone",
    "highlight",
    "post_filter",
    "garbage_matte_shape",
    "garbage_matte_softness",
    "garbage_matte_invert",
    "garbage_matte_center",
    "garbage_matte_width",
    "garbage_matte_height",
    "garbage_matte_rotation",
];

/// The two Stage-B filter controls. A Stage-A 39-key bag omits both and reads
/// them as `0.0`; a bag carrying exactly one of them is partial and rejected.
pub(crate) const KEY14_FILTER_PARAMETERS: [&str; 2] = ["pre_filter", "post_filter"];

/// Range sigma of the joint-bilateral post-filter guide weight.
const POST_FILTER_GUIDE_SIGMA: f32 = 0.1;

/// Authored morph operation. Stable English keys are Mondrian's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualifierMorphOperation {
    /// Erode: local minimum over the structuring element.
    Shrink,
    /// Dilate: local maximum over the structuring element.
    Grow,
    /// Erode then dilate.
    Opening,
    /// Dilate then erode.
    Closing,
}

impl QualifierMorphOperation {
    /// Declared options in workbook order.
    pub const ALL: [Self; 4] = [Self::Shrink, Self::Grow, Self::Opening, Self::Closing];

    /// Stable option key.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Shrink => "shrink",
            Self::Grow => "grow",
            Self::Opening => "opening",
            Self::Closing => "closing",
        }
    }

    /// Stable discriminant used by the semantic fingerprint.
    pub const fn code(self) -> u8 {
        match self {
            Self::Shrink => 0,
            Self::Grow => 1,
            Self::Opening => 2,
            Self::Closing => 3,
        }
    }

    /// Parse a stable English option key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|operation| operation.key() == key)
    }
}

/// Micro shape of the morphology structuring element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualifierMorphShape {
    /// `dx^2 + dy^2 <= R^2`.
    Circle,
    /// `max(|dx|, |dy|) <= R`.
    Square,
    /// `|dx| + |dy| <= R`.
    Diamond,
}

impl QualifierMorphShape {
    /// Declared options in workbook order.
    pub const ALL: [Self; 3] = [Self::Circle, Self::Square, Self::Diamond];

    /// Stable option key.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Circle => "circle",
            Self::Square => "square",
            Self::Diamond => "diamond",
        }
    }

    /// Stable discriminant used by the semantic fingerprint.
    pub const fn code(self) -> u8 {
        match self {
            Self::Circle => 0,
            Self::Square => 1,
            Self::Diamond => 2,
        }
    }

    /// Parse a stable English option key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|shape| shape.key() == key)
    }
}

/// Shape of the final garbage matte gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualifierGarbageMatteShape {
    /// No garbage matte; the gate is `1.0`.
    None,
    /// Normalised rectangle.
    Rectangle,
    /// Normalised ellipse.
    Ellipse,
}

impl QualifierGarbageMatteShape {
    /// Declared options in workbook order.
    pub const ALL: [Self; 3] = [Self::None, Self::Rectangle, Self::Ellipse];

    /// Stable option key.
    pub const fn key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Rectangle => "rectangle",
            Self::Ellipse => "ellipse",
        }
    }

    /// Stable discriminant used by the semantic fingerprint.
    pub const fn code(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Rectangle => 1,
            Self::Ellipse => 2,
        }
    }

    /// Parse a stable English option key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|shape| shape.key() == key)
    }
}

/// Borrowed fresh-bag authoring values prepared into immutable execution state.
///
/// Every field is evaluated from the exact graph time by
/// [`qualifier_keyer_parameters`]; [`PreparedQualifierKeyer::new`] enforces
/// finiteness and inclusive hard ranges without clamping.
#[derive(Debug, Clone, Copy)]
pub struct QualifierKeyerOptions<'a> {
    pub mode: QualifierMode,
    pub hue_center_degrees: f32,
    pub hue_width_degrees: f32,
    pub hue_softness_degrees: f32,
    pub saturation_low: f32,
    pub saturation_high: f32,
    pub saturation_softness: f32,
    pub luminance_low: f32,
    pub luminance_high: f32,
    pub luminance_softness: f32,
    pub samples: Option<&'a QualifierSampleSet>,
    pub three_d_tolerance: f32,
    pub three_d_softness: f32,
    pub denoise_radius: u32,
    pub blur_radius: f32,
    pub clean_black: f32,
    pub clean_white: f32,
    pub invert: bool,
    pub matte_preview: bool,
    pub use_hue: bool,
    pub use_saturation: bool,
    pub use_luminance: bool,
    pub pre_filter: f32,
    pub black_clip: f32,
    pub white_clip: f32,
    pub in_out_ratio: f32,
    pub morph_operation: QualifierMorphOperation,
    pub morph_shape: QualifierMorphShape,
    pub morph_radius: f32,
    pub morph_iterations: u32,
    pub shadow: f32,
    pub midtone: f32,
    pub highlight: f32,
    pub post_filter: f32,
    pub garbage_matte_shape: QualifierGarbageMatteShape,
    pub garbage_matte_softness: f32,
    pub garbage_matte_invert: bool,
    pub garbage_matte_center: [f32; 2],
    pub garbage_matte_width: f32,
    pub garbage_matte_height: f32,
    pub garbage_matte_rotation_degrees: f32,
}

impl Default for QualifierKeyerOptions<'static> {
    /// Fresh-bag schema defaults (not the legacy 19-key defaults).
    fn default() -> Self {
        Self {
            mode: QualifierMode::Hsl,
            hue_center_degrees: 120.0,
            hue_width_degrees: 80.0,
            hue_softness_degrees: 20.0,
            saturation_low: 0.2,
            saturation_high: 1.0,
            saturation_softness: 0.1,
            luminance_low: 0.0,
            luminance_high: 1.0,
            luminance_softness: 0.1,
            samples: None,
            three_d_tolerance: 0.12,
            three_d_softness: 0.08,
            denoise_radius: 0,
            blur_radius: 0.0,
            clean_black: 0.0,
            clean_white: 0.0,
            invert: true,
            matte_preview: false,
            use_hue: true,
            use_saturation: true,
            use_luminance: true,
            pre_filter: 0.0,
            black_clip: 0.0,
            white_clip: 100.0,
            in_out_ratio: 0.0,
            morph_operation: QualifierMorphOperation::Closing,
            morph_shape: QualifierMorphShape::Circle,
            morph_radius: 0.0,
            morph_iterations: 1,
            shadow: 1.0,
            midtone: 1.0,
            highlight: 1.0,
            post_filter: 0.0,
            garbage_matte_shape: QualifierGarbageMatteShape::None,
            garbage_matte_softness: 0.35,
            garbage_matte_invert: false,
            garbage_matte_center: [0.5, 0.5],
            garbage_matte_width: 0.75,
            garbage_matte_height: 0.75,
            garbage_matte_rotation_degrees: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PreparedKeyerSample {
    coordinate: [f32; 3],
    operation: QualifierSampleOperation,
}

/// Immutable staged HSL Keyer state.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedQualifierKeyer {
    mode: QualifierMode,
    hue_center: f32,
    hue_half_width: f32,
    hue_softness: f32,
    saturation_low: f32,
    saturation_high: f32,
    saturation_softness: f32,
    luminance_low: f32,
    luminance_high: f32,
    luminance_softness: f32,
    luminance_coefficients: [f32; 3],
    samples: Arc<[PreparedKeyerSample]>,
    three_d_tolerance: f32,
    three_d_softness: f32,
    denoise_radius: u32,
    blur_radius: f32,
    clean_black: f32,
    clean_white: f32,
    invert: bool,
    matte_preview: bool,
    use_hue: bool,
    use_saturation: bool,
    use_luminance: bool,
    pre_filter: f32,
    black_clip: f32,
    white_clip: f32,
    in_out_ratio: f32,
    morph_operation: QualifierMorphOperation,
    morph_shape: QualifierMorphShape,
    morph_radius: f32,
    morph_iterations: u32,
    shadow: f32,
    midtone: f32,
    highlight: f32,
    post_filter: f32,
    garbage_matte_shape: QualifierGarbageMatteShape,
    garbage_matte_softness: f32,
    garbage_matte_invert: bool,
    garbage_matte_center: [f32; 2],
    garbage_matte_width: f32,
    garbage_matte_height: f32,
    garbage_matte_rotation_degrees: f32,
    semantic_fingerprint: [u8; 32],
}

/// Invalid KEY-14 freshness or authored value. Every message names the
/// offending parameter so graph errors stay actionable.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QualifierKeyerError {
    /// A fresh property failed finiteness or inclusive hard-range validation.
    #[error("qualifier keyer {parameter}: {reason}")]
    InvalidParameter {
        /// Stable parameter name.
        parameter: &'static str,
        /// Concrete validation failure.
        reason: String,
    },
}

impl QualifierKeyerError {
    fn invalid(parameter: &'static str, reason: impl Into<String>) -> Self {
        Self::InvalidParameter { parameter, reason: reason.into() }
    }
}

/// Failure to execute the HSL Keyer CPU kernel. `E` is the caller's checkpoint
/// error type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QualifierKeyerExecutionError<E> {
    /// The caller's cooperative checkpoint rejected further work.
    Checkpoint(E),
    /// Scalar plane storage could not be reserved.
    AllocationUnavailable {
        /// Exact number of bytes requested.
        required_bytes: usize,
    },
    /// A frame extent or byte size cannot be represented on this target.
    ExtentOverflow,
    /// The supplied pixel buffer holds fewer samples than `width * height`.
    FrameTooSmall {
        /// Number of samples implied by the extent.
        expected: usize,
        /// Number of samples actually supplied.
        actual: usize,
    },
}

impl<E: std::fmt::Display> std::fmt::Display for QualifierKeyerExecutionError<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Checkpoint(error) => {
                write!(formatter, "qualifier keyer checkpoint failed: {error}")
            }
            Self::AllocationUnavailable { required_bytes } => write!(
                formatter,
                "qualifier keyer cannot allocate {required_bytes} bytes"
            ),
            Self::ExtentOverflow => formatter.write_str("qualifier keyer frame extent overflows"),
            Self::FrameTooSmall { expected, actual } => write!(
                formatter,
                "qualifier keyer buffer has {actual} pixels, expected at least {expected}"
            ),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for QualifierKeyerExecutionError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Checkpoint(error) => Some(error),
            Self::AllocationUnavailable { .. }
            | Self::ExtentOverflow
            | Self::FrameTooSmall { .. } => None,
        }
    }
}

/// The structural Qualifier dialect selected from a stored bag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualifierKeyerDialect {
    /// The frozen 19-key bag: legacy `PreparedQualifier`, tag 14/15, GPU lane.
    Legacy,
    /// The complete 41-key Stage-A/B bag, or the frozen 39-key Stage-A bag with
    /// both filters read as `0.0`: `QualifierKeyer`, tag 202/202.
    HslKeyer,
}

fn qualifier_parameter_id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::Qualifier.parameter_id(parameter).unwrap_or_else(|error| {
        panic!("invalid builtin Qualifier parameter `{parameter}`: {error}")
    })
}

fn is_key14_new_parameter(parameter_id: &mondrian_core::ParameterId) -> bool {
    KEY14_NEW_PARAMETERS
        .iter()
        .any(|parameter| &qualifier_parameter_id(parameter) == parameter_id)
}

fn is_key14_filter_parameter(parameter_id: &mondrian_core::ParameterId) -> bool {
    KEY14_FILTER_PARAMETERS
        .iter()
        .any(|parameter| &qualifier_parameter_id(parameter) == parameter_id)
}

/// The frozen 39-key Stage-A fresh schema: today's fresh bag without the two
/// Stage-B filter descriptors. Used only for exact Stage-A bag recognition.
fn stage_a_qualifier_properties() -> mondrian_core::automation::PropertyBag {
    let fresh = crate::effect::fresh_qualifier_properties();
    let mut stage_a = mondrian_core::automation::PropertyBag::default();
    for (_, property) in fresh.iter() {
        if !is_key14_filter_parameter(property.descriptor.parameter_id()) {
            stage_a.upsert(property.clone());
        }
    }
    stage_a
}

fn describe_bag_difference(
    effect: &EffectNode,
    expected: &mondrian_core::automation::PropertyBag,
    label: &str,
) -> Result<(), String> {
    use std::collections::HashMap;
    let expected_map = expected
        .iter()
        .map(|(_, property)| {
            (
                property.descriptor.parameter_id().clone(),
                property.descriptor.schema.clone(),
            )
        })
        .collect::<HashMap<_, _>>();
    let mut actual_count = HashMap::<mondrian_core::ParameterId, usize>::new();
    let mut unexpected = Vec::new();
    for (_, property) in effect.properties.iter() {
        let id = property.descriptor.parameter_id().clone();
        let count = actual_count.entry(id.clone()).or_insert(0);
        *count += 1;
        if !expected_map.contains_key(&id) {
            unexpected.push(id.as_str().to_owned());
        }
    }
    let mut duplicate = actual_count
        .iter()
        .filter(|(_, count)| **count > 1)
        .map(|(id, _)| id.as_str().to_owned())
        .collect::<Vec<_>>();
    duplicate.sort_unstable();
    let mut missing = expected_map
        .keys()
        .filter(|id| !actual_count.contains_key(*id))
        .map(|id| id.as_str().to_owned())
        .collect::<Vec<_>>();
    missing.sort_unstable();
    unexpected.sort_unstable();
    if !missing.is_empty() || !unexpected.is_empty() || !duplicate.is_empty() {
        return Err(format!(
            "{label} must carry exactly the {} declared parameters; missing: {missing:?}; unexpected: {unexpected:?}; duplicate: {duplicate:?}",
            expected_map.len()
        ));
    }
    // Exact parameter identity set first, then exact schemas. Placed nodes
    // namespace authoring paths, so only the schema is descriptor identity.
    for (_, property) in effect.properties.iter() {
        let id = property.descriptor.parameter_id();
        let expected_schema = expected_map.get(id).expect("exact parameter set proven above");
        if &property.descriptor.schema != expected_schema {
            return Err(format!(
                "{label} parameter `{}` schema differs from the frozen contract",
                id.as_str()
            ));
        }
    }
    Ok(())
}

/// Classify a Qualifier node from its stored stable parameter identities.
///
/// A bag with any of the twenty-two Stage-A/B keys must be exactly the 41-key
/// fresh bag with the fresh descriptors, or the frozen 39-key Stage-A fresh bag
/// (its two absent filter controls read `0.0`). A bag with only one filter is
/// partial. A bag without any of them must be exactly the frozen 19-key legacy
/// bag. Partial, mixed, extended, duplicate and stale-descriptor bags are
/// rejected; classification never looks at values.
pub fn qualifier_keyer_dialect(effect: &EffectNode) -> Result<QualifierKeyerDialect, String> {
    if effect.effect_type != EffectType::Qualifier {
        return Err("HSL Keyer dialect requested for another effect type".to_owned());
    }
    let fresh = crate::effect::fresh_qualifier_properties();
    let has_new_key = effect
        .properties
        .iter()
        .any(|(_, property)| is_key14_new_parameter(property.descriptor.parameter_id()));
    if has_new_key {
        let full_error = describe_bag_difference(effect, &fresh, "HSL Keyer").err();
        if full_error.is_none() {
            return Ok(QualifierKeyerDialect::HslKeyer);
        }
        let has_filter = effect
            .properties
            .iter()
            .any(|(_, property)| is_key14_filter_parameter(property.descriptor.parameter_id()));
        if !has_filter {
            let stage_a = stage_a_qualifier_properties();
            match describe_bag_difference(effect, &stage_a, "HSL Keyer") {
                Ok(()) => return Ok(QualifierKeyerDialect::HslKeyer),
                // A Stage-A candidate with no filter key gets the clearer
                // 39-key error (for example a missing Stage-A control).
                Err(stage_a_error) => return Err(stage_a_error),
            }
        }
        return Err(full_error.expect("full fresh mismatch was just observed"));
    }
    let legacy = crate::effect::legacy_qualifier_properties();
    describe_bag_difference(effect, &legacy, "legacy Qualifier")?;
    Ok(QualifierKeyerDialect::Legacy)
}

fn finite(value: f32, parameter: &'static str) -> Result<f32, QualifierKeyerError> {
    if value.is_finite() {
        return Ok(value);
    }
    Err(QualifierKeyerError::invalid(parameter, "must be finite"))
}

fn bounded(
    value: f32,
    minimum: f32,
    maximum: f32,
    parameter: &'static str,
) -> Result<f32, QualifierKeyerError> {
    let value = finite(value, parameter)?;
    if value < minimum || value > maximum {
        return Err(QualifierKeyerError::invalid(
            parameter,
            format!("must be in [{minimum}, {maximum}], got {value}"),
        ));
    }
    Ok(value)
}

fn integer_bounded(
    value: u32,
    minimum: u32,
    maximum: u32,
    parameter: &'static str,
) -> Result<u32, QualifierKeyerError> {
    if !(minimum..=maximum).contains(&value) {
        return Err(QualifierKeyerError::invalid(
            parameter,
            format!("must be an integer in [{minimum}, {maximum}], got {value}"),
        ));
    }
    Ok(value)
}

impl PreparedQualifierKeyer {
    /// Validate and prepare one fresh HSL Keyer bag.
    ///
    /// Every value is checked for finiteness and its inclusive authored hard
    /// range; nothing is silently clamped. Range-low/high pairs keep the
    /// legacy sorting normalisation after validation so valid authored pairs
    /// are order-independent exactly like the legacy selection.
    pub fn new(
        options: QualifierKeyerOptions<'_>,
        working_color_space: WorkingColorSpace,
    ) -> Result<Self, QualifierKeyerError> {
        let hue_center_degrees = bounded(options.hue_center_degrees, 0.0, 360.0, "hue_center")?;
        let hue_width_degrees = bounded(options.hue_width_degrees, 0.0, 360.0, "hue_width")?;
        let hue_softness_degrees =
            bounded(options.hue_softness_degrees, 0.0, 180.0, "hue_softness")?;
        let saturation_low = bounded(options.saturation_low, 0.0, 1.0, "saturation_low")?;
        let saturation_high = bounded(options.saturation_high, 0.0, 1.0, "saturation_high")?;
        let saturation_softness =
            bounded(options.saturation_softness, 0.0, 1.0, "saturation_softness")?;
        let luminance_low = bounded(options.luminance_low, 0.0, 1.0, "luminance_low")?;
        let luminance_high = bounded(options.luminance_high, 0.0, 1.0, "luminance_high")?;
        let luminance_softness =
            bounded(options.luminance_softness, 0.0, 1.0, "luminance_softness")?;
        let three_d_tolerance = bounded(options.three_d_tolerance, 0.0, 2.0, "three_d_tolerance")?;
        let three_d_softness = bounded(options.three_d_softness, 0.0, 2.0, "three_d_softness")?;
        let _denoise_radius = integer_bounded(
            options.denoise_radius,
            0,
            crate::MAX_QUALIFIER_DENOISE_RADIUS,
            "denoise_radius",
        )?;
        let _blur_radius = bounded(
            options.blur_radius,
            0.0,
            MAX_QUALIFIER_KEYER_BLUR_RADIUS,
            "blur_radius",
        )?;
        let _clean_black = bounded(options.clean_black, 0.0, 0.49, "clean_black")?;
        let _clean_white = bounded(options.clean_white, 0.0, 0.49, "clean_white")?;
        let _pre_filter = bounded(options.pre_filter, 0.0, 1.0, "pre_filter")?;
        let _black_clip = bounded(options.black_clip, 0.0, 100.0, "black_clip")?;
        let _white_clip = bounded(options.white_clip, 0.0, 100.0, "white_clip")?;
        let _in_out_ratio = bounded(options.in_out_ratio, -100.0, 100.0, "in_out_ratio")?;
        let _morph_radius = bounded(
            options.morph_radius,
            0.0,
            MAX_QUALIFIER_KEYER_MORPH_RADIUS,
            "morph_radius",
        )?;
        let _morph_iterations = integer_bounded(
            options.morph_iterations,
            1,
            MAX_QUALIFIER_KEYER_MORPH_ITERATIONS,
            "morph_iterations",
        )?;
        let _shadow = bounded(options.shadow, 0.0, 2.0, "shadow")?;
        let _midtone = bounded(options.midtone, 0.0, 2.0, "midtone")?;
        let _highlight = bounded(options.highlight, 0.0, 2.0, "highlight")?;
        let _post_filter = bounded(options.post_filter, 0.0, 1.0, "post_filter")?;
        let _garbage_matte_softness = bounded(
            options.garbage_matte_softness,
            0.0,
            1.0,
            "garbage_matte_softness",
        )?;
        let garbage_x = bounded(
            options.garbage_matte_center[0],
            0.0,
            1.0,
            "garbage_matte_center",
        )?;
        let garbage_y = bounded(
            options.garbage_matte_center[1],
            0.0,
            1.0,
            "garbage_matte_center",
        )?;
        let _garbage_matte_width =
            bounded(options.garbage_matte_width, 0.0, 2.0, "garbage_matte_width")?;
        let _garbage_matte_height = bounded(
            options.garbage_matte_height,
            0.0,
            2.0,
            "garbage_matte_height",
        )?;
        let _garbage_matte_rotation = bounded(
            options.garbage_matte_rotation_degrees,
            -180.0,
            180.0,
            "garbage_matte_rotation",
        )?;

        let samples = match options.samples {
            Some(samples) => {
                samples.validate().map_err(|error| {
                    QualifierKeyerError::invalid("samples", format!("invalid sample set: {error}"))
                })?;
                samples
                    .samples()
                    .iter()
                    .map(|sample| PreparedKeyerSample {
                        coordinate: normalized_rgb_coordinate(sample.rgb),
                        operation: sample.operation,
                    })
                    .collect::<Vec<_>>()
            }
            None if options.mode == QualifierMode::ThreeDimensional => {
                return Err(QualifierKeyerError::invalid(
                    "samples",
                    "three-dimensional selection requires a valid sample set",
                ));
            }
            None => Vec::new(),
        };
        let samples: Arc<[PreparedKeyerSample]> = samples.into();

        let mut prepared = Self {
            mode: options.mode,
            hue_center: positive_mod(hue_center_degrees / 360.0, 1.0),
            hue_half_width: (hue_width_degrees / 720.0).clamp(0.0, 0.5),
            hue_softness: (hue_softness_degrees / 360.0).clamp(0.0, 0.5),
            saturation_low: saturation_low.min(saturation_high).clamp(0.0, 1.0),
            saturation_high: saturation_low.max(saturation_high).clamp(0.0, 1.0),
            saturation_softness: saturation_softness.clamp(0.0, 1.0),
            luminance_low: luminance_low.min(luminance_high).clamp(0.0, 1.0),
            luminance_high: luminance_low.max(luminance_high).clamp(0.0, 1.0),
            luminance_softness: luminance_softness.clamp(0.0, 1.0),
            luminance_coefficients: working_color_space.luminance_coefficients(),
            samples,
            three_d_tolerance: three_d_tolerance.clamp(0.0, 2.0),
            three_d_softness: three_d_softness.clamp(0.0, 2.0),
            denoise_radius: options.denoise_radius,
            blur_radius: options.blur_radius,
            clean_black: options.clean_black.clamp(0.0, 0.49),
            clean_white: options.clean_white.clamp(0.0, 0.49),
            invert: options.invert,
            matte_preview: options.matte_preview,
            use_hue: options.use_hue,
            use_saturation: options.use_saturation,
            use_luminance: options.use_luminance,
            pre_filter: options.pre_filter,
            black_clip: options.black_clip,
            white_clip: options.white_clip,
            in_out_ratio: options.in_out_ratio,
            morph_operation: options.morph_operation,
            morph_shape: options.morph_shape,
            morph_radius: options.morph_radius,
            morph_iterations: options.morph_iterations,
            shadow: options.shadow,
            midtone: options.midtone,
            highlight: options.highlight,
            post_filter: options.post_filter,
            garbage_matte_shape: options.garbage_matte_shape,
            garbage_matte_softness: options.garbage_matte_softness,
            garbage_matte_invert: options.garbage_matte_invert,
            garbage_matte_center: [garbage_x, garbage_y],
            garbage_matte_width: options.garbage_matte_width,
            garbage_matte_height: options.garbage_matte_height,
            garbage_matte_rotation_degrees: options.garbage_matte_rotation_degrees,
            semantic_fingerprint: [0; 32],
        };
        let samples = Arc::clone(&prepared.samples);
        prepared.semantic_fingerprint = semantic_fingerprint(
            &options,
            working_color_space.luminance_coefficients(),
            &samples,
        );
        Ok(prepared)
    }

    /// SHA-256 semantic fingerprint over every fresh property, canonical
    /// sample coordinates/operations and the working-space luminance
    /// coefficients. Inert-but-stored fields are included deliberately.
    pub const fn semantic_fingerprint(&self) -> &[u8; 32] {
        &self.semantic_fingerprint
    }

    /// Conservative logical bytes retained by this prepared payload.
    pub fn retained_bytes_estimate(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(
            self.samples.len().saturating_mul(std::mem::size_of::<PreparedKeyerSample>()),
        )
    }

    /// Authored selection mode.
    pub const fn mode(&self) -> QualifierMode {
        self.mode
    }

    /// Whether selection inversion is folded before finesse.
    pub const fn invert(&self) -> bool {
        self.invert
    }

    /// Whether the op writes opaque gray preview values.
    pub const fn matte_preview(&self) -> bool {
        self.matte_preview
    }

    /// Enabled HSL selection axes in `[hue, saturation, luminance]` order.
    pub const fn use_controls(&self) -> [bool; 3] {
        [self.use_hue, self.use_saturation, self.use_luminance]
    }

    /// Authored Stage-B pre-selection 3x3 box blend (`0` is identity).
    pub const fn pre_filter(&self) -> f32 {
        self.pre_filter
    }

    /// Authored Stage-B post-tone joint-bilateral matte blend (`0` is identity).
    pub const fn post_filter(&self) -> f32 {
        self.post_filter
    }

    /// Authored three-pass box-blur sigma source (`sigma = radius / 3`).
    pub const fn blur_radius(&self) -> f32 {
        self.blur_radius
    }

    /// Authored denoise box radius.
    pub const fn denoise_radius(&self) -> u32 {
        self.denoise_radius
    }

    /// Clean black / clean white controls.
    pub const fn clean_controls(&self) -> [f32; 2] {
        [self.clean_black, self.clean_white]
    }

    /// Black clip / white clip in workbook units (`0..=100`).
    pub const fn clip_controls(&self) -> [f32; 2] {
        [self.black_clip, self.white_clip]
    }

    /// In/out ratio in workbook units (`-100..=100`).
    pub const fn in_out_ratio(&self) -> f32 {
        self.in_out_ratio
    }

    /// Morph operation and micro shape.
    pub const fn morph_operation(&self) -> QualifierMorphOperation {
        self.morph_operation
    }

    /// Morph micro shape.
    pub const fn morph_shape(&self) -> QualifierMorphShape {
        self.morph_shape
    }

    /// Authored float morph radius in pixels.
    pub const fn morph_radius(&self) -> f32 {
        self.morph_radius
    }

    /// Authored integer morph iteration multiplier.
    pub const fn morph_iterations(&self) -> u32 {
        self.morph_iterations
    }

    /// Shadow / midtone / highlight gains.
    pub const fn tone_controls(&self) -> [f32; 3] {
        [self.shadow, self.midtone, self.highlight]
    }

    /// Garbage matte shape.
    pub const fn garbage_matte_shape(&self) -> QualifierGarbageMatteShape {
        self.garbage_matte_shape
    }

    /// Garbage matte edge softness (normalised).
    pub const fn garbage_matte_softness(&self) -> f32 {
        self.garbage_matte_softness
    }

    /// Whether the garbage matte gate is inverted.
    pub const fn garbage_matte_invert(&self) -> bool {
        self.garbage_matte_invert
    }

    /// Garbage matte centre in normalised frame coordinates.
    pub const fn garbage_matte_center(&self) -> [f32; 2] {
        self.garbage_matte_center
    }

    /// Garbage matte width and height in normalised frame fractions.
    pub const fn garbage_matte_extent(&self) -> [f32; 2] {
        [self.garbage_matte_width, self.garbage_matte_height]
    }

    /// Garbage matte rotation in degrees.
    pub const fn garbage_matte_rotation_degrees(&self) -> f32 {
        self.garbage_matte_rotation_degrees
    }

    /// Prepared 3D Include/Exclude samples in normalized RGB coordinates.
    pub fn samples(
        &self,
    ) -> impl ExactSizeIterator<Item = ([f32; 3], QualifierSampleOperation)> + '_ {
        self.samples.iter().map(|sample| (sample.coordinate, sample.operation))
    }

    /// Evaluate the unrefined selection for one scene-linear RGB sample.
    ///
    /// HSL uses the legacy extent/helper formulas with disabled axes replaced
    /// by `1.0`; all three axes disabled selects nothing. 3D uses the legacy
    /// sampled-volume formula and ignores the HSL use flags.
    pub fn raw_matte(&self, rgb: [f32; 3]) -> f32 {
        match self.mode {
            QualifierMode::Hsl => {
                if !self.use_hue && !self.use_saturation && !self.use_luminance {
                    return 0.0;
                }
                let positive = rgb.map(|channel| channel.max(0.0));
                let (hue, saturation) = rgb_hue_saturation(positive);
                let luminance = tone_map_positive(dot(positive, self.luminance_coefficients));
                let hue_matte = if self.use_hue {
                    let hue_distance = circular_distance(hue, self.hue_center);
                    if self.hue_half_width >= 0.5 {
                        1.0
                    } else {
                        1.0 - smoothstep(
                            self.hue_half_width,
                            (self.hue_half_width + self.hue_softness).min(0.5),
                            hue_distance,
                        )
                    }
                } else {
                    1.0
                };
                let saturation_matte = if self.use_saturation {
                    range_matte(
                        saturation,
                        self.saturation_low,
                        self.saturation_high,
                        self.saturation_softness,
                    )
                } else {
                    1.0
                };
                let luminance_matte = if self.use_luminance {
                    range_matte(
                        luminance,
                        self.luminance_low,
                        self.luminance_high,
                        self.luminance_softness,
                    )
                } else {
                    1.0
                };
                hue_matte * saturation_matte * luminance_matte
            }
            QualifierMode::ThreeDimensional => {
                let coordinate = normalized_rgb_coordinate(rgb);
                let mut included: f32 = 0.0;
                let mut excluded: f32 = 0.0;
                for sample in self.samples.iter() {
                    let delta = [
                        coordinate[0] - sample.coordinate[0],
                        coordinate[1] - sample.coordinate[1],
                        coordinate[2] - sample.coordinate[2],
                    ];
                    let distance = dot(delta, delta).sqrt();
                    let contribution = 1.0
                        - smoothstep(
                            self.three_d_tolerance,
                            self.three_d_tolerance + self.three_d_softness,
                            distance,
                        );
                    match sample.operation {
                        QualifierSampleOperation::Include => {
                            included = included.max(contribution);
                        }
                        QualifierSampleOperation::Exclude => {
                            excluded = excluded.max(contribution);
                        }
                    }
                }
                included * (1.0 - excluded)
            }
            QualifierMode::ColorMatch => 0.0,
        }
    }

    /// Fixed planning cost.
    pub const fn estimated_cost(&self) -> u32 {
        QUALIFIER_KEYER_ESTIMATED_COST
    }
}

fn semantic_fingerprint(
    options: &QualifierKeyerOptions<'_>,
    luminance_coefficients: [f32; 3],
    samples: &[PreparedKeyerSample],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(FINGERPRINT_DOMAIN);
    hasher.update([match options.mode {
        QualifierMode::Hsl => 0,
        QualifierMode::ThreeDimensional => 1,
        QualifierMode::ColorMatch => 2,
    }]);
    for value in [
        options.hue_center_degrees,
        options.hue_width_degrees,
        options.hue_softness_degrees,
        options.saturation_low,
        options.saturation_high,
        options.saturation_softness,
        options.luminance_low,
        options.luminance_high,
        options.luminance_softness,
        options.three_d_tolerance,
        options.three_d_softness,
        options.blur_radius,
        options.clean_black,
        options.clean_white,
        options.pre_filter,
        options.black_clip,
        options.white_clip,
        options.in_out_ratio,
        options.morph_radius,
        options.shadow,
        options.midtone,
        options.highlight,
        options.post_filter,
        options.garbage_matte_softness,
        options.garbage_matte_center[0],
        options.garbage_matte_center[1],
        options.garbage_matte_width,
        options.garbage_matte_height,
        options.garbage_matte_rotation_degrees,
    ] {
        hasher.update(value.to_bits().to_le_bytes());
    }
    for value in luminance_coefficients {
        hasher.update(value.to_bits().to_le_bytes());
    }
    hasher.update(options.denoise_radius.to_le_bytes());
    hasher.update(options.morph_iterations.to_le_bytes());
    for (flag, tag) in [
        (options.invert, 0u8),
        (options.matte_preview, 1),
        (options.use_hue, 2),
        (options.use_saturation, 3),
        (options.use_luminance, 4),
        (options.garbage_matte_invert, 5),
    ] {
        hasher.update([tag, u8::from(flag)]);
    }
    hasher.update([
        0x40,
        options.morph_operation.code(),
        0x41,
        options.morph_shape.code(),
        0x42,
        options.garbage_matte_shape.code(),
    ]);
    hasher.update((samples.len() as u64).to_le_bytes());
    for sample in samples {
        hasher.update([match sample.operation {
            QualifierSampleOperation::Include => 0,
            QualifierSampleOperation::Exclude => 1,
        }]);
        for channel in sample.coordinate {
            hasher.update(channel.to_bits().to_le_bytes());
        }
    }
    hasher.finalize().into()
}

/// Evaluate and strictly validate the 41 fresh properties at the exact graph
/// time, returning the prepared immutable keyer. For the frozen 39-key Stage-A
/// bag the two absent filter properties read `0.0`; a bag carrying only one
/// filter was already rejected by [`qualifier_keyer_dialect`].
pub fn qualifier_keyer_parameters(
    effect: &EffectNode,
    time: TimelineTime,
    working_color_space: WorkingColorSpace,
) -> Result<PreparedQualifierKeyer, String> {
    if qualifier_keyer_dialect(effect)? != QualifierKeyerDialect::HslKeyer {
        return Err("HSL Keyer parameters requested for a legacy 19-key Qualifier bag".to_owned());
    }
    let value = |parameter: &str| {
        let id = qualifier_parameter_id(parameter);
        effect
            .evaluate_parameter(&id, time)
            .ok_or_else(|| format!("Qualifier keyer {parameter} could not be evaluated"))
    };
    let boolean = |parameter: &'static str| -> Result<bool, String> {
        match value(parameter)? {
            mondrian_core::PropertyValue::Bool(value) => Ok(value),
            _ => Err(format!(
                "Qualifier keyer {parameter} must be a Bool property value"
            )),
        }
    };
    let float = |parameter: &'static str| -> Result<f32, String> {
        match value(parameter)? {
            mondrian_core::PropertyValue::Float(value) => Ok(value),
            _ => Err(format!(
                "Qualifier keyer {parameter} must be a Float property value"
            )),
        }
    };
    let filter_float = |parameter: &'static str| -> Result<f32, String> {
        match effect.evaluate_parameter(&qualifier_parameter_id(parameter), time) {
            Some(mondrian_core::PropertyValue::Float(value)) => Ok(value),
            Some(_) => Err(format!(
                "Qualifier keyer {parameter} must be a Float property value"
            )),
            // Only the frozen 39-key Stage-A bag may omit filters; both read 0.
            None => Ok(0.0),
        }
    };
    let integer = |parameter: &'static str| -> Result<u32, String> {
        match value(parameter)? {
            mondrian_core::PropertyValue::Int(value) => u32::try_from(value).map_err(|_| {
                format!("Qualifier keyer {parameter} must be a non-negative integer, got {value}")
            }),
            _ => Err(format!(
                "Qualifier keyer {parameter} must be an Int property value"
            )),
        }
    };
    let enum_key = |parameter: &'static str| -> Result<String, String> {
        match value(parameter)? {
            mondrian_core::PropertyValue::Enum(key) => Ok(key),
            _ => Err(format!(
                "Qualifier keyer {parameter} must be an Enum property value"
            )),
        }
    };
    let mode = match enum_key("mode")?.as_str() {
        "hsl" => QualifierMode::Hsl,
        "three_dimensional" => QualifierMode::ThreeDimensional,
        other => {
            return Err(format!(
                "Qualifier keyer mode {other} is not a declared option (expected hsl or three_dimensional)"
            ));
        }
    };
    let samples = match value("samples")? {
        mondrian_core::PropertyValue::QualifierSamples(samples) => samples,
        _ => {
            return Err(
                "Qualifier keyer samples must be a QualifierSamples property value".to_owned(),
            );
        }
    };
    let center = match value("garbage_matte_center")? {
        mondrian_core::PropertyValue::Vec2(point) => [point.x, point.y],
        _ => {
            return Err(
                "Qualifier keyer garbage_matte_center must be a Vec2 property value".to_owned(),
            );
        }
    };
    let morph_operation_key = enum_key("morph_operation")?;
    let morph_operation =
        QualifierMorphOperation::from_key(&morph_operation_key).ok_or_else(|| {
            format!(
                "Qualifier keyer morph_operation {morph_operation_key} is not a declared option"
            )
        })?;
    let morph_shape_key = enum_key("morph_shape")?;
    let morph_shape = QualifierMorphShape::from_key(&morph_shape_key).ok_or_else(|| {
        format!("Qualifier keyer morph_shape {morph_shape_key} is not a declared option")
    })?;
    let garbage_shape_key = enum_key("garbage_matte_shape")?;
    let garbage_matte_shape =
        QualifierGarbageMatteShape::from_key(&garbage_shape_key).ok_or_else(|| {
            format!(
                "Qualifier keyer garbage_matte_shape {garbage_shape_key} is not a declared option"
            )
        })?;
    let options = QualifierKeyerOptions {
        mode,
        hue_center_degrees: float("hue_center")?,
        hue_width_degrees: float("hue_width")?,
        hue_softness_degrees: float("hue_softness")?,
        saturation_low: float("saturation_low")?,
        saturation_high: float("saturation_high")?,
        saturation_softness: float("saturation_softness")?,
        luminance_low: float("luminance_low")?,
        luminance_high: float("luminance_high")?,
        luminance_softness: float("luminance_softness")?,
        samples: Some(&samples),
        three_d_tolerance: float("three_d_tolerance")?,
        three_d_softness: float("three_d_softness")?,
        denoise_radius: integer("denoise_radius")?,
        blur_radius: float("blur_radius")?,
        clean_black: float("clean_black")?,
        clean_white: float("clean_white")?,
        invert: boolean("invert")?,
        matte_preview: boolean("matte_preview")?,
        use_hue: boolean("use_hue")?,
        use_saturation: boolean("use_saturation")?,
        use_luminance: boolean("use_luminance")?,
        pre_filter: filter_float("pre_filter")?,
        black_clip: float("black_clip")?,
        white_clip: float("white_clip")?,
        in_out_ratio: float("in_out_ratio")?,
        morph_operation,
        morph_shape,
        morph_radius: float("morph_radius")?,
        morph_iterations: integer("morph_iterations")?,
        shadow: float("shadow")?,
        midtone: float("midtone")?,
        highlight: float("highlight")?,
        post_filter: filter_float("post_filter")?,
        garbage_matte_shape,
        garbage_matte_softness: float("garbage_matte_softness")?,
        garbage_matte_invert: boolean("garbage_matte_invert")?,
        garbage_matte_center: center,
        garbage_matte_width: float("garbage_matte_width")?,
        garbage_matte_height: float("garbage_matte_height")?,
        garbage_matte_rotation_degrees: float("garbage_matte_rotation")?,
    };
    PreparedQualifierKeyer::new(options, working_color_space).map_err(|error| error.to_string())
}

/// Execute one fresh HSL Keyer into an AlphaMask-domain RGBA32F value.
///
/// RGB channels are canonical zero (or gray preview with the matte also in
/// alpha, ready for the following `MattePreview` node) and alpha carries the
/// canonical AlphaMask matte. The graph builder follows this op
/// with `MaskOp::Add`, which applies the source coverage `clamp(a,0,1)` exactly
/// once: final alpha = `clamp(a,0,1) * matte`. Stage-B `pre_filter` reads the
/// original frame directly and `post_filter` writes its guided matte into the
/// existing scratch plane, so at most two scalar f32 planes are reserved with
/// `try_reserve_exact`; any reservation failure is a typed allocation error.
/// The caller's checkpoint is polled at entry, per row band during every pass,
/// per 4096-pixel output chunk and once at the end. A checkpoint failure is
/// returned unchanged. A failed call may have partially overwritten `pixels`;
/// callers own the private buffer and must not publish it.
pub fn apply_qualifier_keyer_rgba_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    keyer: &PreparedQualifierKeyer,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), QualifierKeyerExecutionError<E>> {
    checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)?;
    let Some(pixel_count) = width.checked_mul(height) else {
        return Err(QualifierKeyerExecutionError::ExtentOverflow);
    };
    if pixel_count == 0 {
        return Ok(());
    }
    if pixels.len() < pixel_count {
        return Err(QualifierKeyerExecutionError::FrameTooSmall {
            expected: pixel_count,
            actual: pixels.len(),
        });
    }
    let frame = &mut pixels[..pixel_count];
    let plane_elements =
        pixel_count.checked_mul(2).ok_or(QualifierKeyerExecutionError::ExtentOverflow)?;
    let plane_bytes = plane_elements
        .checked_mul(std::mem::size_of::<f32>())
        .ok_or(QualifierKeyerExecutionError::ExtentOverflow)?;
    let mut planes = Vec::new();
    planes.try_reserve_exact(plane_elements).map_err(|_| {
        QualifierKeyerExecutionError::AllocationUnavailable { required_bytes: plane_bytes }
    })?;
    planes.resize(plane_elements, 0.0_f32);
    let (matte, scratch) = planes.split_at_mut(pixel_count);

    // Selection and the fresh invert step, before any finesse. The Stage-B pre
    // filter blends only the RGB used for selection; the source frame itself is
    // never rewritten and remains the tone/post-filter guide and output RGB.
    let source_frame: &[[f32; 4]] = frame;
    for (row, source) in source_frame.chunks_exact(width).enumerate() {
        checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)?;
        for (column, pixel) in source.iter().enumerate() {
            let index = row * width + column;
            matte[index] = if pixel_is_eligible(pixel) {
                let selection_rgb = if keyer.pre_filter > 0.0 {
                    prefiltered_rgb(
                        source_frame,
                        width,
                        height,
                        column,
                        row,
                        pixel,
                        keyer.pre_filter,
                    )
                } else {
                    [pixel[0], pixel[1], pixel[2]]
                };
                let raw = keyer.raw_matte(selection_rgb);
                if keyer.invert {
                    1.0 - raw
                } else {
                    raw
                }
            } else {
                1.0
            };
        }
    }

    clean_and_clip_matte(matte, width, height, keyer, checkpoint)?;

    if keyer.blur_radius > 0.0 {
        fractional_box_gaussian(matte, scratch, width, height, keyer.blur_radius, checkpoint)?;
    }
    if keyer.in_out_ratio != 0.0 {
        let ratio = keyer.in_out_ratio / 100.0;
        for row in 0..height {
            checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)?;
            for column in 0..width {
                let index = row * width + column;
                let value = matte[index];
                matte[index] = (value + 4.0 * ratio * value * (1.0 - value)).clamp(0.0, 1.0);
            }
        }
    }
    let morph_radius =
        (keyer.morph_radius.round() as usize).saturating_mul(keyer.morph_iterations as usize);
    if morph_radius > 0 {
        morph_matte(
            matte,
            scratch,
            width,
            height,
            keyer.morph_operation,
            keyer.morph_shape,
            morph_radius,
            checkpoint,
        )?;
    }
    if keyer.denoise_radius > 0 {
        box_denoise(
            matte,
            scratch,
            width,
            height,
            keyer.denoise_radius as usize,
            checkpoint,
        )?;
    }
    apply_tone_gains(frame, matte, width, height, keyer, checkpoint)?;
    if keyer.post_filter > 0.0 {
        joint_bilateral_matte(
            frame,
            matte,
            scratch,
            width,
            height,
            keyer.post_filter,
            checkpoint,
        )?;
    }
    if keyer.garbage_matte_shape != QualifierGarbageMatteShape::None {
        apply_garbage_matte(matte, width, height, keyer, checkpoint)?;
    }

    for (chunk_index, chunk) in frame.chunks_mut(CHECKPOINT_PIXELS).enumerate() {
        checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)?;
        let start = chunk_index * CHECKPOINT_PIXELS;
        for (offset, pixel) in chunk.iter_mut().enumerate() {
            let index = start + offset;
            let value = matte[index].clamp(0.0, 1.0);
            if keyer.matte_preview {
                // Carry the matte in alpha too so the following
                // `MattePreview { invert: false }` node expands it to opaque
                // `[m,m,m,1]`. Writing alpha 1 here would preview all white.
                *pixel = [value, value, value, value];
            } else {
                // AlphaMask carries the matte only; the graph Mask applies
                // `clamp(a,0,1)` once, so final alpha is `clamp(a)*matte`.
                *pixel = [0.0, 0.0, 0.0, value];
            }
        }
    }
    checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)?;
    Ok(())
}

fn clean_and_clip_matte<E>(
    matte: &mut [f32],
    width: usize,
    height: usize,
    keyer: &PreparedQualifierKeyer,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), QualifierKeyerExecutionError<E>> {
    let clean_black = keyer.clean_black;
    let clean_white = keyer.clean_white;
    let black_clip = keyer.black_clip / 100.0;
    let white_clip = keyer.white_clip / 100.0;
    for row in 0..height {
        checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)?;
        for column in 0..width {
            let index = row * width + column;
            let mut value = matte[index];
            if clean_black > 0.0 {
                value = ((value - clean_black) / (1.0 - clean_black)).clamp(0.0, 1.0);
            }
            if clean_white > 0.0 {
                value = (value / (1.0 - clean_white)).clamp(0.0, 1.0);
            }
            if black_clip > 0.0 {
                value = (value * (1.0 - black_clip)).clamp(0.0, 1.0);
            }
            if white_clip < 1.0 {
                value = if white_clip <= 0.0 {
                    if value > 0.0 {
                        1.0
                    } else {
                        0.0
                    }
                } else {
                    (value / white_clip).clamp(0.0, 1.0)
                };
            }
            matte[index] = value;
        }
    }
    Ok(())
}

fn fractional_box_gaussian<E>(
    matte: &mut [f32],
    scratch: &mut [f32],
    width: usize,
    height: usize,
    blur_radius: f32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), QualifierKeyerExecutionError<E>> {
    let kernel = crate::adjustment::gaussian_fractional_box_kernel(blur_radius);
    if kernel.whole_radius == 0 && kernel.edge_weight <= f32::EPSILON {
        return checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint);
    }
    let edge_weight = f64::from(kernel.edge_weight);
    for _ in 0..GAUSSIAN_BOX_PASS_COUNT {
        fractional_box_axis(
            matte,
            scratch,
            width,
            height,
            kernel.whole_radius,
            edge_weight,
            true,
            checkpoint,
        )?;
        fractional_box_axis(
            scratch,
            matte,
            width,
            height,
            kernel.whole_radius,
            edge_weight,
            false,
            checkpoint,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn fractional_box_axis<E>(
    source: &[f32],
    destination: &mut [f32],
    width: usize,
    height: usize,
    radius: usize,
    edge_weight: f64,
    horizontal: bool,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), QualifierKeyerExecutionError<E>> {
    let (line_count, line_len, stride, line_step) = if horizontal {
        (height, width, 1_usize, width)
    } else {
        (width, height, width, 1_usize)
    };
    let last = (line_len - 1) as i64;
    let radius = radius as i64;
    let normalization =
        1.0 / (radius.saturating_mul(2).saturating_add(1) as f64 + 2.0 * edge_weight);
    for line in 0..line_count {
        checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)?;
        let line_start = line * line_step;
        let mut sum = 0.0_f64;
        for offset in -radius..=radius {
            let sample = offset.clamp(0, last) as usize;
            sum += f64::from(source[line_start + sample * stride]);
        }
        for position in 0..line_len {
            let left_edge = position as i64 - radius - 1;
            let right_edge = position as i64 + radius + 1;
            let left = left_edge.clamp(0, last) as usize;
            let right = right_edge.clamp(0, last) as usize;
            let weighted = sum
                + f64::from(source[line_start + left * stride]) * edge_weight
                + f64::from(source[line_start + right * stride]) * edge_weight;
            destination[line_start + position * stride] = (weighted * normalization) as f32;
            let remove = (left_edge + 1).clamp(0, last) as usize;
            let add = right_edge.clamp(0, last) as usize;
            sum -= f64::from(source[line_start + remove * stride]);
            sum += f64::from(source[line_start + add * stride]);
        }
    }
    checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)
}

fn box_denoise<E>(
    matte: &mut [f32],
    scratch: &mut [f32],
    width: usize,
    height: usize,
    radius: usize,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), QualifierKeyerExecutionError<E>> {
    box_average_axis(matte, scratch, width, height, radius, true, checkpoint)?;
    box_average_axis(scratch, matte, width, height, radius, false, checkpoint)
}

fn box_average_axis<E>(
    source: &[f32],
    destination: &mut [f32],
    width: usize,
    height: usize,
    radius: usize,
    horizontal: bool,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), QualifierKeyerExecutionError<E>> {
    let (line_count, line_len, stride, line_step) = if horizontal {
        (height, width, 1_usize, width)
    } else {
        (width, height, width, 1_usize)
    };
    let last = (line_len - 1) as i64;
    let radius = radius as i64;
    let normalization = 1.0 / (radius.saturating_mul(2).saturating_add(1) as f64);
    for line in 0..line_count {
        checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)?;
        let line_start = line * line_step;
        let mut sum = 0.0_f64;
        for offset in -radius..=radius {
            let sample = offset.clamp(0, last) as usize;
            sum += f64::from(source[line_start + sample * stride]);
        }
        for position in 0..line_len {
            destination[line_start + position * stride] = (sum * normalization) as f32;
            let remove = (position as i64 - radius).clamp(0, last) as usize;
            let add = (position as i64 + radius + 1).clamp(0, last) as usize;
            sum -= f64::from(source[line_start + remove * stride]);
            sum += f64::from(source[line_start + add * stride]);
        }
    }
    checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)
}

fn structuring_element_contains(
    shape: QualifierMorphShape,
    dx: isize,
    dy: isize,
    radius: isize,
) -> bool {
    match shape {
        QualifierMorphShape::Square => dx.abs() <= radius && dy.abs() <= radius,
        QualifierMorphShape::Diamond => dx.abs() + dy.abs() <= radius,
        QualifierMorphShape::Circle => {
            let dx = dx as i64;
            let dy = dy as i64;
            let radius = radius as i64;
            dx * dx + dy * dy <= radius * radius
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn morph_extreme<E>(
    source: &[f32],
    destination: &mut [f32],
    width: usize,
    height: usize,
    shape: QualifierMorphShape,
    radius: usize,
    dilate: bool,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), QualifierKeyerExecutionError<E>> {
    let radius = radius as isize;
    let last_x = (width - 1) as isize;
    let last_y = (height - 1) as isize;
    for row in 0..height {
        checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)?;
        for column in 0..width {
            let mut extreme = source[row * width + column];
            for dy in -radius..=radius {
                let source_y = (row as isize + dy).clamp(0, last_y) as usize;
                for dx in -radius..=radius {
                    if !structuring_element_contains(shape, dx, dy, radius) {
                        continue;
                    }
                    let source_x = (column as isize + dx).clamp(0, last_x) as usize;
                    let value = source[source_y * width + source_x];
                    if dilate {
                        if value > extreme {
                            extreme = value;
                        }
                    } else if value < extreme {
                        extreme = value;
                    }
                }
            }
            destination[row * width + column] = extreme;
        }
    }
    checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)
}

#[allow(clippy::too_many_arguments)]
fn morph_matte<E>(
    matte: &mut [f32],
    scratch: &mut [f32],
    width: usize,
    height: usize,
    operation: QualifierMorphOperation,
    shape: QualifierMorphShape,
    radius: usize,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), QualifierKeyerExecutionError<E>> {
    match operation {
        QualifierMorphOperation::Grow => {
            morph_extreme(
                matte, scratch, width, height, shape, radius, true, checkpoint,
            )?;
            matte.copy_from_slice(scratch);
        }
        QualifierMorphOperation::Shrink => {
            morph_extreme(
                matte, scratch, width, height, shape, radius, false, checkpoint,
            )?;
            matte.copy_from_slice(scratch);
        }
        QualifierMorphOperation::Opening => {
            // Erode then dilate.
            morph_extreme(
                matte, scratch, width, height, shape, radius, false, checkpoint,
            )?;
            morph_extreme(
                scratch, matte, width, height, shape, radius, true, checkpoint,
            )?;
        }
        QualifierMorphOperation::Closing => {
            // Dilate then erode.
            morph_extreme(
                matte, scratch, width, height, shape, radius, true, checkpoint,
            )?;
            morph_extreme(
                scratch, matte, width, height, shape, radius, false, checkpoint,
            )?;
        }
    }
    Ok(())
}

fn pixel_is_eligible(pixel: &[f32; 4]) -> bool {
    pixel[0].is_finite() && pixel[1].is_finite() && pixel[2].is_finite() && pixel[3] > 0.0
}

fn apply_tone_gains<E>(
    frame: &[[f32; 4]],
    matte: &mut [f32],
    width: usize,
    height: usize,
    keyer: &PreparedQualifierKeyer,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), QualifierKeyerExecutionError<E>> {
    for row in 0..height {
        checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)?;
        for column in 0..width {
            let index = row * width + column;
            let pixel = frame[index];
            if !pixel_is_eligible(&pixel) {
                // Ineligible pixels are forced back to 1.0 and never read their
                // RGB for tone weights.
                matte[index] = 1.0;
                continue;
            }
            let positive = [pixel[0].max(0.0), pixel[1].max(0.0), pixel[2].max(0.0)];
            let luminance = tone_map_positive(dot(positive, keyer.luminance_coefficients));
            let shadow_weight = 1.0 - smoothstep(0.0, 0.5, luminance);
            let highlight_weight = smoothstep(0.5, 1.0, luminance);
            let midtone_weight = 1.0 - shadow_weight - highlight_weight;
            let gain = keyer.shadow * shadow_weight
                + keyer.midtone * midtone_weight
                + keyer.highlight * highlight_weight;
            matte[index] = (matte[index] * gain).clamp(0.0, 1.0);
        }
    }
    Ok(())
}

fn apply_garbage_matte<E>(
    matte: &mut [f32],
    width: usize,
    height: usize,
    keyer: &PreparedQualifierKeyer,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), QualifierKeyerExecutionError<E>> {
    let [center_x, center_y] = keyer.garbage_matte_center;
    let half_width = keyer.garbage_matte_width / 2.0;
    let half_height = keyer.garbage_matte_height / 2.0;
    let (sin_theta, cos_theta) = keyer.garbage_matte_rotation_degrees.to_radians().sin_cos();
    let softness = keyer.garbage_matte_softness;
    let width_f = width as f32;
    let height_f = height as f32;
    let gate = |column: usize, row: usize| -> f32 {
        let u = (column as f32 + 0.5) / width_f;
        let v = (row as f32 + 0.5) / height_f;
        let dx = u - center_x;
        let dy = v - center_y;
        let lx = dx * cos_theta + dy * sin_theta;
        let ly = -dx * sin_theta + dy * cos_theta;
        let q = if half_width <= 0.0 || half_height <= 0.0 {
            f32::INFINITY
        } else {
            match keyer.garbage_matte_shape {
                QualifierGarbageMatteShape::Rectangle => {
                    (lx / half_width).abs().max((ly / half_height).abs())
                }
                QualifierGarbageMatteShape::Ellipse => {
                    let nx = lx / half_width;
                    let ny = ly / half_height;
                    (nx * nx + ny * ny).sqrt()
                }
                QualifierGarbageMatteShape::None => 1.0,
            }
        };
        let mut gate = 1.0 - smoothstep(1.0 - softness, 1.0 + softness, q);
        if keyer.garbage_matte_invert {
            gate = 1.0 - gate;
        }
        gate
    };
    for row in 0..height {
        checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)?;
        for column in 0..width {
            let index = row * width + column;
            matte[index] = (matte[index] * gate(column, row)).clamp(0.0, 1.0);
        }
    }
    Ok(())
}

/// Stage-B pre filter: mean of positive-clamped RGB over the in-bounds eligible
/// 3x3 neighbourhood (centre included), then `mix(original, mean, amount)`.
/// Row-major f32 accumulation order; ineligible neighbours never contribute.
fn prefiltered_rgb(
    frame: &[[f32; 4]],
    width: usize,
    height: usize,
    column: usize,
    row: usize,
    centre: &[f32; 4],
    amount: f32,
) -> [f32; 3] {
    let mut sums = [0.0_f32; 3];
    let mut count = 0_u32;
    for dy in -1_isize..=1 {
        let neighbour_row = row as isize + dy;
        if neighbour_row < 0 || neighbour_row >= height as isize {
            continue;
        }
        for dx in -1_isize..=1 {
            let neighbour_column = column as isize + dx;
            if neighbour_column < 0 || neighbour_column >= width as isize {
                continue;
            }
            let neighbour = &frame[neighbour_row as usize * width + neighbour_column as usize];
            if !pixel_is_eligible(neighbour) {
                continue;
            }
            let positive = [
                neighbour[0].max(0.0),
                neighbour[1].max(0.0),
                neighbour[2].max(0.0),
            ];
            for channel in 0..3 {
                sums[channel] += positive[channel];
            }
            count += 1;
        }
    }
    let count = count as f32;
    let mut blended = [0.0_f32; 3];
    for channel in 0..3 {
        let mean = sums[channel] / count;
        blended[channel] = centre[channel] * (1.0 - amount) + mean * amount;
    }
    blended
}

/// Stage-B post filter: 3x3 joint-bilateral average of the toned matte using
/// the original source RGB as guide. Centre included; ineligible neighbours
/// never contribute and an ineligible centre is left at its forced matte.
/// Row-major f32 accumulation order, then `mix(m, m_guided, amount)`.
#[allow(clippy::too_many_arguments)]
fn joint_bilateral_matte<E>(
    frame: &[[f32; 4]],
    matte: &mut [f32],
    guided: &mut [f32],
    width: usize,
    height: usize,
    amount: f32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), QualifierKeyerExecutionError<E>> {
    let denominator = 2.0 * POST_FILTER_GUIDE_SIGMA * POST_FILTER_GUIDE_SIGMA;
    for row in 0..height {
        checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)?;
        for column in 0..width {
            let index = row * width + column;
            let centre = frame[index];
            if !pixel_is_eligible(&centre) {
                guided[index] = matte[index];
                continue;
            }
            let mut weight_sum = 0.0_f32;
            let mut matte_sum = 0.0_f32;
            for dy in -1_isize..=1 {
                let neighbour_row = row as isize + dy;
                if neighbour_row < 0 || neighbour_row >= height as isize {
                    continue;
                }
                for dx in -1_isize..=1 {
                    let neighbour_column = column as isize + dx;
                    if neighbour_column < 0 || neighbour_column >= width as isize {
                        continue;
                    }
                    let neighbour_index =
                        neighbour_row as usize * width + neighbour_column as usize;
                    let neighbour = frame[neighbour_index];
                    if !pixel_is_eligible(&neighbour) {
                        continue;
                    }
                    let red = neighbour[0] - centre[0];
                    let green = neighbour[1] - centre[1];
                    let blue = neighbour[2] - centre[2];
                    let squared_distance = red * red + green * green + blue * blue;
                    let weight = (-squared_distance / denominator).exp();
                    weight_sum += weight;
                    matte_sum += weight * matte[neighbour_index];
                }
            }
            let guided_matte = matte_sum / weight_sum;
            guided[index] = matte[index] * (1.0 - amount) + guided_matte * amount;
        }
    }
    matte.copy_from_slice(guided);
    checkpoint().map_err(QualifierKeyerExecutionError::Checkpoint)
}

fn normalized_rgb_coordinate(rgb: [f32; 3]) -> [f32; 3] {
    let positive = rgb.map(|channel| channel.max(0.0));
    let peak = positive.into_iter().fold(0.0_f32, f32::max);
    let scale = 1.0 + peak;
    positive.map(|channel| channel / scale)
}

fn rgb_hue_saturation(rgb: [f32; 3]) -> (f32, f32) {
    let maximum = rgb.into_iter().fold(f32::NEG_INFINITY, f32::max);
    let minimum = rgb.into_iter().fold(f32::INFINITY, f32::min);
    let chroma = maximum - minimum;
    if chroma <= f32::EPSILON || maximum <= f32::EPSILON {
        return (0.0, 0.0);
    }
    let sector = if maximum == rgb[0] {
        positive_mod((rgb[1] - rgb[2]) / chroma, 6.0)
    } else if maximum == rgb[1] {
        (rgb[2] - rgb[0]) / chroma + 2.0
    } else {
        (rgb[0] - rgb[1]) / chroma + 4.0
    };
    (sector / 6.0, (chroma / maximum).clamp(0.0, 1.0))
}

fn range_matte(value: f32, low: f32, high: f32, softness: f32) -> f32 {
    if softness == 0.0 {
        return f32::from((low..=high).contains(&value));
    }
    smoothstep(low - softness, low, value) * (1.0 - smoothstep(high, high + softness, value))
}

fn circular_distance(left: f32, right: f32) -> f32 {
    let distance = (left - right).abs();
    distance.min(1.0 - distance)
}

fn tone_map_positive(value: f32) -> f32 {
    let value = value.max(0.0);
    value / (1.0 + value)
}

fn positive_mod(value: f32, modulus: f32) -> f32 {
    value - (value / modulus).floor() * modulus
}

fn dot(left: [f32; 3], right: [f32; 3]) -> f32 {
    left[0] * right[0] + left[1] * right[1] + left[2] * right[2]
}

fn smoothstep(edge0: f32, edge1: f32, value: f32) -> f32 {
    if edge1 <= edge0 {
        return f32::from(value >= edge1);
    }
    let t = ((value - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PreparedQualifier, QualifierAuthoring};
    use mondrian_core::automation::{QualifierSample, QualifierSampleSet};

    const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;

    fn prepared(options: QualifierKeyerOptions<'_>) -> PreparedQualifierKeyer {
        PreparedQualifierKeyer::new(options, WS).expect("valid keyer options")
    }

    fn run(keyer: &PreparedQualifierKeyer, pixels: &mut [[f32; 4]], width: usize, height: usize) {
        apply_qualifier_keyer_rgba_f32_controlled(pixels, width, height, keyer, &mut || {
            Ok::<(), ()>(())
        })
        .expect("kernel execution");
    }

    fn alphas(pixels: &[[f32; 4]]) -> Vec<f32> {
        pixels.iter().map(|pixel| pixel[3]).collect()
    }

    fn origin_samples() -> QualifierSampleSet {
        QualifierSampleSet::new(vec![QualifierSample::new(
            [0.0, 0.0, 0.0],
            QualifierSampleOperation::Include,
        )])
        .expect("origin include sample")
    }

    /// Gray RGB whose normalized 3D coordinate sits at distance `d` from the
    /// origin sample (the coordinate sphere has radius `d / sqrt(3)`).
    fn gray_for_smoothstep(value: f32) -> [f32; 3] {
        let target = f64::from(value).clamp(0.0, 1.0);
        let (mut low, mut high) = (0.0_f64, 1.0_f64);
        for _ in 0..80 {
            let mid = (low + high) * 0.5;
            let sample = mid * mid * (3.0 - 2.0 * mid);
            if sample < target {
                low = mid;
            } else {
                high = mid;
            }
        }
        let distance = (low + high) * 0.5;
        let coordinate = (distance / 3.0_f64.sqrt()) as f32;
        let channel = coordinate / (1.0 - coordinate);
        [channel, channel, channel]
    }

    /// Gray RGB for which the 3D origin-sample selection returns `raw`.
    fn gray_for_raw(raw: f32) -> [f32; 3] {
        gray_for_smoothstep(1.0 - raw)
    }

    /// Gray RGB whose tone-mapped Rec.709 luminance equals `y`.
    fn gray_for_tone(y: f32) -> [f32; 3] {
        let coefficients = WS.luminance_coefficients();
        let sum = coefficients.iter().sum::<f32>();
        let luma = y / (1.0 - y);
        let channel = luma / sum;
        [channel, channel, channel]
    }

    fn three_d_options<'a>(samples: &'a QualifierSampleSet) -> QualifierKeyerOptions<'a> {
        QualifierKeyerOptions {
            mode: QualifierMode::ThreeDimensional,
            samples: Some(samples),
            three_d_tolerance: 0.0,
            three_d_softness: 1.0,
            invert: false,
            ..QualifierKeyerOptions::default()
        }
    }

    fn luma_binary_options() -> QualifierKeyerOptions<'static> {
        QualifierKeyerOptions {
            use_hue: false,
            use_saturation: false,
            use_luminance: true,
            luminance_low: 0.4,
            luminance_high: 1.0,
            luminance_softness: 0.0,
            invert: false,
            ..QualifierKeyerOptions::default()
        }
    }

    fn binary_pixels(bits: &[u8]) -> Vec<[f32; 4]> {
        bits.iter()
            .map(|bit| {
                let value = if *bit == 0 { 0.0 } else { 1.0 };
                [value, value, value, 1.0]
            })
            .collect()
    }

    fn bits_from_alphas(alphas: &[f32]) -> Vec<u8> {
        alphas.iter().map(|alpha| u8::from(*alpha > 0.5)).collect()
    }

    fn kernel_alphas(
        options: QualifierKeyerOptions<'_>,
        frame: &[[f32; 4]],
        width: usize,
        height: usize,
    ) -> Vec<f32> {
        let mut pixels = frame.to_vec();
        run(&prepared(options), &mut pixels, width, height);
        alphas(&pixels)
    }

    fn assert_alphas_close(actual: &[f32], expected: &[f32], tolerance: f32) {
        assert_eq!(actual.len(), expected.len());
        for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
            assert!(
                (actual - expected).abs() <= tolerance,
                "alpha {index}: actual {actual}, expected {expected} (tolerance {tolerance})"
            );
        }
    }

    fn test_pixel_is_eligible(pixel: &[f32; 4]) -> bool {
        pixel[0].is_finite() && pixel[1].is_finite() && pixel[2].is_finite() && pixel[3] > 0.0
    }

    fn reference_tone_gain(keyer: &PreparedQualifierKeyer, rgb: [f32; 3]) -> f32 {
        let positive = rgb.map(|channel| channel.max(0.0));
        let luminance = tone_map_positive(dot(positive, keyer.luminance_coefficients));
        let shadow_weight = 1.0 - smoothstep(0.0, 0.5, luminance);
        let highlight_weight = smoothstep(0.5, 1.0, luminance);
        let midtone_weight = 1.0 - shadow_weight - highlight_weight;
        keyer.shadow * shadow_weight
            + keyer.midtone * midtone_weight
            + keyer.highlight * highlight_weight
    }

    /// Independent test-side oracle for the documented pre-filter: in-bounds
    /// eligible 3x3 arithmetic mean of positive-clamped RGB, f32 row-major sum,
    /// original-mean mix for selection only, then original-RGB tone gains.
    fn reference_prefilter_mattes(
        keyer: &PreparedQualifierKeyer,
        frame: &[[f32; 4]],
        width: usize,
        height: usize,
        amount: f32,
    ) -> Vec<f32> {
        let mut result = vec![0.0_f32; width * height];
        for row in 0..height {
            for column in 0..width {
                let index = row * width + column;
                let centre = frame[index];
                if !test_pixel_is_eligible(&centre) {
                    result[index] = 1.0;
                    continue;
                }
                let mut sums = [0.0_f32; 3];
                let mut count = 0_u32;
                for dy in -1_isize..=1 {
                    let neighbour_row = row as isize + dy;
                    if neighbour_row < 0 || neighbour_row >= height as isize {
                        continue;
                    }
                    for dx in -1_isize..=1 {
                        let neighbour_column = column as isize + dx;
                        if neighbour_column < 0 || neighbour_column >= width as isize {
                            continue;
                        }
                        let neighbour =
                            frame[neighbour_row as usize * width + neighbour_column as usize];
                        if !test_pixel_is_eligible(&neighbour) {
                            continue;
                        }
                        for channel in 0..3 {
                            sums[channel] += neighbour[channel].max(0.0);
                        }
                        count += 1;
                    }
                }
                let count = count as f32;
                let mut selection_rgb = [0.0_f32; 3];
                for channel in 0..3 {
                    let mean = sums[channel] / count;
                    selection_rgb[channel] = centre[channel] * (1.0 - amount) + mean * amount;
                }
                let raw = keyer.raw_matte(selection_rgb);
                let mut matte = if keyer.invert() { 1.0 - raw } else { raw };
                matte = (matte * reference_tone_gain(keyer, [centre[0], centre[1], centre[2]]))
                    .clamp(0.0, 1.0);
                result[index] = matte;
            }
        }
        result
    }

    /// Independent test-side oracle for the documented post-filter: 3x3
    /// joint-bilateral average of already-toned mattes using original source
    /// RGB as guide, sigma 0.1, in-bounds eligible neighbours only.
    fn reference_postfilter_mattes(
        staged: &[f32],
        frame: &[[f32; 4]],
        width: usize,
        height: usize,
        amount: f32,
    ) -> Vec<f32> {
        let denominator = 2.0 * 0.1_f32 * 0.1_f32;
        let mut result = vec![0.0_f32; width * height];
        for row in 0..height {
            for column in 0..width {
                let index = row * width + column;
                let centre = frame[index];
                if !test_pixel_is_eligible(&centre) {
                    result[index] = staged[index];
                    continue;
                }
                let mut weight_sum = 0.0_f32;
                let mut matte_sum = 0.0_f32;
                for dy in -1_isize..=1 {
                    let neighbour_row = row as isize + dy;
                    if neighbour_row < 0 || neighbour_row >= height as isize {
                        continue;
                    }
                    for dx in -1_isize..=1 {
                        let neighbour_column = column as isize + dx;
                        if neighbour_column < 0 || neighbour_column >= width as isize {
                            continue;
                        }
                        let neighbour_index =
                            neighbour_row as usize * width + neighbour_column as usize;
                        let neighbour = frame[neighbour_index];
                        if !test_pixel_is_eligible(&neighbour) {
                            continue;
                        }
                        let red = neighbour[0] - centre[0];
                        let green = neighbour[1] - centre[1];
                        let blue = neighbour[2] - centre[2];
                        let squared_distance = red * red + green * green + blue * blue;
                        let weight = (-squared_distance / denominator).exp();
                        weight_sum += weight;
                        matte_sum += weight * staged[neighbour_index];
                    }
                }
                let guided = matte_sum / weight_sum;
                result[index] = staged[index] * (1.0 - amount) + guided * amount;
            }
        }
        result
    }

    #[test]
    fn hsl_raw_selection_matches_legacy_for_all_use_true() {
        for alternate in [false, true] {
            let options = if alternate {
                QualifierKeyerOptions {
                    hue_center_degrees: 300.0,
                    hue_width_degrees: 300.0,
                    hue_softness_degrees: 90.0,
                    saturation_low: 0.7,
                    saturation_high: 0.25,
                    saturation_softness: 0.3,
                    luminance_low: 0.8,
                    luminance_high: 0.2,
                    luminance_softness: 0.2,
                    ..QualifierKeyerOptions::default()
                }
            } else {
                QualifierKeyerOptions::default()
            };
            let fresh = prepared(options);
            let legacy = PreparedQualifier::new(
                QualifierAuthoring {
                    mode: crate::QualifierMode::Hsl,
                    hue_center_degrees: options.hue_center_degrees,
                    hue_width_degrees: options.hue_width_degrees,
                    hue_softness_degrees: options.hue_softness_degrees,
                    saturation_low: options.saturation_low,
                    saturation_high: options.saturation_high,
                    saturation_softness: options.saturation_softness,
                    luminance_low: options.luminance_low,
                    luminance_high: options.luminance_high,
                    luminance_softness: options.luminance_softness,
                    samples: None,
                    three_d_tolerance: options.three_d_tolerance,
                    three_d_softness: options.three_d_softness,
                    denoise_radius: 0,
                    blur_radius: 0.0,
                    clean_black: 0.0,
                    clean_white: 0.0,
                },
                WS,
            )
            .expect("legacy qualifier");
            for rgb in [
                [0.0, 1.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0],
                [0.2, 0.5, 0.8],
                [1.0, 1.0, 1.0],
                [0.0, 0.0, 0.0],
                [-0.25, 4.0, 0.15],
                [4.0, -0.5, 0.2],
                [0.9, 0.9, 0.1],
                [0.3, 0.31, 0.3],
                [0.05, 0.2, 0.05],
            ] {
                assert_eq!(
                    fresh.raw_matte(rgb).to_bits(),
                    legacy.raw_matte(rgb).to_bits(),
                    "raw HSL selection differs for {rgb:?} (alternate={alternate})"
                );
            }
        }
    }

    #[test]
    fn use_flags_replace_disabled_axes_and_all_off_selects_nothing() {
        let green = [0.0, 1.0, 0.0];
        let red = [1.0, 0.0, 0.0];
        let low_saturation_green = [0.3, 0.31, 0.3];
        let options = QualifierKeyerOptions::default();
        let all = prepared(options);
        assert!(all.raw_matte(green) > 0.99);
        assert!(all.raw_matte(red) < 0.01);
        assert!(all.raw_matte(low_saturation_green) < 0.01);

        let hue_off = prepared(QualifierKeyerOptions { use_hue: false, ..options });
        assert!(
            hue_off.raw_matte(red) > 0.99,
            "red passes with hue disabled"
        );
        let saturation_off = prepared(QualifierKeyerOptions { use_saturation: false, ..options });
        assert!(saturation_off.raw_matte(low_saturation_green) > 0.99);

        let capped = QualifierKeyerOptions {
            luminance_high: 0.2,
            luminance_softness: 0.05,
            ..options
        };
        assert!(prepared(capped).raw_matte(green) < 0.01);
        let luminance_off = prepared(QualifierKeyerOptions { use_luminance: false, ..capped });
        assert!(luminance_off.raw_matte(green) > 0.99);

        let all_off = prepared(QualifierKeyerOptions {
            use_hue: false,
            use_saturation: false,
            use_luminance: false,
            ..options
        });
        for rgb in [
            green,
            red,
            low_saturation_green,
            [0.5, 0.5, 0.5],
            [3.0, -1.0, 0.2],
        ] {
            assert_eq!(all_off.raw_matte(rgb), 0.0);
        }
        // Fresh default invert=true with all axes off retains everything; with
        // invert=false it selects nothing.
        let mut pixels = binary_pixels(&[1, 1, 1, 1]);
        let mut default_invert = pixels.clone();
        run(&all_off, &mut default_invert, 4, 1);
        assert!(alphas(&default_invert).iter().all(|alpha| *alpha == 1.0));
        let all_off_no_invert = prepared(QualifierKeyerOptions {
            use_hue: false,
            use_saturation: false,
            use_luminance: false,
            invert: false,
            ..options
        });
        run(&all_off_no_invert, &mut pixels, 4, 1);
        assert!(alphas(&pixels).iter().all(|alpha| *alpha == 0.0));
    }

    #[test]
    fn three_dimensional_raw_matches_legacy_and_ignores_hsl_use_flags() {
        let samples = QualifierSampleSet::new(vec![
            QualifierSample::new([0.0, 1.0, 0.0], QualifierSampleOperation::Include),
            QualifierSample::new([1.0, 0.0, 0.0], QualifierSampleOperation::Exclude),
            QualifierSample::new([0.1, 0.8, 0.2], QualifierSampleOperation::Include),
        ])
        .expect("samples");
        let options = QualifierKeyerOptions {
            mode: QualifierMode::ThreeDimensional,
            samples: Some(&samples),
            three_d_tolerance: 0.2,
            three_d_softness: 0.15,
            ..QualifierKeyerOptions::default()
        };
        let fresh = prepared(options);
        let legacy = PreparedQualifier::new(
            QualifierAuthoring {
                mode: crate::QualifierMode::ThreeDimensional,
                hue_center_degrees: 120.0,
                hue_width_degrees: 80.0,
                hue_softness_degrees: 20.0,
                saturation_low: 0.2,
                saturation_high: 1.0,
                saturation_softness: 0.1,
                luminance_low: 0.0,
                luminance_high: 1.0,
                luminance_softness: 0.1,
                samples: Some(&samples),
                three_d_tolerance: 0.2,
                three_d_softness: 0.15,
                denoise_radius: 0,
                blur_radius: 0.0,
                clean_black: 0.0,
                clean_white: 0.0,
            },
            WS,
        )
        .expect("legacy 3D qualifier");
        for rgb in [
            [0.0, 1.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.1, 0.8, 0.2],
            [0.3, 0.4, 0.5],
            [0.0, 0.0, 0.0],
            [-0.5, 2.0, 0.25],
        ] {
            assert_eq!(
                fresh.raw_matte(rgb).to_bits(),
                legacy.raw_matte(rgb).to_bits(),
                "3D raw selection differs for {rgb:?}"
            );
        }
        let flags_off = prepared(QualifierKeyerOptions {
            use_hue: false,
            use_saturation: false,
            use_luminance: false,
            ..options
        });
        for rgb in [[0.0, 1.0, 0.0], [0.3, 0.4, 0.5], [0.1, 0.8, 0.2]] {
            assert_eq!(
                fresh.raw_matte(rgb).to_bits(),
                flags_off.raw_matte(rgb).to_bits(),
                "3D ignores HSL use flags"
            );
        }

        let missing = PreparedQualifierKeyer::new(
            QualifierKeyerOptions {
                mode: QualifierMode::ThreeDimensional,
                ..QualifierKeyerOptions::default()
            },
            WS,
        );
        assert!(matches!(
            missing,
            Err(QualifierKeyerError::InvalidParameter { parameter: "samples", .. })
        ));
        let invalid: QualifierSampleSet = serde_json::from_value(serde_json::json!([
            {"rgb": [2.0, 0.0, 0.0], "operation": "include"}
        ]))
        .expect("tampered sample set deserializes");
        let rejected = PreparedQualifierKeyer::new(
            QualifierKeyerOptions {
                mode: QualifierMode::ThreeDimensional,
                samples: Some(&invalid),
                ..QualifierKeyerOptions::default()
            },
            WS,
        );
        assert!(matches!(
            rejected,
            Err(QualifierKeyerError::InvalidParameter { parameter: "samples", .. })
        ));
    }

    #[test]
    fn fresh_default_keys_green_and_invert_runs_before_finesse() {
        let green = [0.0, 1.0, 0.0, 1.0];
        let red = [1.0, 0.0, 0.0, 1.0];
        let white = [1.0, 1.0, 1.0, 1.0];
        let black = [0.0, 0.0, 0.0, 1.0];
        let keyer = prepared(QualifierKeyerOptions::default());
        let mut pixels = vec![green, red, white, black];
        run(&keyer, &mut pixels, 4, 1);
        assert!(pixels[0][3] < 1.0e-6, "default fresh keys green out");
        assert_eq!(pixels[1][3], 1.0, "default fresh retains red");
        assert_eq!(pixels[2][3], 1.0);
        assert_eq!(pixels[3][3], 1.0);
        assert_eq!(&pixels[0][..3], &[0.0; 3], "AlphaMask writes canonical RGB");

        // The legacy default (invert=false, smoothstep clean) keeps green; the
        // fresh default is explicitly the opposite.
        let mut no_invert = vec![green, red];
        run(
            &prepared(QualifierKeyerOptions { invert: false, ..QualifierKeyerOptions::default() }),
            &mut no_invert,
            2,
            1,
        );
        assert!(no_invert[0][3] > 0.99);
        assert!(no_invert[1][3] < 0.01);

        // Invert is applied before finesse. Red has raw 0, so invert=true makes
        // it 1 and a clean-black of 0.4 leaves it at 1; an inversion after
        // finesse would have produced 0.
        let mut clean_red = vec![red];
        run(
            &prepared(QualifierKeyerOptions {
                clean_black: 0.4,
                ..QualifierKeyerOptions::default()
            }),
            &mut clean_red,
            1,
            1,
        );
        assert_eq!(clean_red[0][3], 1.0);
        let mut clean_green = vec![green];
        run(
            &prepared(QualifierKeyerOptions {
                clean_black: 0.4,
                ..QualifierKeyerOptions::default()
            }),
            &mut clean_green,
            1,
            1,
        );
        assert_eq!(clean_green[0][3], 0.0);
    }

    #[test]
    fn ineligible_pixels_are_forced_to_one_and_never_seed_transparency() {
        let red = [1.0, 0.0, 0.0, 1.0];
        // The zero-alpha centre would select red (raw 0) if it were eligible;
        // ineligible gating forces matte 1 before spatial passes so it never
        // seeds transparency into its red neighbourhood.
        let pixels = vec![red, red, [0.0, 1.0, 0.0, 0.0], red, red];
        let preview_keyer = prepared(QualifierKeyerOptions {
            invert: false,
            blur_radius: 3.0,
            matte_preview: true,
            ..QualifierKeyerOptions::default()
        });
        let mut preview = pixels.clone();
        run(&preview_keyer, &mut preview, 5, 1);
        assert_eq!(preview[2][0], 1.0, "preview shows the forced 1");
        assert_eq!(preview[2][3], 1.0);
        assert!(
            preview[1][0] > 0.001,
            "the forced 1 must bleed through blur rather than a zero seed"
        );

        let plain_keyer = prepared(QualifierKeyerOptions {
            invert: false,
            blur_radius: 3.0,
            ..QualifierKeyerOptions::default()
        });
        let mut plain = pixels.clone();
        run(&plain_keyer, &mut plain, 5, 1);
        assert_eq!(
            plain[2][3], 1.0,
            "the AlphaMask carries the forced matte; the following Mask applies zero coverage once"
        );
        assert!(plain[1][3] > 0.0 && plain[1][3] < 1.0);

        // Non-finite RGB is never read for selection or tone weights; both
        // AlphaMask mattes stay at the forced 1.0. The following Mask applies
        // coverage, so zero coverage ends at alpha 0 and positive coverage
        // gives `clamp(a) * 1`.
        let mut bad = vec![[f32::NAN, 0.3, 0.2, 0.0], [f32::INFINITY, 0.3, 0.2, 0.5]];
        let mut bad_preview = bad.clone();
        run(
            &prepared(QualifierKeyerOptions {
                matte_preview: true,
                ..QualifierKeyerOptions::default()
            }),
            &mut bad_preview,
            2,
            1,
        );
        assert!(bad_preview.iter().all(|pixel| pixel[0] == 1.0 && pixel[3] == 1.0));
        run(&prepared(QualifierKeyerOptions::default()), &mut bad, 2, 1);
        assert_eq!(bad[0][3], 1.0);
        assert_eq!(bad[1][3], 1.0);
        assert_eq!(bad[0][..3], [0.0; 3]);
    }

    #[test]
    fn clean_and_clip_follow_normative_order_and_neutral_defaults() {
        let samples = origin_samples();
        let base = prepared(three_d_options(&samples));
        let pixel = |raw: f32| {
            let rgb = gray_for_raw(raw);
            [rgb[0], rgb[1], rgb[2], 1.0]
        };
        let alpha_for = |options: QualifierKeyerOptions<'_>, source: [f32; 4]| -> f32 {
            let keyer = prepared(options);
            let mut pixels = vec![source];
            run(&keyer, &mut pixels, 1, 1);
            pixels[0][3]
        };
        let base_options = three_d_options(&samples);

        // Defaults are exact identity.
        for raw in [0.0, 0.25, 0.5, 0.9, 1.0] {
            let source = pixel(raw);
            let expected = base.raw_matte([source[0], source[1], source[2]]);
            assert_eq!(
                alpha_for(base_options, source),
                expected,
                "default identity raw={raw}"
            );
        }

        // Clean black: (m - cb)/(1 - cb). Endpoint 0.49 is inclusive.
        let source = pixel(0.5);
        let m0 = base.raw_matte([source[0], source[1], source[2]]);
        let expected = ((m0 - 0.25) / 0.75).clamp(0.0, 1.0);
        let actual = alpha_for(
            QualifierKeyerOptions { clean_black: 0.25, ..base_options },
            source,
        );
        assert!(
            (actual - expected).abs() < 1.0e-6,
            "clean black: {actual} vs {expected}"
        );
        let cb_endpoint = alpha_for(
            QualifierKeyerOptions { clean_black: 0.49, ..base_options },
            source,
        );
        assert!((cb_endpoint - (m0 - 0.49) / 0.51).abs() < 1.0e-6);

        // Clean white: m/(1 - cw).
        let expected = (m0 / 0.75).clamp(0.0, 1.0);
        let actual = alpha_for(
            QualifierKeyerOptions { clean_white: 0.25, ..base_options },
            source,
        );
        assert!(
            (actual - expected).abs() < 1.0e-6,
            "clean white: {actual} vs {expected}"
        );
        let cw_endpoint = alpha_for(
            QualifierKeyerOptions { clean_white: 0.49, ..base_options },
            source,
        );
        assert!((cw_endpoint - (m0 / 0.51).min(1.0)).abs() < 1.0e-6);

        // Black clip: m * (1 - b), with b = black_clip / 100.
        let actual = alpha_for(
            QualifierKeyerOptions { black_clip: 50.0, ..base_options },
            source,
        );
        assert!((actual - m0 * 0.5).abs() < 1.0e-6, "black clip: {actual}");
        let black_endpoint = alpha_for(
            QualifierKeyerOptions { black_clip: 100.0, ..base_options },
            source,
        );
        assert_eq!(black_endpoint, 0.0, "black clip 100 removes all matte");

        // White clip: m / w; w=0 maps m>0 to 1; 0/0 stays 0.
        let source_quarter = pixel(0.25);
        let q0 = base.raw_matte([source_quarter[0], source_quarter[1], source_quarter[2]]);
        let actual = alpha_for(
            QualifierKeyerOptions { white_clip: 50.0, ..base_options },
            source_quarter,
        );
        assert!(
            (actual - (q0 / 0.5).min(1.0)).abs() < 1.0e-6,
            "white clip: {actual}"
        );
        let zero_clip_positive = alpha_for(
            QualifierKeyerOptions { white_clip: 0.0, ..base_options },
            source_quarter,
        );
        assert_eq!(
            zero_clip_positive, 1.0,
            "white clip 0 maps any positive matte to 1"
        );
        let all_off_zero = QualifierKeyerOptions {
            use_hue: false,
            use_saturation: false,
            use_luminance: false,
            invert: false,
            white_clip: 0.0,
            ..QualifierKeyerOptions::default()
        };
        let mut zero_pixels = vec![[0.5, 0.5, 0.5, 1.0]];
        run(&prepared(all_off_zero), &mut zero_pixels, 1, 1);
        assert_eq!(
            zero_pixels[0][3], 0.0,
            "white clip 0 keeps an exact zero at 0"
        );
        let mut positive_pixels = vec![[0.5, 0.5, 0.5, 1.0]];
        run(
            &prepared(QualifierKeyerOptions { invert: true, ..all_off_zero }),
            &mut positive_pixels,
            1,
            1,
        );
        assert_eq!(positive_pixels[0][3], 1.0);
        assert_eq!(
            alpha_for(
                QualifierKeyerOptions { white_clip: 100.0, ..base_options },
                source
            ),
            m0,
            "white clip default 100 is identity"
        );

        // Fixed combination proves the clean/clip order: clean black, clean
        // white, black clip, then white clip.
        let source = pixel(0.3);
        let m0 = base.raw_matte([source[0], source[1], source[2]]);
        let mut expected = ((m0 - 0.2) / 0.8).clamp(0.0, 1.0);
        expected = (expected / 0.7).clamp(0.0, 1.0);
        expected = (expected * 0.8).clamp(0.0, 1.0);
        expected = (expected / 0.4).clamp(0.0, 1.0);
        let actual = alpha_for(
            QualifierKeyerOptions {
                clean_black: 0.2,
                clean_white: 0.3,
                black_clip: 20.0,
                white_clip: 40.0,
                ..base_options
            },
            source,
        );
        assert!(
            (actual - expected).abs() < 1.0e-6,
            "clean/clip order: {actual} vs {expected} (m0={m0})"
        );
    }

    fn reference_blur(matte: &[f32], width: usize, height: usize, blur_radius: f32) -> Vec<f32> {
        let kernel = crate::adjustment::gaussian_fractional_box_kernel(blur_radius);
        let radius = kernel.whole_radius as i64;
        let edge_weight = f64::from(kernel.edge_weight);
        let normalization =
            1.0 / (radius.saturating_mul(2).saturating_add(1) as f64 + 2.0 * edge_weight);
        let axis = |source: &[f32], horizontal: bool| -> Vec<f32> {
            let mut destination = vec![0.0_f32; source.len()];
            let (line_count, line_len, stride, line_step) = if horizontal {
                (height, width, 1_usize, width)
            } else {
                (width, height, width, 1_usize)
            };
            let last = (line_len - 1) as i64;
            for line in 0..line_count {
                let line_start = line * line_step;
                for position in 0..line_len {
                    let mut sum = 0.0_f64;
                    for offset in -radius..=radius {
                        let sample = (position as i64 + offset).clamp(0, last) as usize;
                        sum += f64::from(source[line_start + sample * stride]);
                    }
                    let left = (position as i64 - radius - 1).clamp(0, last) as usize;
                    let right = (position as i64 + radius + 1).clamp(0, last) as usize;
                    let weighted = sum
                        + f64::from(source[line_start + left * stride]) * edge_weight
                        + f64::from(source[line_start + right * stride]) * edge_weight;
                    destination[line_start + position * stride] = (weighted * normalization) as f32;
                }
            }
            destination
        };
        let mut current = matte.to_vec();
        for _ in 0..3 {
            current = axis(&current, true);
            current = axis(&current, false);
        }
        current
    }

    #[test]
    fn blur_radius_broadens_a_step_with_three_passes_and_identity_at_zero() {
        let keyer = prepared(luma_binary_options());
        let bits: Vec<u8> = (0..12).map(|index| u8::from(index >= 6)).collect();
        let source = binary_pixels(&bits);
        let mut identity = source.clone();
        run(&keyer, &mut identity, 12, 1);
        let identity_alphas = alphas(&identity);
        for (index, alpha) in identity_alphas.iter().enumerate() {
            assert_eq!(
                *alpha,
                f32::from(bits[index]),
                "radius 0 identity at {index}"
            );
        }
        let reference = reference_blur(&identity_alphas, 12, 1, 3.0);
        let blur_keyer =
            prepared(QualifierKeyerOptions { blur_radius: 3.0, ..luma_binary_options() });
        let mut blurred = source.clone();
        run(&blur_keyer, &mut blurred, 12, 1);
        let blurred_alphas = alphas(&blurred);
        for (index, (actual, expected)) in blurred_alphas.iter().zip(reference.iter()).enumerate() {
            assert!(
                (actual - expected).abs() < 1.0e-5,
                "blur pixel {index}: {actual} vs {expected}"
            );
        }
        assert!(blurred_alphas.iter().all(|alpha| (0.0..=1.0).contains(alpha)));
        assert!(
            blurred_alphas[5] > 0.0,
            "blur broadens a step into the left side"
        );
        assert!(
            blurred_alphas[6] < 1.0,
            "blur broadens a step into the right side"
        );
        for (index, (actual, expected)) in blurred_alphas.iter().zip(reference.iter()).enumerate() {
            assert!(
                (actual - expected).abs() < 1.0e-5,
                "blur repeat {index}: {actual} vs {expected}"
            );
        }

        // Two-dimensional reference check with clamping at both axes.
        let (width, height) = (7_usize, 5_usize);
        let pattern: Vec<u8> = (0..width * height)
            .map(|index| u8::from((index * 5 + index / width) % 3 == 0 || index % 7 == 0))
            .collect();
        let mut source = binary_pixels(&pattern);
        run(&keyer, &mut source, width, height);
        let base_alphas = alphas(&source);
        let reference = reference_blur(&base_alphas, width, height, 2.0);
        let blur_keyer =
            prepared(QualifierKeyerOptions { blur_radius: 2.0, ..luma_binary_options() });
        let mut blurred = binary_pixels(&pattern);
        run(&blur_keyer, &mut blurred, width, height);
        for (index, (actual, expected)) in alphas(&blurred).iter().zip(reference.iter()).enumerate()
        {
            assert!(
                (actual - expected).abs() < 1.0e-5,
                "2D blur pixel {index}: {actual} vs {expected}"
            );
        }

        // The maximum authored radius runs three clamped passes and stays
        // bit-close to the independent direct-sum reference; a uniform matte
        // is unchanged by any radius.
        let mut maximum = binary_pixels(&pattern);
        run(
            &prepared(QualifierKeyerOptions {
                blur_radius: MAX_QUALIFIER_KEYER_BLUR_RADIUS,
                ..luma_binary_options()
            }),
            &mut maximum,
            width,
            height,
        );
        let reference =
            reference_blur(&base_alphas, width, height, MAX_QUALIFIER_KEYER_BLUR_RADIUS);
        for (index, (actual, expected)) in alphas(&maximum).iter().zip(reference.iter()).enumerate()
        {
            assert!(
                (actual - expected).abs() < 1.0e-4,
                "blur 2000 pixel {index}: {actual} vs {expected}"
            );
        }
        let mut uniform = vec![[1.0_f32, 1.0, 1.0, 1.0]; width * height];
        run(
            &prepared(QualifierKeyerOptions {
                blur_radius: MAX_QUALIFIER_KEYER_BLUR_RADIUS,
                ..luma_binary_options()
            }),
            &mut uniform,
            width,
            height,
        );
        assert!(alphas(&uniform).iter().all(|alpha| (*alpha - 1.0).abs() < 1.0e-5));
    }

    #[test]
    fn in_out_ratio_raises_or_lowers_midtones_and_fixes_extremes() {
        let samples = origin_samples();
        let base_options = three_d_options(&samples);
        let base = prepared(base_options);
        let alpha_for = |ratio: f32, raw: f32| -> f32 {
            let rgb = gray_for_raw(raw);
            let mut pixels = vec![[rgb[0], rgb[1], rgb[2], 1.0]];
            run(
                &prepared(QualifierKeyerOptions { in_out_ratio: ratio, ..base_options }),
                &mut pixels,
                1,
                1,
            );
            pixels[0][3]
        };
        for raw in [0.0, 0.1, 0.25, 0.5, 0.75, 1.0] {
            let rgb = gray_for_raw(raw);
            let m0 = base.raw_matte(rgb);
            assert_eq!(alpha_for(0.0, raw), m0, "ratio 0 identity");
            let positive = (m0 + 4.0 * m0 * (1.0 - m0)).clamp(0.0, 1.0);
            let half = (m0 + 2.0 * m0 * (1.0 - m0)).clamp(0.0, 1.0);
            let negative = (m0 - 4.0 * m0 * (1.0 - m0)).clamp(0.0, 1.0);
            assert!(
                (alpha_for(100.0, raw) - positive).abs() < 1.0e-6,
                "ratio +100 raw={raw}"
            );
            assert!(
                (alpha_for(50.0, raw) - half).abs() < 1.0e-6,
                "ratio +50 raw={raw}"
            );
            assert!(
                (alpha_for(-100.0, raw) - negative).abs() < 1.0e-6,
                "ratio -100 raw={raw}"
            );
            if raw == 0.0 {
                assert!(
                    alpha_for(100.0, raw) < 1.0e-4,
                    "ratio keeps a near-zero matte near zero"
                );
            }
            if raw == 1.0 {
                assert_eq!(alpha_for(100.0, raw), 1.0, "ratio fixes m=1");
                assert_eq!(alpha_for(-100.0, raw), 1.0, "ratio fixes m=1");
            }
        }
        let mid = alpha_for(100.0, 0.25);
        let low = alpha_for(-100.0, 0.25);
        assert!(
            mid > base.raw_matte(gray_for_raw(0.25)),
            "positive expands white edge"
        );
        assert!(
            low < base.raw_matte(gray_for_raw(0.25)),
            "negative suppresses dark edge"
        );
    }

    fn element_contains(shape: QualifierMorphShape, dx: isize, dy: isize, radius: isize) -> bool {
        match shape {
            QualifierMorphShape::Square => dx.abs() <= radius && dy.abs() <= radius,
            QualifierMorphShape::Diamond => dx.abs() + dy.abs() <= radius,
            QualifierMorphShape::Circle => dx * dx + dy * dy <= radius * radius,
        }
    }

    fn oracle_extreme(
        source: &[f32],
        width: usize,
        height: usize,
        shape: QualifierMorphShape,
        radius: isize,
        dilate: bool,
    ) -> Vec<f32> {
        let mut destination = vec![0.0_f32; source.len()];
        for row in 0..height {
            for column in 0..width {
                let mut extreme = source[row * width + column];
                for dy in -radius..=radius {
                    let source_y = (row as isize + dy).clamp(0, (height - 1) as isize) as usize;
                    for dx in -radius..=radius {
                        if !element_contains(shape, dx, dy, radius) {
                            continue;
                        }
                        let source_x =
                            (column as isize + dx).clamp(0, (width - 1) as isize) as usize;
                        let value = source[source_y * width + source_x];
                        if dilate {
                            extreme = extreme.max(value);
                        } else {
                            extreme = extreme.min(value);
                        }
                    }
                }
                destination[row * width + column] = extreme;
            }
        }
        destination
    }

    fn oracle_morph(
        bits: &[u8],
        width: usize,
        height: usize,
        operation: QualifierMorphOperation,
        shape: QualifierMorphShape,
        radius: isize,
    ) -> Vec<u8> {
        let source: Vec<f32> = bits.iter().map(|bit| f32::from(*bit)).collect();
        let result = match operation {
            QualifierMorphOperation::Grow => {
                oracle_extreme(&source, width, height, shape, radius, true)
            }
            QualifierMorphOperation::Shrink => {
                oracle_extreme(&source, width, height, shape, radius, false)
            }
            QualifierMorphOperation::Opening => {
                let eroded = oracle_extreme(&source, width, height, shape, radius, false);
                oracle_extreme(&eroded, width, height, shape, radius, true)
            }
            QualifierMorphOperation::Closing => {
                let dilated = oracle_extreme(&source, width, height, shape, radius, true);
                oracle_extreme(&dilated, width, height, shape, radius, false)
            }
        };
        bits_from_alphas(&result)
    }

    fn morph_keyer(
        operation: QualifierMorphOperation,
        shape: QualifierMorphShape,
        radius: f32,
        iterations: u32,
    ) -> PreparedQualifierKeyer {
        prepared(QualifierKeyerOptions {
            morph_operation: operation,
            morph_shape: shape,
            morph_radius: radius,
            morph_iterations: iterations,
            ..luma_binary_options()
        })
    }

    fn morph_run(
        keyer: &PreparedQualifierKeyer,
        bits: &[u8],
        width: usize,
        height: usize,
    ) -> Vec<u8> {
        let mut pixels = binary_pixels(bits);
        run(keyer, &mut pixels, width, height);
        bits_from_alphas(&alphas(&pixels))
    }

    #[test]
    fn morphology_shapes_operations_radius_iterations_and_identity_follow_the_contract() {
        let width = 7_usize;
        let height = 7_usize;
        let single = |x: usize, y: usize, background: u8| -> Vec<u8> {
            let mut bits = vec![background; width * height];
            bits[y * width + x] = 1 - background;
            bits
        };
        // Grow counts around a single lit centre equal the structuring element
        // cardinality: square/diamond/circle at R=2 and R=3.
        for (shape, expected_two, expected_three) in [
            (QualifierMorphShape::Square, 25_usize, 49_usize),
            (QualifierMorphShape::Diamond, 13, 25),
            (QualifierMorphShape::Circle, 13, 29),
        ] {
            let bits = single(3, 3, 0);
            let two = morph_run(
                &morph_keyer(QualifierMorphOperation::Grow, shape, 2.0, 1),
                &bits,
                width,
                height,
            );
            assert_eq!(
                two.iter().filter(|bit| **bit == 1).count(),
                expected_two,
                "{shape:?} R=2 grow"
            );
            let three = morph_run(
                &morph_keyer(QualifierMorphOperation::Grow, shape, 3.0, 1),
                &bits,
                width,
                height,
            );
            assert_eq!(
                three.iter().filter(|bit| **bit == 1).count(),
                expected_three,
                "{shape:?} R=3 grow"
            );
            // Shrink expands a single zero in the same cardinality pattern.
            let full = single(3, 3, 1);
            let shrink_two = morph_run(
                &morph_keyer(QualifierMorphOperation::Shrink, shape, 2.0, 1),
                &full,
                width,
                height,
            );
            assert_eq!(
                shrink_two.iter().filter(|bit| **bit == 0).count(),
                expected_two,
                "{shape:?} R=2 shrink"
            );
        }

        // Fixed direction: closing fills a single zero (dilate then erode),
        // opening removes a single one (erode then dilate).
        let one_zero = single(3, 3, 1);
        let closed = morph_run(
            &morph_keyer(
                QualifierMorphOperation::Closing,
                QualifierMorphShape::Square,
                1.0,
                1,
            ),
            &one_zero,
            width,
            height,
        );
        assert!(
            closed.iter().all(|bit| *bit == 1),
            "closing must fill a single zero"
        );
        let one_one = single(3, 3, 0);
        let opened = morph_run(
            &morph_keyer(
                QualifierMorphOperation::Opening,
                QualifierMorphShape::Square,
                1.0,
                1,
            ),
            &one_one,
            width,
            height,
        );
        assert!(
            opened.iter().all(|bit| *bit == 0),
            "opening must remove a single one"
        );
        // A 3x3 square survives opening; two iterations widen the operator to
        // R=2 and erase it completely, proving the iteration multiplier.
        let mut block = vec![0_u8; width * height];
        for row in 2..=4 {
            for column in 2..=4 {
                block[row * width + column] = 1;
            }
        }
        let opened_once = morph_run(
            &morph_keyer(
                QualifierMorphOperation::Opening,
                QualifierMorphShape::Square,
                1.0,
                1,
            ),
            &block,
            width,
            height,
        );
        assert_eq!(opened_once, block, "square opening keeps a 3x3 block");
        let opened_twice = morph_run(
            &morph_keyer(
                QualifierMorphOperation::Opening,
                QualifierMorphShape::Square,
                1.0,
                2,
            ),
            &block,
            width,
            height,
        );
        assert!(opened_twice.iter().all(|bit| *bit == 0));
        assert_eq!(
            morph_run(
                &morph_keyer(
                    QualifierMorphOperation::Grow,
                    QualifierMorphShape::Square,
                    1.0,
                    2
                ),
                &one_one,
                width,
                height,
            ),
            morph_run(
                &morph_keyer(
                    QualifierMorphOperation::Grow,
                    QualifierMorphShape::Square,
                    2.0,
                    1
                ),
                &one_one,
                width,
                height,
            ),
            "iterations multiply the integer operator radius"
        );

        // Every combination matches an independent structuring-element oracle.
        let patterns = [
            one_one.clone(),
            block.clone(),
            one_zero.clone(),
            vec![1_u8; width * height],
        ];
        for bits in &patterns {
            for operation in QualifierMorphOperation::ALL {
                for shape in QualifierMorphShape::ALL {
                    for radius in [1_usize, 2] {
                        let actual = morph_run(
                            &morph_keyer(operation, shape, radius as f32, 1),
                            bits,
                            width,
                            height,
                        );
                        let expected =
                            oracle_morph(bits, width, height, operation, shape, radius as isize);
                        assert_eq!(
                            actual, expected,
                            "morph mismatch {operation:?} {shape:?} radius={radius}"
                        );
                    }
                }
            }
        }

        // R=0 is identity for every operation; radius 0.4 rounds to 0, while
        // 0.5 and 1.6 round to 1 and 2 integer pixels respectively.
        for operation in QualifierMorphOperation::ALL {
            for shape in QualifierMorphShape::ALL {
                assert_eq!(
                    morph_run(
                        &morph_keyer(operation, shape, 0.0, 4),
                        &one_one,
                        width,
                        height
                    ),
                    one_one,
                    "{operation:?} {shape:?} R=0 must be identity"
                );
            }
        }
        assert_eq!(
            morph_run(
                &morph_keyer(
                    QualifierMorphOperation::Grow,
                    QualifierMorphShape::Square,
                    0.4,
                    4
                ),
                &one_one,
                width,
                height,
            ),
            one_one,
            "0.4 rounds to R=0"
        );
        let rounded_half = morph_run(
            &morph_keyer(
                QualifierMorphOperation::Grow,
                QualifierMorphShape::Square,
                0.5,
                1,
            ),
            &one_one,
            width,
            height,
        );
        assert_eq!(rounded_half.iter().filter(|bit| **bit == 1).count(), 9);
        let rounded_two = morph_run(
            &morph_keyer(
                QualifierMorphOperation::Grow,
                QualifierMorphShape::Square,
                1.6,
                1,
            ),
            &one_one,
            width,
            height,
        );
        assert_eq!(rounded_two.iter().filter(|bit| **bit == 1).count(), 25);
    }

    fn reference_denoise(matte: &[f32], width: usize, height: usize, radius: usize) -> Vec<f32> {
        let axis = |source: &[f32], horizontal: bool| -> Vec<f32> {
            let mut destination = vec![0.0_f32; source.len()];
            let (line_count, line_len, stride, line_step) = if horizontal {
                (height, width, 1_usize, width)
            } else {
                (width, height, width, 1_usize)
            };
            let last = (line_len - 1) as i64;
            let divisor = (2 * radius + 1) as f64;
            for line in 0..line_count {
                let line_start = line * line_step;
                for position in 0..line_len {
                    let mut sum = 0.0_f64;
                    for offset in -(radius as i64)..=(radius as i64) {
                        let sample = (position as i64 + offset).clamp(0, last) as usize;
                        sum += f64::from(source[line_start + sample * stride]);
                    }
                    destination[line_start + position * stride] = (sum / divisor) as f32;
                }
            }
            destination
        };
        let horizontal = axis(matte, true);
        axis(&horizontal, false)
    }

    #[test]
    fn denoise_radius_is_a_separable_repeat_edge_box_average() {
        let keyer = prepared(luma_binary_options());
        let source = binary_pixels(&[1, 0, 0, 0]);
        let mut identity = source.clone();
        run(&keyer, &mut identity, 4, 1);
        assert_eq!(bits_from_alphas(&alphas(&identity)), vec![1, 0, 0, 0]);

        let mut denoised = source.clone();
        run(
            &prepared(QualifierKeyerOptions { denoise_radius: 1, ..luma_binary_options() }),
            &mut denoised,
            4,
            1,
        );
        let expected = [2.0_f32 / 3.0, 1.0 / 3.0, 0.0, 0.0];
        for (actual, expected) in alphas(&denoised).iter().zip(expected) {
            assert!(
                (actual - expected).abs() < 1.0e-6,
                "denoise row: {actual} vs {expected}"
            );
        }

        let (width, height) = (7_usize, 5_usize);
        let pattern: Vec<u8> = (0..width * height)
            .map(|index| u8::from(index % 2 == 0 || index % 5 == 0))
            .collect();
        let mut base = binary_pixels(&pattern);
        run(&keyer, &mut base, width, height);
        let base_alphas = alphas(&base);
        for radius in 0..=4_u32 {
            let mut pixels = binary_pixels(&pattern);
            run(
                &prepared(QualifierKeyerOptions {
                    denoise_radius: radius,
                    ..luma_binary_options()
                }),
                &mut pixels,
                width,
                height,
            );
            let expected = reference_denoise(&base_alphas, width, height, radius as usize);
            for (index, (actual, expected)) in
                alphas(&pixels).iter().zip(expected.iter()).enumerate()
            {
                assert!(
                    (actual - expected).abs() < 1.0e-6,
                    "denoise radius {radius} pixel {index}: {actual} vs {expected}"
                );
            }
        }

        // A uniform matte stays uniform for every radius.
        let uniform = vec![[1.0_f32, 1.0, 1.0, 0.5]; 9];
        let mut pixels = uniform.clone();
        run(
            &prepared(QualifierKeyerOptions { denoise_radius: 4, ..luma_binary_options() }),
            &mut pixels,
            9,
            1,
        );
        assert!(
            alphas(&pixels).iter().all(|alpha| *alpha == 1.0),
            "the AlphaMask carries the selected matte; the Mask applies source coverage once"
        );
    }

    #[test]
    fn tone_gains_partition_eligible_pixels_by_original_luma_and_default_to_identity() {
        // All HSL axes off, invert=true: every eligible pixel starts at matte 1
        // so the outcome is the tone gain alone.
        let base = QualifierKeyerOptions {
            use_hue: false,
            use_saturation: false,
            use_luminance: false,
            invert: true,
            ..QualifierKeyerOptions::default()
        };
        let dark = gray_for_tone(0.0);
        let quarter = gray_for_tone(0.25);
        let mid = gray_for_tone(0.5);
        let bright = gray_for_tone(0.9);
        let pixels_for = |rgb: [f32; 3]| [rgb[0], rgb[1], rgb[2], 1.0];
        let run_tone = |gains: [f32; 3], rgb: [f32; 3]| -> f32 {
            let mut pixels = vec![pixels_for(rgb)];
            run(
                &prepared(QualifierKeyerOptions {
                    shadow: gains[0],
                    midtone: gains[1],
                    highlight: gains[2],
                    ..base
                }),
                &mut pixels,
                1,
                1,
            );
            pixels[0][3]
        };
        // Shadow-only gain 2: dark (weight 1) clamps to 1; the 25% luma point
        // has half shadow/half midtone so gain 1; mid and bright are 0.
        assert_eq!(run_tone([2.0, 0.0, 0.0], dark), 1.0);
        assert!(run_tone([2.0, 0.0, 0.0], quarter) > 0.99);
        assert!(run_tone([2.0, 0.0, 0.0], mid) < 0.01);
        assert!(run_tone([2.0, 0.0, 0.0], bright) < 0.01);
        // Midtone-only gain 2: dark and bright are 0, mid is 1.
        assert_eq!(run_tone([0.0, 2.0, 0.0], dark), 0.0);
        assert!(run_tone([0.0, 2.0, 0.0], quarter) > 0.99);
        assert_eq!(run_tone([0.0, 2.0, 0.0], mid), 1.0);
        assert!(run_tone([0.0, 2.0, 0.0], bright) < 0.3);
        // Highlight-only gain 2: only the bright sample survives.
        assert_eq!(run_tone([0.0, 0.0, 2.0], dark), 0.0);
        assert!(run_tone([0.0, 0.0, 2.0], quarter) < 0.01);
        assert!(run_tone([0.0, 0.0, 2.0], mid) < 0.01);
        assert_eq!(run_tone([0.0, 0.0, 2.0], bright), 1.0);
        // Gain zero clears every eligible pixel, while an ineligible pixel is
        // forced to 1 in preview mode without reading its RGB.
        let mut pixels = vec![
            pixels_for(dark),
            pixels_for(bright),
            [10.0, 10.0, 10.0, 0.0],
        ];
        run(
            &prepared(QualifierKeyerOptions { shadow: 0.0, midtone: 0.0, highlight: 0.0, ..base }),
            &mut pixels,
            3,
            1,
        );
        assert_eq!(pixels[0][3], 0.0);
        assert_eq!(pixels[1][3], 0.0);
        assert_eq!(
            pixels[2][3], 1.0,
            "ineligible pixels are forced to 1.0 at tone; the Mask applies zero coverage"
        );
        let mut preview = vec![[10.0, 10.0, 10.0, 0.0]];
        run(
            &prepared(QualifierKeyerOptions {
                shadow: 0.0,
                midtone: 0.0,
                highlight: 0.0,
                matte_preview: true,
                ..base
            }),
            &mut preview,
            1,
            1,
        );
        assert_eq!(preview[0], [1.0, 1.0, 1.0, 1.0]);

        // Defaults are identity for an ordinary fractional matte, and a 2x
        // gain doubles a 0.25 matte before clamping a 0.75 matte.
        let samples = origin_samples();
        let three_d = three_d_options(&samples);
        let source = gray_for_raw(0.37);
        let mut pixel = vec![[source[0], source[1], source[2], 1.0]];
        run(&prepared(three_d), &mut pixel, 1, 1);
        let expected = prepared(three_d).raw_matte(source);
        assert!(
            (pixel[0][3] - expected).abs() < 1.0e-6,
            "default tone identity"
        );
        for (raw, expected) in [(0.25_f32, 0.5_f32), (0.75, 1.0)] {
            let rgb = gray_for_raw(raw);
            let mut pixels = vec![[rgb[0], rgb[1], rgb[2], 1.0]];
            run(
                &prepared(QualifierKeyerOptions {
                    shadow: 2.0,
                    midtone: 2.0,
                    highlight: 2.0,
                    ..three_d
                }),
                &mut pixels,
                1,
                1,
            );
            assert!(
                (pixels[0][3] - expected).abs() < 1.0e-5,
                "gain 2 raw={raw}: {} vs {expected}",
                pixels[0][3]
            );
        }
    }

    fn oracle_garbage_gate(
        options: &QualifierKeyerOptions<'_>,
        width: usize,
        height: usize,
        column: usize,
        row: usize,
    ) -> f32 {
        if options.garbage_matte_shape == QualifierGarbageMatteShape::None {
            return 1.0;
        }
        let u = (column as f32 + 0.5) / width as f32;
        let v = (row as f32 + 0.5) / height as f32;
        let dx = u - options.garbage_matte_center[0];
        let dy = v - options.garbage_matte_center[1];
        let theta = options.garbage_matte_rotation_degrees.to_radians();
        let (sin, cos) = theta.sin_cos();
        let lx = dx * cos + dy * sin;
        let ly = -dx * sin + dy * cos;
        let hw = options.garbage_matte_width / 2.0;
        let hh = options.garbage_matte_height / 2.0;
        let q = if hw <= 0.0 || hh <= 0.0 {
            f32::INFINITY
        } else {
            match options.garbage_matte_shape {
                QualifierGarbageMatteShape::Rectangle => (lx / hw).abs().max((ly / hh).abs()),
                QualifierGarbageMatteShape::Ellipse => {
                    ((lx / hw) * (lx / hw) + (ly / hh) * (ly / hh)).sqrt()
                }
                QualifierGarbageMatteShape::None => 1.0,
            }
        };
        let softness = options.garbage_matte_softness;
        let mut gate = 1.0 - smoothstep(1.0 - softness, 1.0 + softness, q);
        if options.garbage_matte_invert {
            gate = 1.0 - gate;
        }
        gate
    }

    #[test]
    fn garbage_matte_geometry_rotation_softness_invert_preview_and_zero_extent_follow_contract() {
        let base = QualifierKeyerOptions {
            use_hue: false,
            use_saturation: false,
            use_luminance: false,
            invert: true,
            matte_preview: true,
            ..QualifierKeyerOptions::default()
        };
        let (width, height) = (10_usize, 10_usize);
        let run_gate = |options: QualifierKeyerOptions<'_>| -> Vec<f32> {
            let mut pixels = vec![[0.5, 0.5, 0.5, 1.0]; width * height];
            run(&prepared(options), &mut pixels, width, height);
            pixels.iter().map(|pixel| pixel[0]).collect()
        };
        // None is identity and hard rectangle/ellipse geometry matches the
        // independent gate oracle for every pixel.
        let none = run_gate(base);
        assert!(none.iter().all(|value| *value == 1.0));
        for shape in [
            QualifierGarbageMatteShape::Rectangle,
            QualifierGarbageMatteShape::Ellipse,
        ] {
            for (softness, invert, rotation) in [
                (0.0_f32, false, 0.0_f32),
                (0.35, false, 0.0),
                (1.0, false, 30.0),
                (0.35, true, -45.0),
            ] {
                let options = QualifierKeyerOptions {
                    garbage_matte_shape: shape,
                    garbage_matte_softness: softness,
                    garbage_matte_invert: invert,
                    garbage_matte_rotation_degrees: rotation,
                    garbage_matte_center: [0.45, 0.55],
                    garbage_matte_width: 0.8,
                    garbage_matte_height: 0.5,
                    ..base
                };
                let actual = run_gate(options);
                for row in 0..height {
                    for column in 0..width {
                        let expected = oracle_garbage_gate(&options, width, height, column, row);
                        assert!(
                            (actual[row * width + column] - expected).abs() < 1.0e-6,
                            "{shape:?} softness={softness} invert={invert} rot={rotation} at ({column},{row}): {} vs {expected}",
                            actual[row * width + column]
                        );
                    }
                }
            }
        }
        // Hard rectangle at the default .75 extent covers columns/rows 1..=8.
        let hard = run_gate(QualifierKeyerOptions {
            garbage_matte_shape: QualifierGarbageMatteShape::Rectangle,
            garbage_matte_softness: 0.0,
            ..base
        });
        assert_eq!(hard.iter().filter(|value| **value == 1.0).count(), 64);
        assert_eq!(hard[5 * width + 5], 1.0);
        assert_eq!(hard[5 * width], 0.0);
        assert_eq!(hard[0], 0.0);
        assert_eq!(hard[5 * width + 9], 0.0);
        assert_eq!(hard[9 * width + 5], 0.0);

        // 90-degree rotation swaps a wide short rectangle into a tall narrow
        // one; both keep the same area.
        let wide = QualifierKeyerOptions {
            garbage_matte_shape: QualifierGarbageMatteShape::Rectangle,
            garbage_matte_softness: 0.0,
            garbage_matte_width: 0.9,
            // Height 0.24 keeps pixel centres off the exact q=1 boundary.
            garbage_matte_height: 0.24,
            ..base
        };
        let unrotated = run_gate(wide);
        let rotated =
            run_gate(QualifierKeyerOptions { garbage_matte_rotation_degrees: 90.0, ..wide });
        assert_eq!(unrotated.iter().filter(|value| **value > 0.5).count(), 16);
        assert_eq!(rotated.iter().filter(|value| **value > 0.5).count(), 16);
        assert_eq!(unrotated[4 * width + 4], 1.0);
        assert_eq!(rotated[4 * width + 4], 1.0);
        assert_eq!(
            unrotated[width + 4],
            0.0,
            "wide rectangle misses top centre"
        );
        assert_eq!(
            rotated[width + 4],
            1.0,
            "rotated rectangle covers top centre"
        );
        assert_eq!(
            unrotated[4 * width + 1],
            1.0,
            "wide rectangle covers left centre"
        );
        assert_eq!(
            rotated[4 * width + 1],
            0.0,
            "rotated rectangle misses left centre"
        );

        // Softness 0 is a hard q<1 inside; s=.35 fades over q in [.65,1.35];
        // s=1 fades over [0,2]. Invert complements after smoothing.
        let soft_options = QualifierKeyerOptions {
            garbage_matte_shape: QualifierGarbageMatteShape::Rectangle,
            garbage_matte_softness: 0.35,
            garbage_matte_width: 0.8,
            garbage_matte_height: 0.8,
            ..base
        };
        let soft = run_gate(soft_options);
        // At (0,5): u=.05, dx=-.45, q=|dx|/.4=1.125 -> inside [.65,1.35].
        assert!(soft[5 * width] > 0.01 && soft[5 * width] < 0.5);
        let soft_one =
            run_gate(QualifierKeyerOptions { garbage_matte_softness: 1.0, ..soft_options });
        assert!(soft_one[5 * width] > soft[5 * width]);
        let inverted =
            run_gate(QualifierKeyerOptions { garbage_matte_invert: true, ..soft_options });
        for (plain, flipped) in soft.iter().zip(inverted.iter()) {
            assert!((plain + flipped - 1.0).abs() < 1.0e-6);
        }

        // Shape-zero extents give q=infinity: the gate is 0, and inverted 1.
        let zero_width = run_gate(QualifierKeyerOptions {
            garbage_matte_shape: QualifierGarbageMatteShape::Rectangle,
            garbage_matte_width: 0.0,
            ..base
        });
        assert!(zero_width.iter().all(|value| *value == 0.0));
        let zero_inverted = run_gate(QualifierKeyerOptions {
            garbage_matte_shape: QualifierGarbageMatteShape::Ellipse,
            garbage_matte_height: 0.0,
            garbage_matte_invert: true,
            garbage_matte_softness: 1.0,
            ..base
        });
        assert!(zero_inverted.iter().all(|value| *value == 1.0));

        // Center moves with the authored normalised coordinate.
        let moved = run_gate(QualifierKeyerOptions {
            garbage_matte_shape: QualifierGarbageMatteShape::Rectangle,
            garbage_matte_softness: 0.0,
            garbage_matte_center: [0.2, 0.2],
            garbage_matte_width: 0.3,
            garbage_matte_height: 0.3,
            ..base
        });
        assert_eq!(moved[2 * width + 2], 1.0);
        assert_eq!(moved[5 * width + 5], 0.0);
        assert_eq!(moved[0], 0.0);

        // Non-preview output applies the same gate to the alpha mask and keeps
        // canonical zero RGB.
        let mut alpha_pixels = vec![[0.5, 0.5, 0.5, 1.0]; width * height];
        run(
            &prepared(QualifierKeyerOptions {
                matte_preview: false,
                ..QualifierKeyerOptions {
                    garbage_matte_shape: QualifierGarbageMatteShape::Rectangle,
                    garbage_matte_softness: 0.0,
                    ..base
                }
            }),
            &mut alpha_pixels,
            width,
            height,
        );
        assert_eq!(alpha_pixels[5 * width + 5], [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(alpha_pixels[0], [0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn pre_filter_blends_positive_clamped_3x3_mean_before_selection_and_keeps_original_for_tone() {
        let base = QualifierKeyerOptions {
            use_hue: false,
            use_saturation: false,
            use_luminance: true,
            luminance_low: 0.4,
            luminance_high: 1.0,
            luminance_softness: 0.2,
            invert: false,
            shadow: 1.0,
            midtone: 0.5,
            highlight: 1.0,
            ..QualifierKeyerOptions::default()
        };
        let frame = vec![
            [0.50_f32, 0.50, 0.50, 1.0],
            [-0.50, -0.50, -0.50, 1.0],
            [0.90, 0.90, 0.90, 0.0],
            [0.50, 0.50, 0.50, 1.0],
            [0.45, 0.45, 0.45, 1.0],
            [f32::NAN, 0.90, 0.90, 1.0],
            [0.50, 0.50, 0.50, 1.0],
            [0.52, 0.52, 0.52, 1.0],
            [0.48, 0.48, 0.48, 1.0],
        ];
        let (width, height) = (3_usize, 3_usize);

        // pre=0 is the Stage-A path: selection reads original finite RGB and
        // both ineligible kinds are forced to matte 1.0.
        let stage_a = kernel_alphas(base, &frame, width, height);
        let zero_oracle = reference_prefilter_mattes(&prepared(base), &frame, width, height, 0.0);
        assert_alphas_close(&stage_a, &zero_oracle, 1e-7);
        assert_eq!(stage_a[2], 1.0, "zero-alpha centre gets the forced matte");
        assert_eq!(
            stage_a[5], 1.0,
            "non-finite RGB centre gets the forced matte"
        );
        assert_eq!(
            stage_a[1], 0.0,
            "negative RGB selects nothing under luma-zero"
        );
        assert!(stage_a[0] > 0.2 && stage_a[0] < 0.6);

        // The oracle uses in-bounds 3x3 windows only, positive-clamped RGB for
        // the mean (negative and ineligible neighbours contribute accordingly),
        // f32 row-major sums, the original-mean mix for selection and the
        // original RGB for the tone gains.
        for amount in [0.25_f32, 0.5, 1.0] {
            let keyer = prepared(QualifierKeyerOptions { pre_filter: amount, ..base });
            let actual = kernel_alphas(
                QualifierKeyerOptions { pre_filter: amount, ..base },
                &frame,
                width,
                height,
            );
            let expected = reference_prefilter_mattes(&keyer, &frame, width, height, amount);
            assert_alphas_close(&actual, &expected, 1e-7);
            assert_eq!(
                actual[2], 1.0,
                "zero-alpha centre stays forced for pre={amount}"
            );
            assert_eq!(
                actual[5], 1.0,
                "non-finite centre stays forced for pre={amount}"
            );
            assert!(
                actual.iter().all(|alpha| alpha.is_finite() && (0.0..=1.0).contains(alpha)),
                "pre={amount} produces a finite bounded matte"
            );
        }

        let half = kernel_alphas(
            QualifierKeyerOptions { pre_filter: 0.5, ..base },
            &frame,
            width,
            height,
        );
        let full = kernel_alphas(
            QualifierKeyerOptions { pre_filter: 1.0, ..base },
            &frame,
            width,
            height,
        );
        assert!(
            (half[4] - stage_a[4]).abs() > 1e-4,
            "pre_filter 0.5 changes selection at the centre"
        );
        assert!(
            (full[4] - stage_a[4]).abs() > 1e-4,
            "pre_filter 1.0 changes selection at the centre"
        );
        assert!(
            (full[4] - half[4]).abs() > 1e-4,
            "intermediate pre_filter blends original and mean, not just the mean"
        );
        assert!(
            (full[1] - stage_a[1]).abs() > 1e-4,
            "a negative centre is pulled toward the positive-clamped neighbour mean"
        );
        // The original RGB is still the tone guide: the reference already uses
        // original-RGB tone gains, and changing shadow/midtone/highlight changes
        // the pre-filtered result on the same selection.
        let neutral_tone = kernel_alphas(
            QualifierKeyerOptions {
                pre_filter: 1.0,
                shadow: 1.0,
                midtone: 1.0,
                highlight: 1.0,
                ..base
            },
            &frame,
            width,
            height,
        );
        assert!(
            (full[4] - neutral_tone[4]).abs() > 1e-4,
            "tone gains are applied after pre-filtered selection"
        );
        let selection_changed_by_tone = reference_prefilter_mattes(
            &prepared(QualifierKeyerOptions {
                pre_filter: 1.0,
                shadow: 1.0,
                midtone: 1.0,
                highlight: 1.0,
                ..base
            }),
            &frame,
            width,
            height,
            1.0,
        );
        assert_alphas_close(&neutral_tone, &selection_changed_by_tone, 1e-7);
    }

    #[test]
    fn post_filter_is_a_joint_bilateral_after_tone_with_original_rgb_and_mix_amount() {
        let base = QualifierKeyerOptions {
            use_hue: false,
            use_saturation: false,
            use_luminance: true,
            luminance_low: 0.4,
            luminance_high: 1.0,
            luminance_softness: 0.2,
            invert: false,
            shadow: 1.0,
            midtone: 0.5,
            highlight: 1.0,
            ..QualifierKeyerOptions::default()
        };
        // Horizontal 1x3 row: the left pair has guides 0.05 apart (range weight
        // exp(-0.375)), while the right pixel's guide is 1.5 away from its
        // neighbour, so its bilateral weight underflows to exactly zero.
        let frame = vec![
            [0.45_f32, 0.45, 0.45, 1.0],
            [0.50, 0.50, 0.50, 1.0],
            [2.0, 2.0, 2.0, 1.0],
        ];
        let (width, height) = (3_usize, 1_usize);
        let baseline = kernel_alphas(base, &frame, width, height);
        assert!(
            baseline[0] < baseline[1] && baseline[1] < baseline[2],
            "tone-mapped Stage-A mattes increase across the row: {baseline:?}"
        );

        for amount in [0.0_f32, 0.25, 0.5, 1.0] {
            let actual = kernel_alphas(
                QualifierKeyerOptions { post_filter: amount, ..base },
                &frame,
                width,
                height,
            );
            let expected = reference_postfilter_mattes(&baseline, &frame, width, height, amount);
            assert_alphas_close(&actual, &expected, 1e-6);
            if amount == 0.0 {
                assert_eq!(
                    actual, baseline,
                    "post_filter=0 must be bit-identical to the Stage-A path"
                );
            }
        }

        let half = kernel_alphas(
            QualifierKeyerOptions { post_filter: 0.5, ..base },
            &frame,
            width,
            height,
        );
        let full = kernel_alphas(
            QualifierKeyerOptions { post_filter: 1.0, ..base },
            &frame,
            width,
            height,
        );
        assert!(
            full[1] < baseline[1],
            "similar darker guide pulls the centre down"
        );
        assert!(
            full[0] > baseline[0],
            "similar brighter guide pulls the left pixel up"
        );
        assert_eq!(
            full[2], baseline[2],
            "a far-colour neighbour has zero bilateral weight (edge-aware)"
        );
        assert!(
            half[1] > full[1] && half[1] < baseline[1],
            "intermediate post_filter mixes baseline and full guided matte"
        );
        assert!(full.iter().all(|alpha| alpha.is_finite() && (0.0..=1.0).contains(alpha)));
    }

    #[test]
    fn post_filter_runs_after_tone_before_garbage_and_skips_ineligible_guides() {
        let base = QualifierKeyerOptions {
            use_hue: false,
            use_saturation: false,
            use_luminance: true,
            luminance_low: 0.4,
            luminance_high: 1.0,
            luminance_softness: 0.2,
            invert: false,
            shadow: 1.0,
            midtone: 0.5,
            highlight: 1.0,
            ..QualifierKeyerOptions::default()
        };
        let frame = vec![
            [0.45_f32, 0.45, 0.45, 1.0],
            [0.50, 0.50, 0.50, 1.0],
            [2.0, 2.0, 2.0, 1.0],
        ];
        let width = 3_usize;
        let height = 1_usize;

        // Post runs before garbage: the centre guided matte is computed from
        // the ungated toned mattes, then the gate multiplies it. A gate-first
        // order would have zeroed the two outside neighbours before averaging.
        let ungated_baseline = kernel_alphas(
            QualifierKeyerOptions { post_filter: 0.0, ..base },
            &frame,
            width,
            height,
        );
        let ungated_guided =
            reference_postfilter_mattes(&ungated_baseline, &frame, width, height, 1.0);
        let gated = kernel_alphas(
            QualifierKeyerOptions {
                post_filter: 1.0,
                garbage_matte_shape: QualifierGarbageMatteShape::Rectangle,
                garbage_matte_center: [0.5, 0.5],
                garbage_matte_width: 0.5,
                garbage_matte_height: 0.5,
                garbage_matte_softness: 0.0,
                ..base
            },
            &frame,
            width,
            height,
        );
        assert_eq!(gated[0], 0.0, "hard rectangle gate keys the left pixel out");
        assert_eq!(
            gated[2], 0.0,
            "hard rectangle gate keys the right pixel out"
        );
        assert_alphas_close(&gated[1..2], &ungated_guided[1..2], 1e-6);
        let gate_first = reference_postfilter_mattes(
            &[0.0, ungated_baseline[1], 0.0],
            &frame,
            width,
            height,
            1.0,
        );
        assert!(
            (gated[1] - gate_first[1]).abs() > 1e-4,
            "gate-first order would produce a different centre matte"
        );

        // Ineligible centres stay forced at 1.0, and ineligible neighbours with
        // near-identical guide RGB never contribute to a bilateral weight.
        for blocked in [[0.51_f32, 0.51, 0.51, 0.0], [f32::NAN, 0.51, 0.51, 1.0]] {
            let frame = vec![
                [0.50_f32, 0.50, 0.50, 1.0],
                blocked,
                [0.50, 0.50, 0.50, 1.0],
            ];
            let baseline = kernel_alphas(
                QualifierKeyerOptions { post_filter: 0.0, ..base },
                &frame,
                width,
                height,
            );
            let actual = kernel_alphas(
                QualifierKeyerOptions { post_filter: 1.0, ..base },
                &frame,
                width,
                height,
            );
            let expected = reference_postfilter_mattes(&baseline, &frame, width, height, 1.0);
            assert_alphas_close(&actual, &expected, 1e-6);
            assert_eq!(actual[1], 1.0, "ineligible centre keeps its forced matte");
            assert_eq!(
                actual[0], baseline[0],
                "ineligible guide must not change its neighbour"
            );
            assert_eq!(
                actual[2], baseline[2],
                "ineligible guide must not change its neighbour"
            );
            assert!(actual.iter().all(|alpha| alpha.is_finite()));
        }
    }

    #[test]
    fn validation_rejects_nonfinite_out_of_range_and_invalid_samples() {
        let base = QualifierKeyerOptions::default();
        let reject = |options: QualifierKeyerOptions<'_>, parameter: &'static str| {
            match PreparedQualifierKeyer::new(options, WS) {
                Err(QualifierKeyerError::InvalidParameter { parameter: actual, .. }) => {
                    assert_eq!(actual, parameter)
                }
                Ok(_) => panic!("{parameter} should be rejected"),
            }
        };
        type OptionMutator = fn(&mut QualifierKeyerOptions<'static>);
        let float_checks: [(&'static str, OptionMutator); 34] = [
            ("hue_center", |o| o.hue_center_degrees = -0.1),
            ("hue_width", |o| o.hue_width_degrees = 360.1),
            ("hue_softness", |o| o.hue_softness_degrees = 180.1),
            ("saturation_low", |o| o.saturation_low = -0.01),
            ("saturation_high", |o| o.saturation_high = 1.01),
            ("saturation_softness", |o| o.saturation_softness = 1.01),
            ("luminance_low", |o| o.luminance_low = -0.01),
            ("luminance_high", |o| o.luminance_high = 1.01),
            ("luminance_softness", |o| o.luminance_softness = 1.01),
            ("three_d_tolerance", |o| o.three_d_tolerance = 2.01),
            ("three_d_softness", |o| o.three_d_softness = -0.01),
            ("blur_radius", |o| o.blur_radius = 2000.1),
            ("clean_black", |o| o.clean_black = 0.5),
            ("clean_white", |o| o.clean_white = -0.01),
            ("pre_filter", |o| o.pre_filter = 1.01),
            ("pre_filter", |o| o.pre_filter = -0.01),
            ("pre_filter", |o| o.pre_filter = f32::NAN),
            ("black_clip", |o| o.black_clip = -0.1),
            ("white_clip", |o| o.white_clip = 100.1),
            ("in_out_ratio", |o| o.in_out_ratio = 101.0),
            ("morph_radius", |o| o.morph_radius = 8.01),
            ("shadow", |o| o.shadow = 2.01),
            ("midtone", |o| o.midtone = -0.01),
            ("highlight", |o| o.highlight = 2.01),
            ("post_filter", |o| o.post_filter = 1.01),
            ("post_filter", |o| o.post_filter = -0.01),
            ("post_filter", |o| o.post_filter = f32::INFINITY),
            ("garbage_matte_softness", |o| {
                o.garbage_matte_softness = 1.01
            }),
            ("garbage_matte_width", |o| o.garbage_matte_width = 2.01),
            ("garbage_matte_height", |o| o.garbage_matte_height = -0.01),
            ("garbage_matte_rotation", |o| {
                o.garbage_matte_rotation_degrees = 181.0
            }),
            ("garbage_matte_center", |o| {
                o.garbage_matte_center = [1.01, 0.5]
            }),
            ("blur_radius", |o| o.blur_radius = f32::NAN),
            ("shadow", |o| o.shadow = f32::INFINITY),
        ];
        for (parameter, mutate) in float_checks {
            let mut options = base;
            mutate(&mut options);
            reject(options, parameter);
        }
        for (parameter, mutate) in [
            (
                "denoise_radius",
                (|o: &mut QualifierKeyerOptions<'static>| o.denoise_radius = 5)
                    as fn(&mut QualifierKeyerOptions<'static>),
            ),
            ("morph_iterations", |o| o.morph_iterations = 0),
            ("morph_iterations", |o| o.morph_iterations = 5),
        ] {
            let mut options = base;
            mutate(&mut options);
            reject(options, parameter);
        }
        // Inclusive endpoints are accepted.
        let endpoints = [
            QualifierKeyerOptions { blur_radius: 2000.0, ..base },
            QualifierKeyerOptions { pre_filter: 1.0, post_filter: 1.0, ..base },
            QualifierKeyerOptions {
                hue_center_degrees: 360.0,
                hue_width_degrees: 0.0,
                hue_softness_degrees: 180.0,
                saturation_low: 1.0,
                saturation_high: 0.0,
                saturation_softness: 1.0,
                luminance_low: 1.0,
                luminance_high: 0.0,
                luminance_softness: 1.0,
                three_d_tolerance: 2.0,
                three_d_softness: 2.0,
                ..base
            },
            QualifierKeyerOptions {
                clean_black: 0.49,
                clean_white: 0.49,
                black_clip: 100.0,
                white_clip: 0.0,
                in_out_ratio: -100.0,
                morph_radius: 8.0,
                morph_iterations: 4,
                shadow: 0.0,
                midtone: 2.0,
                highlight: 0.0,
                garbage_matte_softness: 1.0,
                garbage_matte_center: [1.0, 0.0],
                garbage_matte_width: 2.0,
                garbage_matte_height: 0.0,
                garbage_matte_rotation_degrees: -180.0,
                denoise_radius: 4,
                ..base
            },
        ];
        for options in endpoints {
            PreparedQualifierKeyer::new(options, WS).expect("inclusive endpoint is accepted");
        }
    }

    #[test]
    fn fingerprint_is_deterministic_and_tracks_every_fresh_field_including_inert_ones() {
        let default = prepared(QualifierKeyerOptions::default());
        let baseline = *default.semantic_fingerprint();
        assert_ne!(baseline, [0; 32]);
        assert_eq!(
            baseline,
            *prepared(QualifierKeyerOptions::default()).semantic_fingerprint()
        );
        assert!(default.retained_bytes_estimate() >= std::mem::size_of::<PreparedQualifierKeyer>());
        assert_eq!(default.mode(), QualifierMode::Hsl);
        assert!(default.invert());
        assert!(!default.matte_preview());
        assert_eq!(default.use_controls(), [true, true, true]);
        assert_eq!(default.pre_filter(), 0.0);
        assert_eq!(default.post_filter(), 0.0);
        assert_eq!(default.clean_controls(), [0.0, 0.0]);
        assert_eq!(default.clip_controls(), [0.0, 100.0]);
        assert_eq!(default.in_out_ratio(), 0.0);
        assert_eq!(default.morph_operation(), QualifierMorphOperation::Closing);
        assert_eq!(default.morph_shape(), QualifierMorphShape::Circle);
        assert_eq!(default.morph_radius(), 0.0);
        assert_eq!(default.morph_iterations(), 1);
        assert_eq!(default.tone_controls(), [1.0, 1.0, 1.0]);
        assert_eq!(
            default.garbage_matte_shape(),
            QualifierGarbageMatteShape::None
        );
        assert_eq!(default.garbage_matte_softness(), 0.35);
        assert!(!default.garbage_matte_invert());
        assert_eq!(default.garbage_matte_center(), [0.5, 0.5]);
        assert_eq!(default.garbage_matte_extent(), [0.75, 0.75]);
        assert_eq!(default.garbage_matte_rotation_degrees(), 0.0);
        assert_eq!(default.blur_radius(), 0.0);
        assert_eq!(default.denoise_radius(), 0);

        // Each fresh control is part of the identity even when its value is
        // currently inert (garbage geometry under shape=none, shadow/midtone
        // while defaults, morph fields at R=0, the block under shape=none).
        let variants: Vec<QualifierKeyerOptions<'static>> = vec![
            QualifierKeyerOptions { invert: false, ..QualifierKeyerOptions::default() },
            QualifierKeyerOptions {
                matte_preview: true,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions { use_hue: false, ..QualifierKeyerOptions::default() },
            QualifierKeyerOptions {
                use_saturation: false,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                use_luminance: false,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                pre_filter: 0.25,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                post_filter: 0.25,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                black_clip: 1.0,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                white_clip: 99.0,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                in_out_ratio: 1.0,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                morph_operation: QualifierMorphOperation::Opening,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                morph_shape: QualifierMorphShape::Square,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                morph_radius: 0.1,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                morph_iterations: 2,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions { shadow: 1.1, ..QualifierKeyerOptions::default() },
            QualifierKeyerOptions { midtone: 0.9, ..QualifierKeyerOptions::default() },
            QualifierKeyerOptions { highlight: 0.8, ..QualifierKeyerOptions::default() },
            QualifierKeyerOptions {
                garbage_matte_shape: QualifierGarbageMatteShape::Rectangle,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                garbage_matte_shape: QualifierGarbageMatteShape::Ellipse,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                garbage_matte_softness: 0.5,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                garbage_matte_invert: true,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                garbage_matte_center: [0.4, 0.6],
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                garbage_matte_width: 0.8,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                garbage_matte_height: 0.6,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                garbage_matte_rotation_degrees: 15.0,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                hue_center_degrees: 121.0,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                hue_width_degrees: 81.0,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                hue_softness_degrees: 21.0,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                saturation_low: 0.25,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                saturation_high: 0.9,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                saturation_softness: 0.2,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                luminance_low: 0.1,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                luminance_high: 0.9,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                luminance_softness: 0.2,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                three_d_tolerance: 0.13,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                three_d_softness: 0.09,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                blur_radius: 0.1,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                clean_black: 0.05,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                clean_white: 0.05,
                ..QualifierKeyerOptions::default()
            },
            QualifierKeyerOptions {
                denoise_radius: 1,
                ..QualifierKeyerOptions::default()
            },
        ];
        let mut observed = Vec::new();
        for options in variants {
            let fingerprint = *prepared(options).semantic_fingerprint();
            assert_ne!(
                fingerprint, baseline,
                "fresh control must change the fingerprint"
            );
            assert!(
                !observed.contains(&fingerprint),
                "fingerprints must be distinct"
            );
            observed.push(fingerprint);
        }

        // Samples are part of the identity even under HSL selection. Canonical
        // coordinates and operation codes both change the fingerprint; the
        // working-space luminance coefficients also participate.
        let include_samples = origin_samples();
        let exclude_samples = QualifierSampleSet::new(vec![
            QualifierSample::new([0.0, 0.0, 0.0], QualifierSampleOperation::Include),
            QualifierSample::new([0.5, 0.5, 0.5], QualifierSampleOperation::Exclude),
        ])
        .expect("include/exclude sample set");
        let shifted_samples = QualifierSampleSet::new(vec![QualifierSample::new(
            [0.1, 0.0, 0.0],
            QualifierSampleOperation::Include,
        )])
        .expect("shifted sample");
        let with_include = prepared(QualifierKeyerOptions {
            samples: Some(&include_samples),
            ..QualifierKeyerOptions::default()
        });
        let with_exclude = prepared(QualifierKeyerOptions {
            samples: Some(&exclude_samples),
            ..QualifierKeyerOptions::default()
        });
        let with_shifted = prepared(QualifierKeyerOptions {
            samples: Some(&shifted_samples),
            ..QualifierKeyerOptions::default()
        });
        assert_ne!(
            *with_include.semantic_fingerprint(),
            baseline,
            "samples under HSL are hashed"
        );
        assert_ne!(
            with_include.semantic_fingerprint(),
            with_exclude.semantic_fingerprint(),
            "sample operation is hashed"
        );
        assert_ne!(
            with_include.semantic_fingerprint(),
            with_shifted.semantic_fingerprint(),
            "sample coordinate is hashed"
        );
        assert_eq!(with_include.samples().len(), 1);
        assert_eq!(
            with_include.samples().next(),
            Some(([0.0, 0.0, 0.0], QualifierSampleOperation::Include))
        );
        let three_d = prepared(QualifierKeyerOptions {
            mode: QualifierMode::ThreeDimensional,
            samples: Some(&include_samples),
            ..QualifierKeyerOptions::default()
        });
        assert_ne!(
            three_d.semantic_fingerprint(),
            with_include.semantic_fingerprint()
        );

        let rec2020 = PreparedQualifierKeyer::new(
            QualifierKeyerOptions::default(),
            WorkingColorSpace::LinearRec2020,
        )
        .expect("Rec.2020 keyer");
        assert_ne!(
            rec2020.semantic_fingerprint(),
            &baseline,
            "working space is hashed"
        );
        assert_ne!(
            rec2020.luminance_coefficients,
            default.luminance_coefficients
        );
    }

    #[test]
    fn execution_reports_typed_frame_checkpoint_and_allocation_errors() {
        let keyer = prepared(QualifierKeyerOptions::default());
        let mut too_small = vec![[0.0_f32; 4]; 3];
        let error =
            apply_qualifier_keyer_rgba_f32_controlled(&mut too_small, 2, 2, &keyer, &mut || {
                Ok::<(), ()>(())
            })
            .expect_err("short frame must fail");
        assert_eq!(
            error,
            QualifierKeyerExecutionError::FrameTooSmall { expected: 4, actual: 3 }
        );
        let mut empty: Vec<[f32; 4]> = Vec::new();
        assert_eq!(
            apply_qualifier_keyer_rgba_f32_controlled(&mut empty, 0, 0, &keyer, &mut || {
                Ok::<(), ()>(())
            }),
            Ok(())
        );
        assert_eq!(
            apply_qualifier_keyer_rgba_f32_controlled(
                &mut empty,
                usize::MAX,
                2,
                &keyer,
                &mut || Ok::<(), ()>(())
            ),
            Err(QualifierKeyerExecutionError::ExtentOverflow)
        );
        // The entry checkpoint and the second checkpoint (per row band) both
        // propagate the caller's error unchanged.
        let mut pixels = vec![[0.1_f32, 0.2, 0.3, 1.0]; 8 * 4];
        let mut calls = 0_usize;
        let result = apply_qualifier_keyer_rgba_f32_controlled(
            &mut pixels,
            8,
            4,
            &prepared(QualifierKeyerOptions {
                blur_radius: 2.0,
                denoise_radius: 1,
                ..QualifierKeyerOptions::default()
            }),
            &mut || {
                calls += 1;
                if calls >= 2 {
                    Err("cancel")
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(
            result,
            Err(QualifierKeyerExecutionError::Checkpoint("cancel"))
        );
        assert_eq!(calls, 2);
    }
}
