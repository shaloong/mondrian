//! COL-14 Shadow/Highlight additive v2 **Stage A + Stage B** on
//! `builtin.highlight_recovery`.
//!
//! Fresh `builtin.highlight_recovery` nodes carry the frozen legacy HDR
//! highlight-chroma rows (`threshold` / `rolloff` / `strength` under `高光恢复`)
//! plus twelve workbook Shadow/Highlight controls under the `阴影/高光` group
//! (`auto_amounts`, `shadow_amount`, `highlight_amount`, `shadow_tonal_width`,
//! `shadow_radius`, `highlight_tonal_width`, `highlight_radius`,
//! `color_correction`, `midtone_contrast`, `black_clip`, `white_clip`,
//! `blend_with_original`), followed by the two Stage-B temporal controls
//! `temporal_smoothing` (`瞬时平滑（秒）`, Float 0..10 default 0 step 0.01,
//! `TimelineTime`) and `scene_detection` (`场景检测`, Float 0..1 default 0
//! step 0.01, `Unitless`).
//!
//! Additive-v2 landing rule: storing any v2 key selects a fresh dialect and
//! that bag must be structurally complete. The preserved legacy dialect is any
//! saved subset of the frozen three rows with no v2 key. Any Stage-B temporal
//! key selects the **Stage-B** dialect, which requires exactly all seventeen
//! descriptors (legacy three + Stage-A twelve + temporal two). A Stage-A bag
//! with exactly the fifteen legacy+Stage-A descriptors and no temporal key
//! stays valid and is interpreted as temporal-off (smoothing 0, scene 0); it
//! compiles to the unchanged Stage-A `ShadowHighlight` op. Missing temporal
//! keys are never filled into any other malformed bag. Partial, mixed,
//! duplicate, extra, wrong-type, non-finite and out-of-range bags fail closed
//! as `InvalidAuthorState`; nothing is defaulted, clamped or auto-upgraded.
//! The legacy three values are inert in both v2 dialects: they never enter the
//! grade, hash, op or pixels.
//!
//! Legacy bags keep the old `HighlightRecovery { grade }` op (hash 17, shape
//! 18), its scene-linear chroma-reconstruction pixels and its CPU+GPU point
//! admission. Temporal-off fresh bags emit [`crate::EffectRenderOp::ShadowHighlight`]
//! (hash/shape tag 198), CPU and GPU Float32, FullFrame, cost 8, two frame-owned
//! scratch equivalents and no temporal reads. Temporal-capable bags emit
//! [`crate::EffectRenderOp::ShadowHighlightTemporal`] (hash/shape tag 200),
//! CPU and GPU Float32, FullFrame, cost `8 + (N - 1)` for an `N`-sample plan.
//! Both routes share the spatial kernel and retain all statistics on device.
//!
//! The workbook supplies the fourteen labels, defaults and ranges. The
//! following formulae and thresholds define the rendering contract:
//!
//! 1. Eligibility: a pixel participates iff all four channels are finite,
//!    `alpha > 0`, and its working-space luminance `Y = dot(rgb, coeffs)` is
//!    finite and positive. Everything else (including zero coverage, NaN/Inf,
//!    negative-luma and pure-black samples) stays byte-for-byte unchanged and
//!    contributes to no histogram or local mean. `Yc = clamp(Y, 0, 1)`.
//! 2. Black/White Clip: a 256-bin `Yc` histogram supplies whole-bin percentile
//!    anchors via Auto Correct's frozen `lower_trim_bin`/`upper_trim_bin`
//!    helpers; `lo = lo_bin / 255`, `hi = hi_bin / 255`. The post-clip tone is
//!    `t = clamp((Yc - lo) / (hi - lo), 0, 1)` when `hi > lo`, else `t = Yc`
//!    (flat-frame degenerate rule). `rgb_s = rgb * (t / Yc)` stretches luma
//!    without changing alpha or clamping HDR colour; `Y > 1` maps to `t = 1`
//!    and keeps the original HDR RGB through the stretch.
//! 3. Radius maps: each radius is `k = max(1, round(radius))` frame pixels; the
//!    square window `[x-k, x+k] x [y-k, y+k]` clamps coordinates into the
//!    frame, repeating border pixels. `Ms`/`Mh` are the weighted box means of
//!    `t` over eligible pixels (weight 1 eligible, else 0), computed by
//!    separable sliding sums in f64 then cast to f32. Equal half-widths share
//!    one mean.
//! 4. Tonal masks: `ws(x) = clamp(1 - x / max(width/100, 1/256), 0, 1)`,
//!    `wh(x) = clamp((x - (1 - max(width/100, 1/256))) / max(width/100, 1/256),
//!    0, 1)`; `ms = ws(Ms) * ws(t)`, `mh = wh(Mh) * wh(t)`.
//! 5. Auto Amounts (frame-local heuristic, default off): with `H1` the 256-bin
//!    histogram of `t`, `dark = count(t < 0.25) / N`, `bright = count(t > 0.75)
//!    / N` (bins whose centre `bin / 255` lies in the range), then
//!    `As = clamp(100 * dark / 0.50, 0, 100)`, `Ah = clamp(100 * bright /
//!    0.50, 0, 100)`. Auto ignores the manual amounts; manual amounts are
//!    still validated and hashed. This counts deep-shadow/deep-highlight
//!    pixel mass of the current frame only and is not host auto-analysis.
//! 6. Gain: `gs = 1 + (As/100) * ms`, `gh = 1 - (Ah/100) * mh * 0.75`,
//!    `g = gs * gh`, `rgb1 = rgb_s * g`. `c = clamp((gs - 1) + (1 - gh), 0,
//!    1)`.
//! 7. Color Correction: `s = clamp(1 + (color_correction/100) * c, 0, 2)`;
//!    only changed pixels (`c > 0`) are affected: `Y1 = dot(rgb1, coeffs)`,
//!    `rgb2 = Y1 + (rgb1 - Y1) * s`.
//! 8. Midtone Contrast: for `Y2 = dot(rgb2, coeffs)` strictly inside `(0, 1)`,
//!    `Y3 = Y2 + (midtone_contrast/100) * 2 * Y2 * (1 - Y2) * (Y2 - 0.5)` and
//!    `rgb3 = rgb2 * (Y3 / Y2)`; endpoints, negative and HDR luminance are
//!    left untouched.
//! 9. Blend: `b = blend_with_original / 100`; `out = (1 - b) * rgb3 + b * rgb`
//!    with `b == 0` using `rgb3` directly and `b >= 1` the exact identity
//!    (the grade reports `is_identity()` iff `blend_with_original >= 100`).
//!    No output clamp; alpha is always preserved. Any non-finite intermediate
//!    (possible only from pathological extended inputs) leaves the original
//!    pixel untouched.
//!
//! **Stage B temporal contract (bounded, EXACT-sampled; not contiguous).**
//! The smoothing value `W` seconds is resolved on the owner frame grid with
//! the COL-18 bounded symmetric planner (`plan_auto_correct_temporal`):
//! `R = max(1, floor(W * fps) / 2)` for `W > 0`, offsets `{-R, -1, 0, +1, +R}`
//! clamped to the owner range and deduplicated to at most five exact samples.
//! `W == 0` (or a one-frame owner) gives a one-sample current window. `R > 2`
//! is therefore deterministic sparse sampling around the current frame, not a
//! contiguous `0..W` average; a contiguous/variable-length smoothing window is
//! not provided. Temporal smoothing is active only when `auto_amounts` is
//! true; with `auto_amounts=false` the window is inert, the node (when kept
//! for an animation) uses a one-sample plan and no neighbour is requested.
//! `scene_detection == 0` never cuts. A nonzero threshold cuts at an adjacent
//! sample pair when either frame has no eligible pixel or the COL-18
//! histogram CDF-L1/Wasserstein score is `>= threshold`; only the maximal
//! contiguous same-scene run containing the current sample contributes.
//!
//! For each contributing sample frame the unchanged Stage-A auto-amount
//! heuristic (§5.4) is evaluated on that frame itself: its own eligible-luma
//! histogram supplies its own whole-bin black/white clip anchors, its own
//! stretched tone histogram supplies `dark`/`bright`, and its own `(As, Ah)`
//! are produced. The current frame's automatic amounts are the arithmetic
//! mean of those per-frame amounts over the contributing run (equal weight per
//! frame with at least one eligible pixel; empty run frames carry no evidence).
//! That single averaged pair feeds the current frame's masks, gain and colour
//! correction. The current frame's own black/white clip anchors and stretch,
//! its own local box means, and midtone contrast remain current-frame output
//! operations; neighbour colours are never blended into the output. With a
//! one-sample window or current-only contributing run the result is bit-equal
//! to the Stage-A automatic-amount kernel. All temporal rules are Mondrian
//! clean-room semantics, not Adobe/Resolve parity.

use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use mondrian_core::{PropertyValue, TimelineTime, WorkingColorSpace};

use crate::{EffectNode, EffectType};

/// Stored key of the frozen legacy Threshold row.
pub const HIGHLIGHT_RECOVERY_LEGACY_THRESHOLD_PARAMETER: &str = "threshold";
/// Stored key of the frozen legacy Rolloff row.
pub const HIGHLIGHT_RECOVERY_LEGACY_ROLLOFF_PARAMETER: &str = "rolloff";
/// Stored key of the frozen legacy Strength row.
pub const HIGHLIGHT_RECOVERY_LEGACY_STRENGTH_PARAMETER: &str = "strength";

/// The three frozen legacy property IDs, in legacy schema order.
pub const SHADOW_HIGHLIGHT_LEGACY_PARAMETER_IDS: [&str; 3] = [
    HIGHLIGHT_RECOVERY_LEGACY_THRESHOLD_PARAMETER,
    HIGHLIGHT_RECOVERY_LEGACY_ROLLOFF_PARAMETER,
    HIGHLIGHT_RECOVERY_LEGACY_STRENGTH_PARAMETER,
];

/// The twelve Stage-A workbook controls, in workbook/schema and hash order.
pub const SHADOW_HIGHLIGHT_STAGE_A_PARAMETER_IDS: [&str; 12] = [
    "auto_amounts",
    "shadow_amount",
    "highlight_amount",
    "shadow_tonal_width",
    "shadow_radius",
    "highlight_tonal_width",
    "highlight_radius",
    "color_correction",
    "midtone_contrast",
    "black_clip",
    "white_clip",
    "blend_with_original",
];

/// The two Stage-B temporal controls, in schema and hash order.
pub const SHADOW_HIGHLIGHT_TEMPORAL_PARAMETER_IDS: [&str; 2] =
    ["temporal_smoothing", "scene_detection"];

/// Every v2-exclusive stored property ID, in workbook/schema and hash order:
/// the twelve Stage-A controls followed by the two Stage-B temporal controls.
pub const SHADOW_HIGHLIGHT_V2_PARAMETER_IDS: [&str; 14] = [
    "auto_amounts",
    "shadow_amount",
    "highlight_amount",
    "shadow_tonal_width",
    "shadow_radius",
    "highlight_tonal_width",
    "highlight_radius",
    "color_correction",
    "midtone_contrast",
    "black_clip",
    "white_clip",
    "blend_with_original",
    "temporal_smoothing",
    "scene_detection",
];

/// Fixed estimate of the incremental scalar work (tone/histogram prep, up to
/// eight weighted box-filter passes and the final map).
pub const SHADOW_HIGHLIGHT_ESTIMATED_COST: u32 = 8;
/// Peak frame-owned scratch in RGBA-f32 frame equivalents: at most five f32
/// planes (tone, weight, horizontal numerator, horizontal denominator/mean
/// scratch, output mean) = 20 bytes/px, below two RGBA-f32 frames.
pub const SHADOW_HIGHLIGHT_SCRATCH_FRAMES: usize = 2;
/// Minimum tonal-width fraction (width 0 keeps only the extreme tone).
pub const SHADOW_HIGHLIGHT_MIN_TONAL_WIDTH_FRACTION: f32 = 1.0 / 256.0;

/// Workbook default `auto_amounts` (switch off; workbook-first over AE DB).
pub const SHADOW_HIGHLIGHT_DEFAULT_AUTO_AMOUNTS: bool = false;
/// Workbook default `shadow_amount` in `[0, 100]`.
pub const SHADOW_HIGHLIGHT_DEFAULT_SHADOW_AMOUNT: f32 = 50.0;
/// Workbook default `highlight_amount` in `[0, 100]`.
pub const SHADOW_HIGHLIGHT_DEFAULT_HIGHLIGHT_AMOUNT: f32 = 0.0;
/// Workbook default `shadow_tonal_width` in `[0, 100]`.
pub const SHADOW_HIGHLIGHT_DEFAULT_SHADOW_TONAL_WIDTH: f32 = 50.0;
/// Workbook default `shadow_radius` in `[0, 100]` rendered pixels.
pub const SHADOW_HIGHLIGHT_DEFAULT_SHADOW_RADIUS: f32 = 30.0;
/// Workbook default `highlight_tonal_width` in `[0, 100]`.
pub const SHADOW_HIGHLIGHT_DEFAULT_HIGHLIGHT_TONAL_WIDTH: f32 = 50.0;
/// Workbook default `highlight_radius` in `[0, 100]` rendered pixels.
pub const SHADOW_HIGHLIGHT_DEFAULT_HIGHLIGHT_RADIUS: f32 = 30.0;
/// Workbook default `color_correction` in `[-100, 100]`.
pub const SHADOW_HIGHLIGHT_DEFAULT_COLOR_CORRECTION: f32 = 20.0;
/// Workbook default `midtone_contrast` in `[-100, 100]`.
pub const SHADOW_HIGHLIGHT_DEFAULT_MIDTONE_CONTRAST: f32 = 0.0;
/// Workbook default `black_clip` in `[0, 50]` percent.
pub const SHADOW_HIGHLIGHT_DEFAULT_BLACK_CLIP: f32 = 0.01;
/// Workbook default `white_clip` in `[0, 50]` percent.
pub const SHADOW_HIGHLIGHT_DEFAULT_WHITE_CLIP: f32 = 0.01;
/// Workbook default `blend_with_original` in `[0, 100]` percent.
pub const SHADOW_HIGHLIGHT_DEFAULT_BLEND_WITH_ORIGINAL: f32 = 0.0;
/// Workbook default `temporal_smoothing` in seconds.
pub const SHADOW_HIGHLIGHT_DEFAULT_TEMPORAL_SMOOTHING: f32 = 0.0;
/// Workbook default `scene_detection` threshold in `[0, 1]`.
pub const SHADOW_HIGHLIGHT_DEFAULT_SCENE_DETECTION: f32 = 0.0;

/// Upper bound of `shadow_amount`.
pub const SHADOW_HIGHLIGHT_MAX_SHADOW_AMOUNT: f32 = 100.0;
/// Upper bound of `highlight_amount`.
pub const SHADOW_HIGHLIGHT_MAX_HIGHLIGHT_AMOUNT: f32 = 100.0;
/// Upper bound of `shadow_tonal_width`.
pub const SHADOW_HIGHLIGHT_MAX_SHADOW_TONAL_WIDTH: f32 = 100.0;
/// Upper bound of `shadow_radius`.
pub const SHADOW_HIGHLIGHT_MAX_SHADOW_RADIUS: f32 = 100.0;
/// Upper bound of `highlight_tonal_width`.
pub const SHADOW_HIGHLIGHT_MAX_HIGHLIGHT_TONAL_WIDTH: f32 = 100.0;
/// Upper bound of `highlight_radius`.
pub const SHADOW_HIGHLIGHT_MAX_HIGHLIGHT_RADIUS: f32 = 100.0;
/// Lower bound of `color_correction`.
pub const SHADOW_HIGHLIGHT_MIN_COLOR_CORRECTION: f32 = -100.0;
/// Upper bound of `color_correction`.
pub const SHADOW_HIGHLIGHT_MAX_COLOR_CORRECTION: f32 = 100.0;
/// Lower bound of `midtone_contrast`.
pub const SHADOW_HIGHLIGHT_MIN_MIDTONE_CONTRAST: f32 = -100.0;
/// Upper bound of `midtone_contrast`.
pub const SHADOW_HIGHLIGHT_MAX_MIDTONE_CONTRAST: f32 = 100.0;
/// Upper bound of `black_clip` (percent).
pub const SHADOW_HIGHLIGHT_MAX_BLACK_CLIP: f32 = 50.0;
/// Upper bound of `white_clip` (percent).
pub const SHADOW_HIGHLIGHT_MAX_WHITE_CLIP: f32 = 50.0;
/// Upper bound of `blend_with_original` (percent).
pub const SHADOW_HIGHLIGHT_MAX_BLEND_WITH_ORIGINAL: f32 = 100.0;
/// Lower bound of `temporal_smoothing` (seconds).
pub const SHADOW_HIGHLIGHT_MIN_TEMPORAL_SMOOTHING: f32 = 0.0;
/// Upper bound of `temporal_smoothing` (seconds).
pub const SHADOW_HIGHLIGHT_MAX_TEMPORAL_SMOOTHING: f32 = 10.0;
/// Lower bound of `scene_detection`.
pub const SHADOW_HIGHLIGHT_MIN_SCENE_DETECTION: f32 = 0.0;
/// Upper bound of `scene_detection`.
pub const SHADOW_HIGHLIGHT_MAX_SCENE_DETECTION: f32 = 1.0;

/// Deep-shadow auto-mass threshold on `t`.
pub const SHADOW_MASS_TONE: f32 = 0.25;
/// Deep-highlight auto-mass threshold on `t`.
pub const HIGHLIGHT_MASS_TONE: f32 = 0.75;
/// Auto-mass normalisation denominator: 50% of pixels at an extreme = amount 100.
pub const AUTO_MASS_NORMALIZATION: f32 = 0.50;
/// Maximum multiplicative shadow lift at amount 100 and full mask.
pub const SHADOW_MAX_GAIN: f32 = 1.0;
/// Maximum multiplicative highlight attenuation at amount 100 and full mask.
pub const HIGHLIGHT_MAX_ATTENUATION: f32 = 0.75;
/// Midtone contrast curve scale: `Y3 = Y2 + (mc/100) * 2 * Y2 * (1-Y2) * (Y2-.5)`.
pub const MIDTONE_CONTRAST_SCALE: f32 = 2.0;

/// Tone/histogram prep chunk size in pixels (one checkpoint per chunk).
const TONE_PREP_CHUNK: usize = 4_096;
/// Final-map chunk size in pixels (one checkpoint per chunk).
const FINAL_MAP_CHUNK: usize = 4_096;

/// The fourteen authored workbook controls: twelve Stage-A controls plus the
/// two Stage-B temporal controls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowHighlightParameters {
    /// Per-frame auto amounts from the current post-clip tone histogram.
    pub auto_amounts: bool,
    /// Multiplicative shadow lift in `[0, 100]` (ignored when `auto_amounts`).
    pub shadow_amount: f32,
    /// Multiplicative highlight attenuation in `[0, 100]` (ignored when `auto_amounts`).
    pub highlight_amount: f32,
    /// Shadow tonal width in `[0, 100]`.
    pub shadow_tonal_width: f32,
    /// Shadow neighbourhood radius in `[0, 100]` rendered pixels.
    pub shadow_radius: f32,
    /// Highlight tonal width in `[0, 100]`.
    pub highlight_tonal_width: f32,
    /// Highlight neighbourhood radius in `[0, 100]` rendered pixels.
    pub highlight_radius: f32,
    /// Saturation correction of changed pixels in `[-100, 100]`.
    pub color_correction: f32,
    /// Midtone luma contrast in `[-100, 100]`.
    pub midtone_contrast: f32,
    /// Black percentile trim in `[0, 50]` percent.
    pub black_clip: f32,
    /// White percentile trim in `[0, 50]` percent.
    pub white_clip: f32,
    /// Final mix back to the untouched original RGB in `[0, 100]` percent.
    pub blend_with_original: f32,
    /// Bounded symmetric temporal smoothing span in seconds (`0..=10`).
    pub temporal_smoothing: f32,
    /// Scene-cut threshold in `[0, 1]` (`0` disables cuts).
    pub scene_detection: f32,
}

impl Default for ShadowHighlightParameters {
    fn default() -> Self {
        Self {
            auto_amounts: SHADOW_HIGHLIGHT_DEFAULT_AUTO_AMOUNTS,
            shadow_amount: SHADOW_HIGHLIGHT_DEFAULT_SHADOW_AMOUNT,
            highlight_amount: SHADOW_HIGHLIGHT_DEFAULT_HIGHLIGHT_AMOUNT,
            shadow_tonal_width: SHADOW_HIGHLIGHT_DEFAULT_SHADOW_TONAL_WIDTH,
            shadow_radius: SHADOW_HIGHLIGHT_DEFAULT_SHADOW_RADIUS,
            highlight_tonal_width: SHADOW_HIGHLIGHT_DEFAULT_HIGHLIGHT_TONAL_WIDTH,
            highlight_radius: SHADOW_HIGHLIGHT_DEFAULT_HIGHLIGHT_RADIUS,
            color_correction: SHADOW_HIGHLIGHT_DEFAULT_COLOR_CORRECTION,
            midtone_contrast: SHADOW_HIGHLIGHT_DEFAULT_MIDTONE_CONTRAST,
            black_clip: SHADOW_HIGHLIGHT_DEFAULT_BLACK_CLIP,
            white_clip: SHADOW_HIGHLIGHT_DEFAULT_WHITE_CLIP,
            blend_with_original: SHADOW_HIGHLIGHT_DEFAULT_BLEND_WITH_ORIGINAL,
            temporal_smoothing: SHADOW_HIGHLIGHT_DEFAULT_TEMPORAL_SMOOTHING,
            scene_detection: SHADOW_HIGHLIGHT_DEFAULT_SCENE_DETECTION,
        }
    }
}

/// Legacy/v2 structural classification of a `builtin.highlight_recovery` bag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShadowHighlightDialect {
    /// The frozen legacy high-chroma-recovery subset: old `HighlightRecovery` op.
    Legacy,
    /// The complete Stage-A fifteen-property bag (legacy three plus the twelve
    /// Stage-A controls, no temporal key): temporal-off `ShadowHighlight` op.
    ShadowHighlight,
    /// The complete Stage-B seventeen-property bag (legacy three, the twelve
    /// Stage-A controls and both temporal controls): the temporal dialect.
    ShadowHighlightTemporal,
}

/// Why Shadow/Highlight v2 controls or a frame could not be accepted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ShadowHighlightError {
    /// The parameter is NaN or infinite.
    #[error("Shadow/Highlight parameter `{parameter}` must be finite")]
    NonFinite {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The parameter carries a value type other than its declared one.
    #[error("Shadow/Highlight parameter `{parameter}` has an unsupported value type")]
    WrongType {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The validated parameter left its inclusive hard range.
    #[error("Shadow/Highlight parameter `{parameter}` is outside its declared range")]
    OutOfRange {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// A fresh v2 bag is missing a canonical key.
    #[error("Shadow/Highlight bag is missing parameter `{parameter}`")]
    MissingParameter {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The stored bag is not a legacy subset or the complete fresh bag.
    #[error(
        "Shadow/Highlight bag must be a legacy threshold/rolloff/strength subset or the complete fresh v2 bag"
    )]
    MixedDialect,
    /// Shadow/Highlight controls were requested for a different effect type.
    #[error("Shadow/Highlight controls may only be evaluated on builtin.highlight_recovery")]
    WrongEffectType,
    /// Frame dimensions are zero, overflowed, or do not match the pixel buffer.
    #[error(
        "Shadow/Highlight frame dimensions must be non-overflowing and match the pixel buffer"
    )]
    InvalidRaster,
    /// A temporal-op was sent to the single-frame Float32/U8 dispatcher.
    #[error("Shadow/Highlight temporal smoothing requires the bounded temporal window executor")]
    TemporalWindowRequired,
}

/// Normalises a finite value's negative zero to positive zero so the same
/// authored value always compares, hashes and renders identically.
fn canonical_zero(value: f32) -> f32 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

/// Validates finiteness before the inclusive range, so NaN and both infinities
/// are [`ShadowHighlightError::NonFinite`] and never misreported as out of range.
fn validate_parameter(
    parameter: &'static str,
    value: f32,
    minimum: f32,
    maximum: f32,
) -> Result<f32, ShadowHighlightError> {
    if !value.is_finite() {
        return Err(ShadowHighlightError::NonFinite { parameter });
    }
    if !(minimum..=maximum).contains(&value) {
        return Err(ShadowHighlightError::OutOfRange { parameter });
    }
    Ok(canonical_zero(value))
}

/// A validated, canonical Shadow/Highlight Stage-A grade compiled for one
/// working colour space. It holds only the twelve controls and their working
/// space's luminance coefficients; there is no temporal state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowHighlightGrade {
    parameters: ShadowHighlightParameters,
    luminance_coefficients: [f32; 3],
}

impl ShadowHighlightGrade {
    /// Validates and compiles one Shadow/Highlight Stage-A grade.
    ///
    /// Validation follows schema order with finiteness checked before the
    /// inclusive hard range. Negative zero is canonicalised. `auto_amounts` is
    /// a plain Bool with no numeric contract; every other control is a Float
    /// with an inclusive hard range.
    ///
    /// # Errors
    ///
    /// Returns [`ShadowHighlightError::NonFinite`] or
    /// [`ShadowHighlightError::OutOfRange`] naming the failing parameter.
    pub fn new(
        parameters: ShadowHighlightParameters,
        working_color_space: WorkingColorSpace,
    ) -> Result<Self, ShadowHighlightError> {
        let shadow_amount = validate_parameter(
            "shadow_amount",
            parameters.shadow_amount,
            0.0,
            SHADOW_HIGHLIGHT_MAX_SHADOW_AMOUNT,
        )?;
        let highlight_amount = validate_parameter(
            "highlight_amount",
            parameters.highlight_amount,
            0.0,
            SHADOW_HIGHLIGHT_MAX_HIGHLIGHT_AMOUNT,
        )?;
        let shadow_tonal_width = validate_parameter(
            "shadow_tonal_width",
            parameters.shadow_tonal_width,
            0.0,
            SHADOW_HIGHLIGHT_MAX_SHADOW_TONAL_WIDTH,
        )?;
        let shadow_radius = validate_parameter(
            "shadow_radius",
            parameters.shadow_radius,
            0.0,
            SHADOW_HIGHLIGHT_MAX_SHADOW_RADIUS,
        )?;
        let highlight_tonal_width = validate_parameter(
            "highlight_tonal_width",
            parameters.highlight_tonal_width,
            0.0,
            SHADOW_HIGHLIGHT_MAX_HIGHLIGHT_TONAL_WIDTH,
        )?;
        let highlight_radius = validate_parameter(
            "highlight_radius",
            parameters.highlight_radius,
            0.0,
            SHADOW_HIGHLIGHT_MAX_HIGHLIGHT_RADIUS,
        )?;
        let color_correction = validate_parameter(
            "color_correction",
            parameters.color_correction,
            SHADOW_HIGHLIGHT_MIN_COLOR_CORRECTION,
            SHADOW_HIGHLIGHT_MAX_COLOR_CORRECTION,
        )?;
        let midtone_contrast = validate_parameter(
            "midtone_contrast",
            parameters.midtone_contrast,
            SHADOW_HIGHLIGHT_MIN_MIDTONE_CONTRAST,
            SHADOW_HIGHLIGHT_MAX_MIDTONE_CONTRAST,
        )?;
        let black_clip = validate_parameter(
            "black_clip",
            parameters.black_clip,
            0.0,
            SHADOW_HIGHLIGHT_MAX_BLACK_CLIP,
        )?;
        let white_clip = validate_parameter(
            "white_clip",
            parameters.white_clip,
            0.0,
            SHADOW_HIGHLIGHT_MAX_WHITE_CLIP,
        )?;
        let blend_with_original = validate_parameter(
            "blend_with_original",
            parameters.blend_with_original,
            0.0,
            SHADOW_HIGHLIGHT_MAX_BLEND_WITH_ORIGINAL,
        )?;
        let temporal_smoothing = validate_parameter(
            "temporal_smoothing",
            parameters.temporal_smoothing,
            SHADOW_HIGHLIGHT_MIN_TEMPORAL_SMOOTHING,
            SHADOW_HIGHLIGHT_MAX_TEMPORAL_SMOOTHING,
        )?;
        let scene_detection = validate_parameter(
            "scene_detection",
            parameters.scene_detection,
            SHADOW_HIGHLIGHT_MIN_SCENE_DETECTION,
            SHADOW_HIGHLIGHT_MAX_SCENE_DETECTION,
        )?;
        Ok(Self {
            parameters: ShadowHighlightParameters {
                auto_amounts: parameters.auto_amounts,
                shadow_amount,
                highlight_amount,
                shadow_tonal_width,
                shadow_radius,
                highlight_tonal_width,
                highlight_radius,
                color_correction,
                midtone_contrast,
                black_clip,
                white_clip,
                blend_with_original,
                temporal_smoothing,
                scene_detection,
            },
            luminance_coefficients: working_color_space.luminance_coefficients(),
        })
    }

    /// The canonical validated parameters.
    #[must_use]
    pub const fn parameters(&self) -> &ShadowHighlightParameters {
        &self.parameters
    }

    /// Integer repeat-edge box radii. Unused manual masks share the active
    /// mask's neighbourhood, so both backends can avoid the second sum.
    #[must_use]
    pub fn local_radii(&self) -> [u32; 2] {
        let p = self.parameters;
        let shadow = kernel_half_width(p.shadow_radius) as u32;
        let highlight = kernel_half_width(p.highlight_radius) as u32;
        if !p.auto_amounts {
            if p.highlight_amount == 0.0 {
                return [shadow; 2];
            }
            if p.shadow_amount == 0.0 {
                return [highlight; 2];
            }
        }
        [shadow, highlight]
    }

    /// Device uniform for a selected frame in chronological order.
    /// The caller bounds the slot to the resolved one-to-five frame window.
    #[must_use]
    pub fn gpu_controls(&self, slot: usize) -> [[f32; 4]; 5] {
        let p = self.parameters;
        let [r, g, b] = self.luminance_coefficients;
        let [shadow, highlight] = self.local_radii();
        let fraction = |width: f32| (width / 100.).max(SHADOW_HIGHLIGHT_MIN_TONAL_WIDTH_FRACTION);
        [
            [r, g, b, slot as f32],
            [
                shadow as f32,
                highlight as f32,
                fraction(p.shadow_tonal_width),
                fraction(p.highlight_tonal_width),
            ],
            [
                p.shadow_amount / 100.,
                p.highlight_amount / 100.,
                f32::from(p.auto_amounts),
                AUTO_MASS_NORMALIZATION,
            ],
            [
                SHADOW_MAX_GAIN,
                HIGHLIGHT_MAX_ATTENUATION,
                MIDTONE_CONTRAST_SCALE,
                p.color_correction / 100.,
            ],
            [
                p.midtone_contrast / 100.,
                p.blend_with_original / 100.,
                SHADOW_MASS_TONE,
                HIGHLIGHT_MASS_TONE,
            ],
        ]
    }

    /// Exact working-space CIE Y coefficients.
    #[must_use]
    pub const fn luminance_coefficients(&self) -> [f32; 3] {
        self.luminance_coefficients
    }

    /// Resolved bounded temporal smoothing span in seconds.
    #[must_use]
    pub const fn temporal_smoothing_seconds(&self) -> f32 {
        self.parameters.temporal_smoothing
    }

    /// Resolved scene-cut threshold in `[0, 1]`.
    #[must_use]
    pub const fn scene_detection(&self) -> f32 {
        self.parameters.scene_detection
    }

    /// Whether the configuration is the exact identity.
    ///
    /// Per the Stage-A contract this is true iff `blend_with_original >= 100`.
    /// Every other configuration is a non-identity grade even when a
    /// particular frame happens to render unchanged (for example a flat
    /// mid-gray frame under the default controls).
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.parameters.blend_with_original >= SHADOW_HIGHLIGHT_MAX_BLEND_WITH_ORIGINAL
    }

    /// Hashes the temporal-off Stage-A op identity and every effective input in
    /// fixed order: tag `198`, the Bool as one byte, the eleven Stage-A Floats
    /// in schema order as their bit patterns, then the three working-space
    /// luminance coefficients (negative zero canonicalised).
    ///
    /// All twelve Stage-A controls are hashed even when `auto_amounts` ignores
    /// the manual amounts or a stage is a no-op. The two temporal controls are
    /// deliberately absent from this temporal-off identity: they are inert
    /// without a temporal window, so a Stage-A bag and a fresh default bag
    /// (temporal controls at 0/0) produce the exact same Stage-A hash bytes.
    /// The three inert legacy rows are also absent.
    pub fn hash_state(&self, state: &mut impl Hasher) {
        crate::effect::identity::SignatureTag::ShadowHighlight.write(state);
        self.hash_static_controls(state);
    }

    pub(crate) fn hash_static_controls(&self, state: &mut impl Hasher) {
        self.hash_effective_controls(state, false);
    }

    /// Hashes the effective controls shared by both op identities. With
    /// `include_temporal` the two resolved temporal controls follow the eleven
    /// Stage-A Floats (schema order) before the luminance coefficients.
    fn hash_effective_controls(&self, state: &mut impl Hasher, include_temporal: bool) {
        u8::from(self.parameters.auto_amounts).hash(state);
        let p = &self.parameters;
        for value in [
            p.shadow_amount,
            p.highlight_amount,
            p.shadow_tonal_width,
            p.shadow_radius,
            p.highlight_tonal_width,
            p.highlight_radius,
            p.color_correction,
            p.midtone_contrast,
            p.black_clip,
            p.white_clip,
            p.blend_with_original,
        ] {
            value.to_bits().hash(state);
        }
        if include_temporal {
            p.temporal_smoothing.to_bits().hash(state);
            p.scene_detection.to_bits().hash(state);
        }
        for value in self.luminance_coefficients {
            canonical_zero(value).to_bits().hash(state);
        }
    }

    /// Hashes the temporal op payload *excluding* the leading tag: all fourteen
    /// resolved workbook controls in schema order (Bool, the eleven Stage-A
    /// Floats, the two temporal Floats) followed by the working-space
    /// coefficients. The caller writes tag `200` and then the resolved plan.
    pub fn temporal_hash_state(&self, state: &mut impl Hasher) {
        self.hash_effective_controls(state, true);
    }
}

impl Default for ShadowHighlightGrade {
    /// The fresh workbook defaults compiled for the default working space.
    fn default() -> Self {
        Self::new(
            ShadowHighlightParameters::default(),
            WorkingColorSpace::LinearRec709,
        )
        .expect("the documented Shadow/Highlight defaults are in range")
    }
}

/// Definition-stable identity of one builtin Highlight Recovery parameter.
fn shadow_highlight_parameter_id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::HighlightRecovery
        .parameter_id(parameter)
        .expect("builtin Highlight Recovery parameter identity")
}

/// Whether the bag stores one definition-stable parameter identity, regardless
/// of instance-scoped authoring paths (placed clips namespace paths).
fn has_parameter(effect: &EffectNode, parameter: &str) -> bool {
    let expected = shadow_highlight_parameter_id(parameter);
    effect
        .properties
        .iter()
        .any(|(_, property)| property.descriptor.parameter_id() == &expected)
}

/// Structural presentation predicate: true when a Highlight Recovery bag
/// stores at least one of the fourteen v2-exclusive keys (twelve Stage-A or
/// two Stage-B), even when the rest of the bag is malformed. Legacy bags
/// store none of them. Definition-stable identity keeps the answer unchanged
/// after clip placement namespaces the authoring paths.
#[must_use]
pub fn shadow_highlight_uses_shadow_highlight_dialect(effect: &EffectNode) -> bool {
    if effect.effect_type != EffectType::HighlightRecovery {
        return false;
    }
    SHADOW_HIGHLIGHT_V2_PARAMETER_IDS
        .iter()
        .any(|parameter| has_parameter(effect, parameter))
}

/// Classifies a Highlight Recovery bag and enforces the complete-bag rule.
///
/// * The legacy dialect is any saved subset of `threshold`/`rolloff`/`strength`
///   with no v2 key and no other key.
/// * A bag storing either Stage-B temporal key selects the temporal dialect,
///   which must carry exactly the seventeen canonical descriptors (legacy
///   three + Stage-A twelve + temporal two). A missing temporal key in such a
///   bag is `MissingParameter`; temporal keys are never backfilled.
/// * A bag storing only Stage-A keys (no temporal key) selects the Stage-A
///   dialect, which must carry exactly the fifteen canonical descriptors.
///   That preserved Stage-A bag is accepted as temporal-off (smoothing 0,
///   scene 0).
///
/// Partial, mixed, duplicate and extra-key bags fail closed; nothing is
/// defaulted, inferred or migrated. Removing *both* temporal keys from a
/// Stage-B bag yields a structurally valid Stage-A bag by construction.
///
/// # Errors
///
/// Returns [`ShadowHighlightError::WrongEffectType`] for another effect,
/// [`ShadowHighlightError::MissingParameter`] for an incomplete Stage-A or
/// Stage-B bag and [`ShadowHighlightError::MixedDialect`] for duplicate, extra
/// or non-canonical keys.
pub fn shadow_highlight_dialect(
    effect: &EffectNode,
) -> Result<ShadowHighlightDialect, ShadowHighlightError> {
    if effect.effect_type != EffectType::HighlightRecovery {
        return Err(ShadowHighlightError::WrongEffectType);
    }
    let stored = effect
        .properties
        .iter()
        .map(|(_, property)| property.descriptor.parameter_id())
        .collect::<Vec<&mondrian_core::ParameterId>>();
    let mut unique = HashSet::with_capacity(stored.len());
    for parameter_id in &stored {
        if !unique.insert(*parameter_id) {
            return Err(ShadowHighlightError::MixedDialect);
        }
    }
    let has = |parameter: &str| {
        let expected = shadow_highlight_parameter_id(parameter);
        stored.contains(&&expected)
    };
    let has_stage_a = SHADOW_HIGHLIGHT_STAGE_A_PARAMETER_IDS.iter().any(|parameter| has(parameter));
    let has_temporal =
        SHADOW_HIGHLIGHT_TEMPORAL_PARAMETER_IDS.iter().any(|parameter| has(parameter));
    if !has_stage_a && !has_temporal {
        let only_legacy = stored.iter().all(|parameter_id| {
            SHADOW_HIGHLIGHT_LEGACY_PARAMETER_IDS
                .iter()
                .any(|parameter| shadow_highlight_parameter_id(parameter) == **parameter_id)
        });
        if !only_legacy {
            return Err(ShadowHighlightError::MixedDialect);
        }
        return Ok(ShadowHighlightDialect::Legacy);
    }
    if has_temporal {
        for parameter in SHADOW_HIGHLIGHT_LEGACY_PARAMETER_IDS
            .into_iter()
            .chain(SHADOW_HIGHLIGHT_STAGE_A_PARAMETER_IDS)
            .chain(SHADOW_HIGHLIGHT_TEMPORAL_PARAMETER_IDS)
        {
            if !has(parameter) {
                return Err(ShadowHighlightError::MissingParameter { parameter });
            }
        }
        if stored.len()
            != SHADOW_HIGHLIGHT_LEGACY_PARAMETER_IDS.len()
                + SHADOW_HIGHLIGHT_STAGE_A_PARAMETER_IDS.len()
                + SHADOW_HIGHLIGHT_TEMPORAL_PARAMETER_IDS.len()
        {
            return Err(ShadowHighlightError::MixedDialect);
        }
        return Ok(ShadowHighlightDialect::ShadowHighlightTemporal);
    }
    for parameter in SHADOW_HIGHLIGHT_LEGACY_PARAMETER_IDS
        .into_iter()
        .chain(SHADOW_HIGHLIGHT_STAGE_A_PARAMETER_IDS)
    {
        if !has(parameter) {
            return Err(ShadowHighlightError::MissingParameter { parameter });
        }
    }
    if stored.len()
        != SHADOW_HIGHLIGHT_LEGACY_PARAMETER_IDS.len()
            + SHADOW_HIGHLIGHT_STAGE_A_PARAMETER_IDS.len()
    {
        return Err(ShadowHighlightError::MixedDialect);
    }
    Ok(ShadowHighlightDialect::ShadowHighlight)
}

/// Evaluates a Highlight Recovery node at `time` and `working_color_space`.
///
/// Returns `Ok(None)` for the frozen legacy dialect (the caller keeps the old
/// `threshold`/`rolloff`/`strength` path). A v2 node returns the validated
/// canonical grade; the legacy three values are never read in that dialect.
/// Every v2 property is evaluated at the exact authored time and validated, so
/// animated values are checked per frame. Any failure is a typed error naming
/// the parameter; the caller must fail closed as `InvalidAuthorState` and
/// never fall back to legacy.
///
/// # Errors
///
/// Propagates structural/dialect errors from [`shadow_highlight_dialect`], the
/// value readers and [`ShadowHighlightGrade::new`].
pub fn shadow_highlight_grade_from_node(
    effect: &EffectNode,
    time: TimelineTime,
    working_color_space: WorkingColorSpace,
) -> Result<Option<ShadowHighlightGrade>, ShadowHighlightError> {
    let dialect = shadow_highlight_dialect(effect)?;
    if dialect == ShadowHighlightDialect::Legacy {
        return Ok(None);
    }
    let value = |parameter: &'static str| -> Result<PropertyValue, ShadowHighlightError> {
        effect
            .evaluate_parameter(&shadow_highlight_parameter_id(parameter), time)
            .ok_or(ShadowHighlightError::MissingParameter { parameter })
    };
    let number = |parameter: &'static str| -> Result<f32, ShadowHighlightError> {
        match value(parameter)? {
            PropertyValue::Float(number) => Ok(number),
            _ => Err(ShadowHighlightError::WrongType { parameter }),
        }
    };
    let auto_amounts = match value("auto_amounts")? {
        PropertyValue::Bool(flag) => flag,
        _ => {
            return Err(ShadowHighlightError::WrongType { parameter: "auto_amounts" });
        }
    };
    // A validated Stage-A bag (fifteen descriptors, no temporal key) is
    // explicitly temporal-off: both temporal controls resolve to their
    // documented zero defaults. The Stage-B dialect guarantees both keys are
    // present, so `None` there is a missing (not defaulted) parameter.
    let temporal_number =
        |parameter: &'static str, fallback: f32| -> Result<f32, ShadowHighlightError> {
            match effect.evaluate_parameter(&shadow_highlight_parameter_id(parameter), time) {
                Some(PropertyValue::Float(number)) => Ok(number),
                Some(_) => Err(ShadowHighlightError::WrongType { parameter }),
                None if dialect == ShadowHighlightDialect::ShadowHighlight => Ok(fallback),
                None => Err(ShadowHighlightError::MissingParameter { parameter }),
            }
        };
    let parameters = ShadowHighlightParameters {
        auto_amounts,
        shadow_amount: number("shadow_amount")?,
        highlight_amount: number("highlight_amount")?,
        shadow_tonal_width: number("shadow_tonal_width")?,
        shadow_radius: number("shadow_radius")?,
        highlight_tonal_width: number("highlight_tonal_width")?,
        highlight_radius: number("highlight_radius")?,
        color_correction: number("color_correction")?,
        midtone_contrast: number("midtone_contrast")?,
        black_clip: number("black_clip")?,
        white_clip: number("white_clip")?,
        blend_with_original: number("blend_with_original")?,
        temporal_smoothing: temporal_number(
            "temporal_smoothing",
            SHADOW_HIGHLIGHT_DEFAULT_TEMPORAL_SMOOTHING,
        )?,
        scene_detection: temporal_number(
            "scene_detection",
            SHADOW_HIGHLIGHT_DEFAULT_SCENE_DETECTION,
        )?,
    };
    Ok(Some(ShadowHighlightGrade::new(
        parameters,
        working_color_space,
    )?))
}

/// Whether the instance can ever activate bounded temporal smoothing.
///
/// `temporal_smoothing` only matters when `auto_amounts` can be true; scene
/// detection only matters while smoothing is on. A statically 100% blend is
/// the universal identity and declares no temporal capability. Any animated
/// `auto_amounts`/`temporal_smoothing` (or unreadable invalid static value)
/// keeps the instance temporal-capable so node presence is stable across all
/// output times, exactly like COL-18's `is_temporal_capable`; the builder
/// resolves the actual values at the output time.
pub(crate) fn shadow_highlight_temporal_capability(
    auto_animated: bool,
    auto_static: Option<bool>,
    smoothing_animated: bool,
    smoothing_static: Option<f32>,
    blend_animated: bool,
    blend_static: Option<f32>,
) -> bool {
    let identity_forever =
        !blend_animated && blend_static == Some(SHADOW_HIGHLIGHT_MAX_BLEND_WITH_ORIGINAL);
    if identity_forever {
        return false;
    }
    let auto_capable = auto_animated || auto_static != Some(false);
    let smoothing_capable = smoothing_animated
        || smoothing_static.is_none_or(|seconds| {
            !seconds.is_finite()
                || !(SHADOW_HIGHLIGHT_MIN_TEMPORAL_SMOOTHING
                    ..=SHADOW_HIGHLIGHT_MAX_TEMPORAL_SMOOTHING)
                    .contains(&seconds)
                || seconds > 0.0
        });
    auto_capable && smoothing_capable
}

/// Read an unanimated Bool control; `None` means animated or wrong-type.
fn static_bool_control(effect: &EffectNode, parameter: &str, fallback: bool) -> Option<bool> {
    let id = shadow_highlight_parameter_id(parameter);
    if crate::auto_correct::parameter_is_animated(effect, &id) {
        return None;
    }
    match effect.evaluate_parameter(&id, TimelineTime::ZERO) {
        None => Some(fallback),
        Some(PropertyValue::Bool(value)) => Some(value),
        Some(_) => None,
    }
}

/// Read an unanimated Float control; `None` means animated or wrong-type.
fn static_float_control(effect: &EffectNode, parameter: &str, fallback: f32) -> Option<f32> {
    let id = shadow_highlight_parameter_id(parameter);
    if crate::auto_correct::parameter_is_animated(effect, &id) {
        return None;
    }
    match effect.evaluate_parameter(&id, TimelineTime::ZERO) {
        None => Some(fallback),
        Some(PropertyValue::Float(value)) => Some(value),
        Some(_) => None,
    }
}

/// Instance-level temporal capability used by both `author_time_extent` and
/// the graph builder. Stage-A bags (missing temporal keys) are temporal-off
/// because their smoothing falls back to zero and is not animated.
pub(crate) fn shadow_highlight_is_temporal_capable(effect: &EffectNode) -> bool {
    let auto_animated = crate::auto_correct::parameter_is_animated(
        effect,
        &shadow_highlight_parameter_id("auto_amounts"),
    );
    let smoothing_animated = crate::auto_correct::parameter_is_animated(
        effect,
        &shadow_highlight_parameter_id("temporal_smoothing"),
    );
    let blend_animated = crate::auto_correct::parameter_is_animated(
        effect,
        &shadow_highlight_parameter_id("blend_with_original"),
    );
    let auto_static = static_bool_control(
        effect,
        "auto_amounts",
        SHADOW_HIGHLIGHT_DEFAULT_AUTO_AMOUNTS,
    );
    let smoothing_static = static_float_control(
        effect,
        "temporal_smoothing",
        SHADOW_HIGHLIGHT_DEFAULT_TEMPORAL_SMOOTHING,
    );
    let blend_static = static_float_control(
        effect,
        "blend_with_original",
        SHADOW_HIGHLIGHT_DEFAULT_BLEND_WITH_ORIGINAL,
    );
    shadow_highlight_temporal_capability(
        auto_animated,
        auto_static,
        smoothing_animated,
        smoothing_static,
        blend_animated,
        blend_static,
    )
}

/// Declared primary temporal input extent for one authored Highlight Recovery.
///
/// Temporal-capable instances (see [`shadow_highlight_is_temporal_capable`])
/// declare the conservative symmetric `±available_range.duration` envelope;
/// the op's own requirement stays tight to the resolved shifts. Temporal-off
/// instances (every legacy and Stage-A-compatible bag, every static
/// `auto_amounts=false` or static `temporal_smoothing=0` instance, and a
/// statically 100% blend) keep `CURRENT_FRAME`. Without a frame grid the floor
/// is `UNBOUNDED`, and the builder fails closed for temporal capability.
pub(crate) fn author_time_extent(
    effect: &EffectNode,
    frame_context: Option<crate::EffectFrameContext>,
) -> crate::EffectTemporalInputExtent {
    use crate::EffectTemporalInputExtent;

    if !shadow_highlight_is_temporal_capable(effect) {
        return EffectTemporalInputExtent::CURRENT_FRAME;
    }
    let Some(frame) = frame_context else {
        return EffectTemporalInputExtent::UNBOUNDED;
    };
    let span = crate::EffectTemporalSpan::Finite(frame.available_range().duration);
    EffectTemporalInputExtent { past: span, future: span }
}

/// Keeps Shadow/Highlight v2 authoring errors parameter-named when the generic
/// property-schema gate rejects a tampered or reopened node first. Legacy bags
/// return `None` here and keep the generic legacy validation message.
pub(crate) fn authored_validation_reason(effect: &EffectNode) -> Option<String> {
    if effect.effect_type != EffectType::HighlightRecovery {
        return None;
    }
    shadow_highlight_grade_from_node(effect, TimelineTime::ZERO, WorkingColorSpace::LinearRec709)
        .err()
        .map(|error| error.to_string())
}

/// Working-space linear luminance `dot(rgb, coefficients)` in fixed order.
#[inline]
fn luminance(rgb: [f32; 3], coefficients: [f32; 3]) -> f32 {
    rgb[0] * coefficients[0] + rgb[1] * coefficients[1] + rgb[2] * coefficients[2]
}

/// Returns the finite positive working-space luma for a participating pixel.
/// Non-finite RGB/A, non-positive alpha, pure-black/negative-luma and
/// overflowed-luma pixels return `None` and are left byte-identical.
#[inline]
fn active_luma(pixel: &[f32; 4], coefficients: [f32; 3]) -> Option<f32> {
    if !pixel.iter().all(|value| value.is_finite()) || pixel[3] <= 0.0 {
        return None;
    }
    let y = luminance([pixel[0], pixel[1], pixel[2]], coefficients);
    (y.is_finite() && y > 0.0).then_some(y)
}

/// The authored 8-bit tone quantization `round(clamp(tone, 0, 1) * 255)`.
#[inline]
fn quantize_tone(tone: f32) -> u8 {
    (tone.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Shadow tonal weight `ws(x)` for width `[0, 100]`.
#[inline]
fn shadow_tonal_weight(tone: f32, tonal_width: f32) -> f32 {
    let fraction = (tonal_width / 100.0).max(SHADOW_HIGHLIGHT_MIN_TONAL_WIDTH_FRACTION);
    (1.0 - tone / fraction).clamp(0.0, 1.0)
}

/// Highlight tonal weight `wh(x)` for width `[0, 100]`.
#[inline]
fn highlight_tonal_weight(tone: f32, tonal_width: f32) -> f32 {
    let fraction = (tonal_width / 100.0).max(SHADOW_HIGHLIGHT_MIN_TONAL_WIDTH_FRACTION);
    let floor = 1.0 - fraction;
    ((tone - floor) / fraction).clamp(0.0, 1.0)
}

/// The Stage-A auto-amount heuristic from the post-clip 256-bin tone
/// histogram: `dark = count(bin/255 < 0.25) / N`, `bright = count(bin/255 >
/// 0.75) / N`, then `100 * mass / 0.50` clamped to `0..=100`.
fn auto_amounts(histogram: &[u64; 256], count: u64) -> (f32, f32) {
    let mut dark = 0u64;
    let mut bright = 0u64;
    for (bin, sample_count) in histogram.iter().enumerate() {
        let bin_tone = bin as f32 / 255.0;
        if bin_tone < SHADOW_MASS_TONE {
            dark = dark.saturating_add(*sample_count);
        }
        if bin_tone > HIGHLIGHT_MASS_TONE {
            bright = bright.saturating_add(*sample_count);
        }
    }
    let denominator = count as f32;
    let shadow = (100.0 * (dark as f32 / denominator) / AUTO_MASS_NORMALIZATION).clamp(0.0, 100.0);
    let highlight =
        (100.0 * (bright as f32 / denominator) / AUTO_MASS_NORMALIZATION).clamp(0.0, 100.0);
    (shadow, highlight)
}

/// Box-filter half-width `k = max(1, round(radius))` in frame pixels.
#[inline]
fn kernel_half_width(radius: f32) -> usize {
    (radius.round() as usize).max(1)
}

/// Clamps a window coordinate into `[0, extent - 1]`, repeating edge pixels.
#[inline]
fn clamp_window_index(index: isize, extent: usize) -> usize {
    index.clamp(0, extent as isize - 1) as usize
}

/// Horizontal weighted box-filter pass (repeat-edge clamped window).
///
/// For each pixel the horizontal numerator `sum(w * t)` over the clamped
/// `[x-k, x+k]` window (repeating border coordinates) is written to
/// `numerator`; the horizontal denominator `sum(w)` is written to
/// `denominator`. Both use f64 running sums and are cast to f32. The window is
/// slid by removing one copy of `clamp(x-k)` and adding one copy of
/// `clamp(x+k+1)` per column.
#[allow(clippy::too_many_arguments)]
fn box_mean_horizontal<E>(
    tone: &[f32],
    weight: &[f32],
    width: usize,
    height: usize,
    k: usize,
    numerator: &mut [f32],
    denominator: &mut [f32],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    for row in 0..height {
        checkpoint()?;
        let row_start = row * width;
        let mut sum = 0.0_f64;
        let mut weights = 0.0_f64;
        for offset in 0..=2 * k {
            let column = clamp_window_index(offset as isize - k as isize, width);
            let index = row_start + column;
            sum += f64::from(weight[index]) * f64::from(tone[index]);
            weights += f64::from(weight[index]);
        }
        for column in 0..width {
            let index = row_start + column;
            numerator[index] = sum as f32;
            denominator[index] = weights as f32;
            if column + 1 < width {
                let remove = clamp_window_index(column as isize - k as isize, width);
                let add = clamp_window_index(column as isize + 1 + k as isize, width);
                let remove_index = row_start + remove;
                let add_index = row_start + add;
                sum += f64::from(weight[add_index]) * f64::from(tone[add_index])
                    - f64::from(weight[remove_index]) * f64::from(tone[remove_index]);
                weights += f64::from(weight[add_index]) - f64::from(weight[remove_index]);
            }
        }
    }
    Ok(())
}

/// Vertical weighted box-filter pass (repeat-edge clamped window).
///
/// Combines the horizontal numerator/denominator planes with sliding row
/// accumulators (f64) and writes `sum(w*t) / sum(w)` to `out`, falling back to
/// the pixel's own tone when the window contains no eligible pixel. The
/// window's row multiset slides by removing one copy of `clamp(y-k)` and adding
/// one copy of `clamp(y+k+1)` per row.
#[allow(clippy::too_many_arguments)]
fn box_mean_vertical<E>(
    tone: &[f32],
    width: usize,
    height: usize,
    k: usize,
    numerator: &[f32],
    denominator: &[f32],
    out: &mut [f32],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    // A single scanline repeats the same horizontal sums for every row.
    // Cancel that exact integer factor to avoid two width-sized f64 planes
    // exceeding the declared two-frame allowance on 1-row rasters.
    if height == 1 {
        checkpoint()?;
        for column in 0..width {
            out[column] = if denominator[column] > 0.0 {
                (f64::from(numerator[column]) / f64::from(denominator[column])) as f32
            } else {
                tone[column]
            };
        }
        return Ok(());
    }
    let mut sums = vec![0.0_f64; width];
    let mut weights = vec![0.0_f64; width];
    for offset in 0..=2 * k {
        if offset > 0
            && offset.saturating_mul(width) / TONE_PREP_CHUNK
                != (offset - 1).saturating_mul(width) / TONE_PREP_CHUNK
        {
            checkpoint()?;
        }
        let row = clamp_window_index(offset as isize - k as isize, height);
        let row_start = row * width;
        for column in 0..width {
            let index = row_start + column;
            sums[column] += f64::from(numerator[index]);
            weights[column] += f64::from(denominator[index]);
        }
    }
    for row in 0..height {
        checkpoint()?;
        let row_start = row * width;
        for column in 0..width {
            let index = row_start + column;
            out[index] = if weights[column] > 0.0 {
                (sums[column] / weights[column]) as f32
            } else {
                tone[index]
            };
        }
        if row + 1 < height {
            let remove_row = clamp_window_index(row as isize - k as isize, height);
            let add_row = clamp_window_index(row as isize + 1 + k as isize, height);
            let remove_start = remove_row * width;
            let add_start = add_row * width;
            for column in 0..width {
                let remove = remove_start + column;
                let add = add_start + column;
                sums[column] += f64::from(numerator[add]) - f64::from(numerator[remove]);
                weights[column] += f64::from(denominator[add]) - f64::from(denominator[remove]);
            }
        }
    }
    Ok(())
}

/// Applies one validated Shadow/Highlight Stage-A grade in place to a full
/// frame of straight working-space RGBA Float32 pixels.
///
/// Returns `Ok(true)` when any output RGB bit differs from its input and
/// `Ok(false)` for the exact identity, an empty frame or a frame with no
/// eligible pixels. Zero-sized frames and dimension mismatches return
/// `Ok(false)` for zero dimensions and [`ShadowHighlightError::InvalidRaster`]
/// for overflow or a buffer-length mismatch.
///
/// # Errors
///
/// Returns [`ShadowHighlightError::InvalidRaster`] when non-zero dimensions
/// overflow or do not match `pixels.len()`.
pub fn shadow_highlight_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &ShadowHighlightGrade,
) -> Result<bool, ShadowHighlightError> {
    if width == 0 || height == 0 {
        return Ok(false);
    }
    let Some(pixel_count) = width.checked_mul(height) else {
        return Err(ShadowHighlightError::InvalidRaster);
    };
    if pixels.len() != pixel_count {
        return Err(ShadowHighlightError::InvalidRaster);
    }
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    apply_shadow_highlight_f32_controlled(pixels, width, height, *grade, &mut checkpoint)
        .map_err(|never| match never {})
}

/// Applies the temporal-off Stage-A pipeline in place to one full-frame CPU
/// Float32 buffer with cooperative cancellation.
///
/// horizontal numerator, denominator and output mean) = 20 bytes/px, plus
/// two f64 scanlines for rasters with at least two rows (at most 8 bytes/px).
/// The weight plane is reused as the highlight output mean after its
/// horizontal pass. Equal effective radii share one mean plane.
///
/// Checkpoints fire once at entry, once per 4096-pixel tone/histogram prep
/// chunk (twice: `Yc` histogram then stretched-tone histogram), once per row
/// of the horizontal and vertical box-filter passes for each distinct radius,
/// once per 4096-pixel final-map chunk and once after the final map. A
/// checkpoint error is propagated immediately; the caller owns the partially
/// written private buffer and must not publish it. Returns `Ok(false)` for
/// zero-sized or mismatched buffers without touching them, for the exact
/// identity and for frames with no eligible pixels.
///
/// # Errors
///
/// Propagates the first error returned by `checkpoint`.
pub(crate) fn apply_shadow_highlight_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: ShadowHighlightGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    apply_shadow_highlight_with_amounts_controlled(pixels, width, height, grade, None, checkpoint)
}

/// Insert the current amounts once their post-clip histogram is available.
/// The chronological f64 sum preserves the prior reduction order exactly.
#[derive(Default)]
struct AmountWindow {
    current: usize,
    samples: [Option<(f32, f32)>; crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES],
}

impl AmountWindow {
    fn resolve(mut self, current: (f32, f32)) -> (f32, f32) {
        self.samples[self.current] = Some(current);
        let mut shadow = 0.0_f64;
        let mut highlight = 0.0_f64;
        let mut count = 0_u32;
        for (s, h) in self.samples.into_iter().flatten() {
            shadow += f64::from(s);
            highlight += f64::from(h);
            count += 1;
        }
        (
            (shadow / f64::from(count)) as f32,
            (highlight / f64::from(count)) as f32,
        )
    }
}

/// Shared current-frame pipeline. Neighbours supply amounts only.
fn apply_shadow_highlight_with_amounts_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: ShadowHighlightGrade,
    neighbours: Option<AmountWindow>,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    checkpoint()?;
    if width == 0 || height == 0 {
        return Ok(false);
    }
    let Some(pixel_count) = width.checked_mul(height) else {
        return Ok(false);
    };
    if pixels.len() != pixel_count || grade.is_identity() {
        return Ok(false);
    }
    let parameters = grade.parameters;
    let coefficients = grade.luminance_coefficients;

    // Pass 1: eligible mask, Yc tone and the black/white-clip anchor histogram.
    let mut tone = vec![0.0_f32; pixel_count];
    let mut weight = vec![0.0_f32; pixel_count];
    let mut raw_histogram = [0_u64; 256];
    let mut count = 0_u64;
    for chunk_start in (0..pixel_count).step_by(TONE_PREP_CHUNK) {
        checkpoint()?;
        let chunk_end = (chunk_start + TONE_PREP_CHUNK).min(pixel_count);
        for index in chunk_start..chunk_end {
            let pixel = pixels[index];
            let Some(y) = active_luma(&pixel, coefficients) else {
                continue;
            };
            let yc = y.clamp(0.0, 1.0);
            tone[index] = yc;
            weight[index] = 1.0;
            raw_histogram[usize::from(quantize_tone(yc))] += 1;
            count += 1;
        }
    }
    if count == 0 {
        return Ok(false);
    }

    let lo = f32::from(crate::auto_correct::lower_trim_bin(
        &raw_histogram,
        count,
        parameters.black_clip,
    )) / 255.0;
    let hi = f32::from(crate::auto_correct::upper_trim_bin(
        &raw_histogram,
        count,
        parameters.white_clip,
    )) / 255.0;

    // Pass 2: black/white-clip luma stretch and the post-clip tone histogram.
    let mut tone_histogram = [0_u64; 256];
    for chunk_start in (0..pixel_count).step_by(TONE_PREP_CHUNK) {
        checkpoint()?;
        let chunk_end = (chunk_start + TONE_PREP_CHUNK).min(pixel_count);
        for index in chunk_start..chunk_end {
            if weight[index] == 0.0 {
                continue;
            }
            let yc = tone[index];
            let stretched = if hi > lo {
                ((yc - lo) / (hi - lo)).clamp(0.0, 1.0)
            } else {
                yc
            };
            tone[index] = stretched;
            if parameters.auto_amounts {
                tone_histogram[usize::from(quantize_tone(stretched))] += 1;
            }
        }
    }

    let (shadow_amount, highlight_amount) = if parameters.auto_amounts {
        let current = auto_amounts(&tone_histogram, count);
        neighbours.map_or(current, |window| window.resolve(current))
    } else {
        (parameters.shadow_amount, parameters.highlight_amount)
    };

    // Local radius means. Five planes: tone, weight (weights, then the
    // highlight mean when radii differ), horizontal numerator, horizontal
    // denominator (also shadow-mean scratch), and the shadow mean plane.
    let [shadow_half_width, highlight_half_width] =
        grade.local_radii().map(|radius| radius as usize);
    let equal_radius = shadow_half_width == highlight_half_width;
    let mut horizontal_numerator = vec![0.0_f32; pixel_count];
    let mut horizontal_denominator = vec![0.0_f32; pixel_count];
    let mut shadow_means = vec![0.0_f32; pixel_count];
    box_mean_horizontal(
        &tone,
        &weight,
        width,
        height,
        shadow_half_width,
        &mut horizontal_numerator,
        &mut horizontal_denominator,
        checkpoint,
    )?;
    box_mean_vertical(
        &tone,
        width,
        height,
        shadow_half_width,
        &horizontal_numerator,
        &horizontal_denominator,
        &mut shadow_means,
        checkpoint,
    )?;
    if !equal_radius {
        // The weight plane's last read is the horizontal pass above; the
        // vertical pass reuses it as the highlight output mean.
        box_mean_horizontal(
            &tone,
            &weight,
            width,
            height,
            highlight_half_width,
            &mut horizontal_numerator,
            &mut horizontal_denominator,
            checkpoint,
        )?;
        box_mean_vertical(
            &tone,
            width,
            height,
            highlight_half_width,
            &horizontal_numerator,
            &horizontal_denominator,
            &mut weight,
            checkpoint,
        )?;
    }
    let highlight_means: &[f32] = if equal_radius { &shadow_means } else { &weight };

    // Stage constants that do not vary per pixel.
    let shadow_strength = shadow_amount / 100.0;
    let highlight_strength = highlight_amount / 100.0;
    let color_correction = parameters.color_correction / 100.0;
    let midtone_contrast = parameters.midtone_contrast / 100.0;
    let blend = parameters.blend_with_original / 100.0;

    let mut changed = false;
    for (chunk_index, chunk) in pixels.chunks_mut(FINAL_MAP_CHUNK).enumerate() {
        checkpoint()?;
        let chunk_start = chunk_index * FINAL_MAP_CHUNK;
        for (offset, pixel) in chunk.iter_mut().enumerate() {
            let index = chunk_start + offset;
            let original = *pixel;
            let Some(y) = active_luma(&original, coefficients) else {
                continue;
            };
            let yc = y.clamp(0.0, 1.0);
            let t = tone[index];

            // Tonal masks from the pixel's own tone and both local means.
            let shadow_mask = shadow_tonal_weight(t, parameters.shadow_tonal_width)
                * shadow_tonal_weight(shadow_means[index], parameters.shadow_tonal_width);
            let highlight_mask = highlight_tonal_weight(t, parameters.highlight_tonal_width)
                * highlight_tonal_weight(highlight_means[index], parameters.highlight_tonal_width);

            // Multiplicative shadow lift and highlight attenuation of the
            // luma-stretched colour.
            let shadow_gain = 1.0 + shadow_strength * shadow_mask * SHADOW_MAX_GAIN;
            let highlight_gain =
                1.0 - highlight_strength * highlight_mask * HIGHLIGHT_MAX_ATTENUATION;
            let gain = shadow_gain * highlight_gain;
            let ratio = t / yc;
            let mut rgb = [
                original[0] * ratio * gain,
                original[1] * ratio * gain,
                original[2] * ratio * gain,
            ];
            if rgb.iter().any(|value| !value.is_finite()) {
                continue;
            }

            // Colour correction only on changed pixels.
            let change = ((shadow_gain - 1.0) + (1.0 - highlight_gain)).clamp(0.0, 1.0);
            let saturation = (1.0 + color_correction * change).clamp(0.0, 2.0);
            if saturation != 1.0 {
                let y1 = luminance(rgb, coefficients);
                if !y1.is_finite() {
                    continue;
                }
                rgb = [
                    y1 + (rgb[0] - y1) * saturation,
                    y1 + (rgb[1] - y1) * saturation,
                    y1 + (rgb[2] - y1) * saturation,
                ];
                if rgb.iter().any(|value| !value.is_finite()) {
                    continue;
                }
            }

            // Midtone luma contrast strictly inside (0, 1); endpoints and HDR
            // luminance keep the colour-correction result unchanged.
            if midtone_contrast != 0.0 {
                let y2 = luminance(rgb, coefficients);
                if !y2.is_finite() {
                    continue;
                }
                if y2 > 0.0 && y2 < 1.0 {
                    let y3 = y2
                        + midtone_contrast * MIDTONE_CONTRAST_SCALE * y2 * (1.0 - y2) * (y2 - 0.5);
                    if !y3.is_finite() {
                        continue;
                    }
                    let factor = y3 / y2;
                    rgb = [rgb[0] * factor, rgb[1] * factor, rgb[2] * factor];
                    if rgb.iter().any(|value| !value.is_finite()) {
                        continue;
                    }
                }
            }

            // Final blend back to the untouched input RGB.
            let output = if blend == 0.0 {
                rgb
            } else {
                let keep = 1.0 - blend;
                [
                    keep * rgb[0] + blend * original[0],
                    keep * rgb[1] + blend * original[1],
                    keep * rgb[2] + blend * original[2],
                ]
            };
            if output.iter().any(|value| !value.is_finite()) {
                continue;
            }
            if (0..3).any(|channel| output[channel].to_bits() != original[channel].to_bits()) {
                changed = true;
            }
            *pixel = [output[0], output[1], output[2], original[3]];
        }
    }
    checkpoint()?;
    Ok(changed)
}

/// Cancellable bounded temporal Shadow/Highlight failure, preserving both
/// failure kinds.
#[derive(Debug)]
pub(crate) enum ShadowHighlightTemporalControlledError<E> {
    /// The caller's cancellation checkpoint failed.
    Checkpoint(E),
    /// One supplied neighbour raster does not have the current pixel count.
    ExtentMismatch { expected: usize, actual: usize },
    /// The caller supplied a malformed chronological window description.
    InvalidWindow(&'static str),
    /// The current raster does not match the supplied frame dimensions.
    InvalidRaster,
    /// An integer histogram count overflowed `u64`.
    CountOverflow,
}

impl<E: std::fmt::Display> std::fmt::Display for ShadowHighlightTemporalControlledError<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Checkpoint(error) => {
                write!(formatter, "shadow/highlight temporal checkpoint failed: {error}")
            }
            Self::ExtentMismatch { expected, actual } => write!(
                formatter,
                "shadow/highlight temporal raster extent mismatch: expected {expected} pixels, got {actual}"
            ),
            Self::InvalidWindow(reason) => {
                write!(formatter, "shadow/highlight temporal window is invalid: {reason}")
            }
            Self::InvalidRaster => {
                write!(formatter, "shadow/highlight temporal frame dimensions are invalid")
            }
            Self::CountOverflow => {
                write!(formatter, "shadow/highlight temporal histogram count overflowed")
            }
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error
    for ShadowHighlightTemporalControlledError<E>
{
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Checkpoint(error) => Some(error),
            Self::ExtentMismatch { .. }
            | Self::InvalidWindow(_)
            | Self::InvalidRaster
            | Self::CountOverflow => None,
        }
    }
}

/// Scan one complete frame into the shared 256-bin RGB scene histogram.
///
/// Eligibility is Shadow/Highlight's own `active_luma` rule (finite RGBA,
/// `alpha > 0`, finite positive luminance) so scene detection counts exactly
/// the pixels Shadow/Highlight can see. Each eligible pixel votes once per
/// channel at `round(clamp(rgb, 0, 1) * 255)`; the CDF-L1/Wasserstein score,
/// inclusive threshold and empty-frame barrier are the unchanged COL-18
/// `scene_change_score`/`contributing_run` semantics.
fn scan_shadow_scene_histogram<E>(
    pixels: &[[f32; 4]],
    coefficients: [f32; 3],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<crate::auto_correct::FrameHistogram, ShadowHighlightTemporalControlledError<E>> {
    let mut histogram = crate::auto_correct::FrameHistogram::default();
    checkpoint().map_err(ShadowHighlightTemporalControlledError::Checkpoint)?;
    for chunk in pixels.chunks(TONE_PREP_CHUNK) {
        checkpoint().map_err(ShadowHighlightTemporalControlledError::Checkpoint)?;
        for pixel in chunk {
            if active_luma(pixel, coefficients).is_none() {
                continue;
            }
            histogram.eligible = histogram
                .eligible
                .checked_add(1)
                .ok_or(ShadowHighlightTemporalControlledError::CountOverflow)?;
            for (channel, value) in pixel.iter().enumerate().take(3) {
                let bin = &mut histogram.rgb[channel][usize::from(quantize_tone(*value))];
                *bin = bin
                    .checked_add(1)
                    .ok_or(ShadowHighlightTemporalControlledError::CountOverflow)?;
            }
        }
    }
    Ok(histogram)
}

/// Evaluate the unchanged Stage-A auto-amount heuristic on one sample frame.
///
/// The frame supplies its own eligible-luma histogram, its own whole-bin
/// black/white clip anchors (from the authored clip percentages) and its own
/// stretched-tone histogram H1; `dark`/`bright` and `(As, Ah)` then follow
/// §5.4 exactly. `Ok(None)` means the frame has no eligible pixel and so no
/// tone evidence. This is only used for contributing-run frames; the current
/// frame's output clip/stretch is still applied separately by the shared core.
fn frame_shadow_auto_amounts<E>(
    pixels: &[[f32; 4]],
    coefficients: [f32; 3],
    black_clip: f32,
    white_clip: f32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Option<(f32, f32)>, ShadowHighlightTemporalControlledError<E>> {
    let pixel_count = pixels.len();
    checkpoint().map_err(ShadowHighlightTemporalControlledError::Checkpoint)?;
    let mut raw_histogram = [0_u64; 256];
    let mut count = 0_u64;
    for chunk_start in (0..pixel_count).step_by(TONE_PREP_CHUNK) {
        checkpoint().map_err(ShadowHighlightTemporalControlledError::Checkpoint)?;
        let chunk_end = (chunk_start + TONE_PREP_CHUNK).min(pixel_count);
        for pixel in &pixels[chunk_start..chunk_end] {
            let Some(y) = active_luma(pixel, coefficients) else {
                continue;
            };
            let yc = y.clamp(0.0, 1.0);
            let bin = &mut raw_histogram[usize::from(quantize_tone(yc))];
            *bin = bin
                .checked_add(1)
                .ok_or(ShadowHighlightTemporalControlledError::CountOverflow)?;
            count = count
                .checked_add(1)
                .ok_or(ShadowHighlightTemporalControlledError::CountOverflow)?;
        }
    }
    if count == 0 {
        return Ok(None);
    }
    let lo = f32::from(crate::auto_correct::lower_trim_bin(
        &raw_histogram,
        count,
        black_clip,
    )) / 255.0;
    let hi = f32::from(crate::auto_correct::upper_trim_bin(
        &raw_histogram,
        count,
        white_clip,
    )) / 255.0;
    let mut tone_histogram = [0_u64; 256];
    for chunk_start in (0..pixel_count).step_by(TONE_PREP_CHUNK) {
        checkpoint().map_err(ShadowHighlightTemporalControlledError::Checkpoint)?;
        let chunk_end = (chunk_start + TONE_PREP_CHUNK).min(pixel_count);
        for pixel in &pixels[chunk_start..chunk_end] {
            let Some(y) = active_luma(pixel, coefficients) else {
                continue;
            };
            let yc = y.clamp(0.0, 1.0);
            let stretched = if hi > lo {
                ((yc - lo) / (hi - lo)).clamp(0.0, 1.0)
            } else {
                yc
            };
            let bin = &mut tone_histogram[usize::from(quantize_tone(stretched))];
            *bin = bin
                .checked_add(1)
                .ok_or(ShadowHighlightTemporalControlledError::CountOverflow)?;
        }
    }
    Ok(Some(auto_amounts(&tone_histogram, count)))
}

/// The raster owned by one chronological window slot.
fn temporal_window_pixels<'a>(
    window: &'a [Option<&'a [[f32; 4]]>],
    index: usize,
    current: &'a [[f32; 4]],
) -> &'a [[f32; 4]] {
    match window[index] {
        Some(pixels) => pixels,
        None => current,
    }
}

/// Apply bounded temporal Shadow/Highlight in place to the current frame.
///
/// `window` is chronological and aligned with the resolved
/// `AutoCorrectTemporalPlan`: length `1..=5`, `window[current_index]` is
/// `None` for the caller-owned current raster and every other in-window slot
/// is `Some(neighbour)` with the same pixel count. Slots beyond `window.len()`
/// are never read (the executor passes `&window[..len]`).
///
/// `auto_amounts=false` makes the window entirely inert: no neighbour is
/// examined, no scene histogram is built, the manual amounts are used and the
/// shared Stage-A core runs on the current frame only (bit-equal to Stage A).
/// With `auto_amounts=true` the current frame must have at least one eligible
/// pixel (otherwise `Ok(false)`, unchanged, like Stage A). Scene histograms
/// for all selected samples define the maximal same-scene run containing the
/// current sample using the shared COL-18 score/cut/run rule; each contributing
/// frame with tone evidence contributes its own `(As, Ah)` and the current
/// frame receives the arithmetic mean in `f64`, cast once to `f32`. A
/// one-sample window or current-only run is bit-equal to Stage A auto.
///
/// The current raster may be partially mutated when a checkpoint fails
/// mid-map; callers must never publish it on error. Neighbour rasters are only
/// read, never modified. Returns `Ok(false)` for the exact identity, an empty
/// frame, a frame with no eligible pixels or a bit-unchanged output.
pub(crate) fn apply_shadow_highlight_temporal_f32_controlled<E>(
    current: &mut [[f32; 4]],
    width: usize,
    height: usize,
    window: &[Option<&[[f32; 4]]>],
    current_index: usize,
    grade: &ShadowHighlightGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, ShadowHighlightTemporalControlledError<E>> {
    if window.is_empty() || window.len() > crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES {
        return Err(ShadowHighlightTemporalControlledError::InvalidWindow(
            "temporal window must contain between one and five samples",
        ));
    }
    if current_index >= window.len() {
        return Err(ShadowHighlightTemporalControlledError::InvalidWindow(
            "current sample index is outside the temporal window",
        ));
    }
    for (index, slot) in window.iter().enumerate() {
        if index == current_index {
            if slot.is_some() {
                return Err(ShadowHighlightTemporalControlledError::InvalidWindow(
                    "current temporal slot must be the caller-owned current raster",
                ));
            }
            continue;
        }
        let Some(sample) = slot else {
            return Err(ShadowHighlightTemporalControlledError::InvalidWindow(
                "every non-current temporal slot must name a neighbour raster",
            ));
        };
        if sample.len() != current.len() {
            return Err(ShadowHighlightTemporalControlledError::ExtentMismatch {
                expected: current.len(),
                actual: sample.len(),
            });
        }
    }
    if width == 0 || height == 0 {
        return Ok(false);
    }
    let Some(pixel_count) = width.checked_mul(height) else {
        return Err(ShadowHighlightTemporalControlledError::InvalidRaster);
    };
    if current.len() != pixel_count {
        return Err(ShadowHighlightTemporalControlledError::InvalidRaster);
    }
    checkpoint().map_err(ShadowHighlightTemporalControlledError::Checkpoint)?;
    if grade.is_identity() {
        return Ok(false);
    }

    let parameters = grade.parameters;
    let coefficients = grade.luminance_coefficients;
    let neighbours = if parameters.auto_amounts && window.len() > 1 {
        let (start, end) = if parameters.scene_detection == 0.0 {
            (0, window.len() - 1)
        } else {
            let mut scenes = [crate::auto_correct::FrameHistogram::default();
                crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES];
            for (index, histogram) in scenes.iter_mut().enumerate().take(window.len()) {
                let pixels = temporal_window_pixels(window, index, current);
                *histogram = scan_shadow_scene_histogram(pixels, coefficients, checkpoint)?;
            }
            if scenes[current_index].eligible == 0 {
                return Ok(false);
            }
            crate::auto_correct::contributing_run(
                &scenes,
                window.len(),
                current_index,
                parameters.scene_detection,
            )
        };
        let mut amounts = AmountWindow { current: current_index, ..Default::default() };
        for (index, sample) in window.iter().enumerate().take(end + 1).skip(start) {
            if let Some(pixels) = sample {
                amounts.samples[index] = frame_shadow_auto_amounts(
                    pixels,
                    coefficients,
                    parameters.black_clip,
                    parameters.white_clip,
                    checkpoint,
                )?;
            }
        }
        Some(amounts)
    } else {
        None
    };
    apply_shadow_highlight_with_amounts_controlled(
        current, width, height, *grade, neighbours, checkpoint,
    )
    .map_err(ShadowHighlightTemporalControlledError::Checkpoint)
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use super::*;

    const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;
    const COEFFS: [f32; 3] = [0.2126, 0.7152, 0.0722];

    fn grade(parameters: ShadowHighlightParameters) -> ShadowHighlightGrade {
        ShadowHighlightGrade::new(parameters, WS).expect("valid Shadow/Highlight grade")
    }

    fn apply(
        pixels: &mut [[f32; 4]],
        width: usize,
        height: usize,
        parameters: ShadowHighlightParameters,
    ) -> bool {
        shadow_highlight_frame_f32(pixels, width, height, &grade(parameters)).expect("frame")
    }

    fn close(actual: f32, expected: f32, tolerance: f32, label: &str) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "{label}: expected {expected}, got {actual}"
        );
    }

    fn pixels_close(actual: &[[f32; 4]], expected: &[[f32; 4]], tolerance: f32, label: &str) {
        assert_eq!(actual.len(), expected.len(), "{label}: pixel count");
        for (index, (observed, wanted)) in actual.iter().zip(expected).enumerate() {
            for channel in 0..4 {
                if !wanted[channel].is_finite() {
                    assert_eq!(
                        observed[channel].to_bits(),
                        wanted[channel].to_bits(),
                        "{label}: pixel {index} channel {channel} non-finite bits"
                    );
                    continue;
                }
                let scale = wanted[channel].abs().max(1.0);
                assert!(
                    (observed[channel] - wanted[channel]).abs() <= tolerance * scale,
                    "{label}: pixel {index} channel {channel}: expected {}, got {}",
                    wanted[channel],
                    observed[channel]
                );
            }
        }
    }

    fn gray(value: f32) -> [f32; 4] {
        [value, value, value, 1.0]
    }

    fn gray_frame(values: &[f32]) -> Vec<[f32; 4]> {
        values.iter().copied().map(gray).collect()
    }

    fn neutral_gains() -> ShadowHighlightParameters {
        ShadowHighlightParameters {
            shadow_amount: 0.0,
            highlight_amount: 0.0,
            color_correction: 0.0,
            midtone_contrast: 0.0,
            ..Default::default()
        }
    }

    fn check_numeric_range(
        parameter: &'static str,
        minimum: f32,
        maximum: f32,
        set: impl Fn(&mut ShadowHighlightParameters, f32),
    ) {
        let mut at_min = ShadowHighlightParameters::default();
        set(&mut at_min, minimum);
        assert!(
            ShadowHighlightGrade::new(at_min, WS).is_ok(),
            "{parameter} accepts its minimum {minimum}"
        );
        let mut at_max = ShadowHighlightParameters::default();
        set(&mut at_max, maximum);
        assert!(
            ShadowHighlightGrade::new(at_max, WS).is_ok(),
            "{parameter} accepts its maximum {maximum}"
        );
        for bad in [minimum - 0.01, maximum + 0.01] {
            let mut parameters = ShadowHighlightParameters::default();
            set(&mut parameters, bad);
            match ShadowHighlightGrade::new(parameters, WS) {
                Err(ShadowHighlightError::OutOfRange { parameter: got }) => {
                    assert_eq!(got, parameter, "{parameter}={bad}");
                }
                other => panic!("{parameter}={bad}: expected OutOfRange, got {other:?}"),
            }
        }
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut parameters = ShadowHighlightParameters::default();
            set(&mut parameters, bad);
            match ShadowHighlightGrade::new(parameters, WS) {
                Err(ShadowHighlightError::NonFinite { parameter: got }) => {
                    assert_eq!(got, parameter, "{parameter}={bad}");
                }
                other => panic!("{parameter}={bad}: expected NonFinite, got {other:?}"),
            }
        }
    }

    #[test]
    fn documented_defaults_hard_ranges_validation_and_identity_rule() {
        let parameters = ShadowHighlightParameters::default();
        assert!(!parameters.auto_amounts);
        assert_eq!(parameters.shadow_amount, 50.0);
        assert_eq!(parameters.highlight_amount, 0.0);
        assert_eq!(parameters.shadow_tonal_width, 50.0);
        assert_eq!(parameters.shadow_radius, 30.0);
        assert_eq!(parameters.highlight_tonal_width, 50.0);
        assert_eq!(parameters.highlight_radius, 30.0);
        assert_eq!(parameters.color_correction, 20.0);
        assert_eq!(parameters.midtone_contrast, 0.0);
        assert_eq!(parameters.black_clip, 0.01);
        assert_eq!(parameters.white_clip, 0.01);
        assert_eq!(parameters.blend_with_original, 0.0);
        assert_eq!(parameters.temporal_smoothing, 0.0);
        assert_eq!(parameters.scene_detection, 0.0);

        let default_grade = ShadowHighlightGrade::default();
        assert_eq!(default_grade.parameters(), &parameters);
        assert_eq!(
            default_grade.luminance_coefficients(),
            WorkingColorSpace::LinearRec709.luminance_coefficients()
        );
        assert!(!default_grade.is_identity());
        assert!(grade(ShadowHighlightParameters {
            blend_with_original: 100.0,
            ..Default::default()
        })
        .is_identity());
        assert!(grade(ShadowHighlightParameters {
            blend_with_original: 100.0,
            shadow_amount: 99.0,
            highlight_amount: 77.0,
            color_correction: -90.0,
            midtone_contrast: 80.0,
            ..Default::default()
        })
        .is_identity());
        assert!(!grade(ShadowHighlightParameters {
            blend_with_original: 99.99,
            shadow_amount: 0.0,
            highlight_amount: 0.0,
            color_correction: 0.0,
            midtone_contrast: 0.0,
            ..Default::default()
        })
        .is_identity());

        check_numeric_range("shadow_amount", 0.0, 100.0, |p, v| p.shadow_amount = v);
        check_numeric_range("highlight_amount", 0.0, 100.0, |p, v| {
            p.highlight_amount = v
        });
        check_numeric_range("shadow_tonal_width", 0.0, 100.0, |p, v| {
            p.shadow_tonal_width = v;
        });
        check_numeric_range("shadow_radius", 0.0, 100.0, |p, v| p.shadow_radius = v);
        check_numeric_range("highlight_tonal_width", 0.0, 100.0, |p, v| {
            p.highlight_tonal_width = v;
        });
        check_numeric_range("highlight_radius", 0.0, 100.0, |p, v| {
            p.highlight_radius = v
        });
        check_numeric_range("color_correction", -100.0, 100.0, |p, v| {
            p.color_correction = v;
        });
        check_numeric_range("midtone_contrast", -100.0, 100.0, |p, v| {
            p.midtone_contrast = v;
        });
        check_numeric_range("black_clip", 0.0, 50.0, |p, v| p.black_clip = v);
        check_numeric_range("white_clip", 0.0, 50.0, |p, v| p.white_clip = v);
        check_numeric_range("blend_with_original", 0.0, 100.0, |p, v| {
            p.blend_with_original = v;
        });
        check_numeric_range("temporal_smoothing", 0.0, 10.0, |p, v| {
            p.temporal_smoothing = v;
        });
        check_numeric_range("scene_detection", 0.0, 1.0, |p, v| p.scene_detection = v);

        // Negative zero canonicalises for every float control and therefore
        // compares and hashes like its positive-zero counterpart.
        let negated = ShadowHighlightParameters {
            shadow_amount: -0.0,
            highlight_amount: -0.0,
            shadow_tonal_width: -0.0,
            shadow_radius: -0.0,
            highlight_tonal_width: -0.0,
            highlight_radius: -0.0,
            color_correction: -0.0,
            midtone_contrast: -0.0,
            black_clip: -0.0,
            white_clip: -0.0,
            blend_with_original: -0.0,
            temporal_smoothing: -0.0,
            scene_detection: -0.0,
            ..Default::default()
        };
        let zeroed = ShadowHighlightParameters {
            shadow_amount: 0.0,
            highlight_amount: 0.0,
            shadow_tonal_width: 0.0,
            shadow_radius: 0.0,
            highlight_tonal_width: 0.0,
            highlight_radius: 0.0,
            color_correction: 0.0,
            midtone_contrast: 0.0,
            black_clip: 0.0,
            white_clip: 0.0,
            blend_with_original: 0.0,
            temporal_smoothing: 0.0,
            scene_detection: 0.0,
            ..Default::default()
        };
        let negated_grade = grade(negated);
        let zeroed_grade = grade(zeroed);
        let p = negated_grade.parameters();
        for value in [
            p.shadow_amount,
            p.highlight_amount,
            p.shadow_tonal_width,
            p.shadow_radius,
            p.highlight_tonal_width,
            p.highlight_radius,
            p.color_correction,
            p.midtone_contrast,
            p.black_clip,
            p.white_clip,
            p.blend_with_original,
            p.temporal_smoothing,
            p.scene_detection,
        ] {
            assert_eq!(value.to_bits(), 0, "negative zero must canonicalise");
        }
        let mut negated_hash = RecordingHasher::default();
        negated_grade.hash_state(&mut negated_hash);
        let mut zeroed_hash = RecordingHasher::default();
        zeroed_grade.hash_state(&mut zeroed_hash);
        assert_eq!(negated_hash.bytes, zeroed_hash.bytes);

        // Non-finite/invalid values only reach the frame path through a
        // validated grade, so the frame API itself cannot be handed one.
        assert!(matches!(
            ShadowHighlightGrade::new(
                ShadowHighlightParameters { shadow_amount: f32::NAN, ..Default::default() },
                WS
            ),
            Err(ShadowHighlightError::NonFinite { parameter: "shadow_amount" })
        ));
    }

    #[derive(Default)]
    struct RecordingHasher {
        bytes: Vec<u8>,
    }

    impl Hasher for RecordingHasher {
        fn finish(&self) -> u64 {
            0
        }

        fn write(&mut self, bytes: &[u8]) {
            self.bytes.extend_from_slice(bytes);
        }
    }

    fn hash_bytes(grade: ShadowHighlightGrade) -> Vec<u8> {
        let mut hasher = RecordingHasher::default();
        grade.hash_state(&mut hasher);
        hasher.bytes
    }

    #[test]
    fn hash_state_covers_tag_all_controls_and_working_space_and_ignores_legacy() {
        let default = ShadowHighlightGrade::default();
        let bytes = hash_bytes(default);
        assert_eq!(
            bytes.len(),
            58,
            "tag + bool + eleven floats + three coefficients"
        );
        assert_eq!(bytes[0], 198, "COL-14 hash tag is 198");
        assert_eq!(bytes[1], 0, "auto_amounts false byte");
        assert_ne!(
            hash_bytes(default),
            hash_bytes(
                ShadowHighlightGrade::new(
                    ShadowHighlightParameters { auto_amounts: true, ..Default::default() },
                    WS,
                )
                .expect("auto grade")
            )
        );

        let mut changed = Vec::new();
        for (label, parameters) in [
            (
                "shadow_amount",
                ShadowHighlightParameters { shadow_amount: 50.1, ..Default::default() },
            ),
            (
                "highlight_amount",
                ShadowHighlightParameters { highlight_amount: 0.1, ..Default::default() },
            ),
            (
                "shadow_tonal_width",
                ShadowHighlightParameters { shadow_tonal_width: 50.1, ..Default::default() },
            ),
            (
                "shadow_radius",
                ShadowHighlightParameters { shadow_radius: 30.1, ..Default::default() },
            ),
            (
                "highlight_tonal_width",
                ShadowHighlightParameters { highlight_tonal_width: 50.1, ..Default::default() },
            ),
            (
                "highlight_radius",
                ShadowHighlightParameters { highlight_radius: 30.1, ..Default::default() },
            ),
            (
                "color_correction",
                ShadowHighlightParameters { color_correction: 20.1, ..Default::default() },
            ),
            (
                "midtone_contrast",
                ShadowHighlightParameters { midtone_contrast: 0.1, ..Default::default() },
            ),
            (
                "black_clip",
                ShadowHighlightParameters { black_clip: 0.011, ..Default::default() },
            ),
            (
                "white_clip",
                ShadowHighlightParameters { white_clip: 0.011, ..Default::default() },
            ),
            (
                "blend_with_original",
                ShadowHighlightParameters { blend_with_original: 0.1, ..Default::default() },
            ),
        ] {
            let changed_bytes = hash_bytes(grade(parameters));
            assert_ne!(changed_bytes, bytes, "{label} must change the hash");
            assert_eq!(changed_bytes[0], 198, "{label} keeps tag 198");
            changed.push(label);
        }
        assert_eq!(changed.len(), 11);
        // Under auto the manual amounts are ignored by the formula but still
        // hashed: changing either manual amount must change the key.
        let auto = ShadowHighlightParameters { auto_amounts: true, ..Default::default() };
        let auto_bytes = hash_bytes(grade(auto));
        for manual_change in [
            ShadowHighlightParameters { shadow_amount: 0.0, ..auto },
            ShadowHighlightParameters { highlight_amount: 100.0, ..auto },
        ] {
            assert_ne!(hash_bytes(grade(manual_change)), auto_bytes);
        }

        // All four working spaces have distinct luminance coefficients and
        // therefore distinct hashes.
        let spaces = [
            WorkingColorSpace::LinearRec709,
            WorkingColorSpace::LinearRec2020,
            WorkingColorSpace::LinearP3D65,
            WorkingColorSpace::AcesCg,
        ];
        let mut space_hashes = std::collections::HashSet::new();
        for space in spaces {
            let space_grade = ShadowHighlightGrade::new(Default::default(), space).expect("space");
            assert_eq!(
                space_grade.luminance_coefficients(),
                space.luminance_coefficients()
            );
            let space_bytes = hash_bytes(space_grade);
            assert_eq!(space_bytes.len(), 58);
            assert_eq!(space_bytes[0], 198);
            assert!(
                space_bytes[46..].iter().all(|byte| *byte != 0),
                "coeffs hashed"
            );
            space_hashes.insert(space_bytes);
        }
        assert_eq!(
            space_hashes.len(),
            4,
            "each working space hashes distinctly"
        );
        assert!(space_hashes.contains(&bytes), "default is LinearRec709");
    }

    fn box_mean(tone: &[f32], weight: &[f32], width: usize, height: usize, k: usize) -> Vec<f32> {
        let count = width * height;
        let mut numerator = vec![0.0_f32; count];
        let mut denominator = vec![0.0_f32; count];
        let mut out = vec![0.0_f32; count];
        let mut checkpoint = || Ok::<(), Infallible>(());
        box_mean_horizontal(
            tone,
            weight,
            width,
            height,
            k,
            &mut numerator,
            &mut denominator,
            &mut checkpoint,
        )
        .expect("horizontal");
        box_mean_vertical(
            tone,
            width,
            height,
            k,
            &numerator,
            &denominator,
            &mut out,
            &mut checkpoint,
        )
        .expect("vertical");
        out
    }

    #[test]
    fn box_mean_matches_hand_computed_repeat_edge_and_weighted_examples() {
        // 3x1 opaque, k=1: borders repeat the edge column.
        assert_eq!(
            box_mean(&[0.2, 0.4, 0.6], &[1.0; 3], 3, 1, 1),
            vec![0.8_f32 / 3.0, 0.4, 1.6_f32 / 3.0]
        );
        // 3x1 opaque, k=2: offsets -2..=2 clamp to [0,0,0,1,2] etc.
        let mean2 = box_mean(&[0.2, 0.4, 0.6], &[1.0; 3], 3, 1, 2);
        close(mean2[0], (3.0 * 0.2 + 0.4 + 0.6) / 5.0, 1.0e-6, "k2 x0");
        close(
            mean2[1],
            (2.0 * 0.2 + 0.4 + 2.0 * 0.6) / 5.0,
            1.0e-6,
            "k2 x1",
        );
        close(mean2[2], (0.2 + 0.4 + 3.0 * 0.6) / 5.0, 1.0e-6, "k2 x2");

        // 1x3 weighted: weight=0 pixels contribute neither numerator nor
        // denominator; a zero-weight window falls back to the pixel's tone.
        let weighted = box_mean(&[0.2, 0.4, 0.6], &[1.0, 0.0, 1.0], 1, 3, 1);
        close(weighted[0], 0.2, 1.0e-6, "weighted x0");
        close(weighted[1], 0.4, 1.0e-6, "weighted x1");
        close(weighted[2], 0.6, 1.0e-6, "weighted x2");
        let empty = box_mean(&[0.2, 0.4, 0.6], &[0.0; 3], 1, 3, 1);
        assert_eq!(
            empty,
            vec![0.2, 0.4, 0.6],
            "zero denominator falls back to own tone"
        );

        // 2x2 weighted with row-varying horizontal denominators: the vertical
        // pass must re-weight by the horizontal denominators to give the exact
        // weighted 2D mean sum(w*t)/sum(w), not an average of row means.
        let tone = [0.1_f32, 0.3, 0.5, 0.9];
        let weight = [1.0_f32, 0.0, 0.0, 1.0];
        let weighted_2d = box_mean(&tone, &weight, 2, 2, 1);
        close(weighted_2d[0], (4.0 * 0.1 + 0.9) / 5.0, 1.0e-6, "2d (0,0)");
        close(weighted_2d[3], (0.1 + 4.0 * 0.9) / 5.0, 1.0e-6, "2d (1,1)");
        // Opaque 2x2, k=1: row/column clamping repeats borders.
        let opaque_2d = box_mean(&tone, &[1.0; 4], 2, 2, 1);
        close(
            opaque_2d[0],
            (4.0 * 0.1 + 2.0 * 0.3 + 2.0 * 0.5 + 0.9) / 9.0,
            1.0e-6,
            "opaque (0,0)",
        );
        close(
            opaque_2d[3],
            (0.1 + 2.0 * 0.3 + 2.0 * 0.5 + 4.0 * 0.9) / 9.0,
            1.0e-6,
            "opaque (1,1)",
        );
        // 1x1 and radius > frame dimension: every offset clamps to the pixel.
        assert_eq!(box_mean(&[0.7], &[1.0], 1, 1, 50), vec![0.7]);
    }

    #[test]
    fn tonal_weights_are_clamped_linear_ramps_with_extreme_width_buckets() {
        close(shadow_tonal_weight(0.0, 100.0), 1.0, 0.0, "ws 0/100");
        close(shadow_tonal_weight(0.25, 100.0), 0.75, 1.0e-6, "ws .25/100");
        close(shadow_tonal_weight(0.75, 100.0), 0.25, 1.0e-6, "ws .75/100");
        close(shadow_tonal_weight(1.0, 100.0), 0.0, 0.0, "ws 1/100");
        close(shadow_tonal_weight(0.25, 50.0), 0.5, 1.0e-6, "ws .25/50");
        close(shadow_tonal_weight(0.5, 50.0), 0.0, 0.0, "ws .5/50");
        close(shadow_tonal_weight(0.75, 50.0), 0.0, 0.0, "ws .75/50");
        // Width 0 keeps only the 1/256 extreme bucket.
        close(shadow_tonal_weight(0.0, 0.0), 1.0, 0.0, "ws 0/0");
        assert!(shadow_tonal_weight(0.001, 0.0) > 0.0);
        assert_eq!(shadow_tonal_weight(0.004, 0.0), 0.0);
        assert_eq!(shadow_tonal_weight(1.0, 0.0), 0.0);

        close(highlight_tonal_weight(1.0, 100.0), 1.0, 0.0, "wh 1/100");
        close(
            highlight_tonal_weight(0.75, 100.0),
            0.75,
            1.0e-6,
            "wh .75/100",
        );
        close(
            highlight_tonal_weight(0.25, 100.0),
            0.25,
            1.0e-6,
            "wh .25/100",
        );
        close(highlight_tonal_weight(0.0, 100.0), 0.0, 0.0, "wh 0/100");
        close(highlight_tonal_weight(0.75, 50.0), 0.5, 1.0e-6, "wh .75/50");
        close(highlight_tonal_weight(0.5, 50.0), 0.0, 0.0, "wh .5/50");
        close(highlight_tonal_weight(0.25, 50.0), 0.0, 0.0, "wh .25/50");
        // Width 0 keeps only the 1/256 top bucket.
        close(highlight_tonal_weight(1.0, 0.0), 1.0, 0.0, "wh 1/0");
        assert!(highlight_tonal_weight(0.999, 0.0) > 0.0);
        assert_eq!(highlight_tonal_weight(0.99, 0.0), 0.0);
        assert_eq!(highlight_tonal_weight(0.0, 0.0), 0.0);
    }

    #[test]
    fn auto_amounts_use_histogram_bins_and_normalise_deep_mass_to_full_amount() {
        let mut histogram = [0_u64; 256];
        histogram[0] = 10;
        assert_eq!(auto_amounts(&histogram, 10), (100.0, 0.0));
        let mut histogram = [0_u64; 256];
        histogram[255] = 10;
        assert_eq!(auto_amounts(&histogram, 10), (0.0, 100.0));
        let mut histogram = [0_u64; 256];
        histogram[0] = 5;
        histogram[255] = 5;
        assert_eq!(auto_amounts(&histogram, 10), (100.0, 100.0));
        // Boundary bins: 63/255 < 0.25 and 192/255 > 0.75 are in; 64 and 191
        // are out. One dark and one bright pixel of four gives 50 / 50.
        let mut histogram = [0_u64; 256];
        histogram[63] = 1;
        histogram[64] = 1;
        histogram[191] = 1;
        histogram[192] = 1;
        assert_eq!(auto_amounts(&histogram, 4), (50.0, 50.0));
        // 3/8 dark and 1/8 bright: 100 * 0.375 / 0.5 = 75, 100 * 0.125 / 0.5 = 25.
        let mut histogram = [0_u64; 256];
        histogram[0] = 3;
        histogram[255] = 1;
        assert_eq!(auto_amounts(&histogram, 8), (75.0, 25.0));
        // Mid-only tones produce no auto mass at all.
        let mut histogram = [0_u64; 256];
        histogram[128] = 7;
        assert_eq!(auto_amounts(&histogram, 7), (0.0, 0.0));
    }

    #[test]
    fn black_white_clip_uses_whole_bin_anchors_and_stretches_luma_hand_oracle() {
        let values: Vec<f32> = (1..=10).map(|step| step as f32 * 0.1).collect();
        let input = gray_frame(&values);
        let mut frame = input.clone();
        let parameters = ShadowHighlightParameters {
            black_clip: 20.0,
            white_clip: 20.0,
            ..neutral_gains()
        };
        assert!(apply(&mut frame, 10, 1, parameters));

        // Whole-bin trim: 20% of 10 = 2 pixels => the second occupied bin is
        // lo (0.2 -> 51) and the second-from-top occupied bin is hi (0.9 ->
        // round(229.5) = 230, half away from zero).
        let lo = 51.0_f32 / 255.0;
        let hi = 230.0_f32 / 255.0;
        for (index, value) in values.iter().copied().enumerate() {
            let y = luminance([value; 3], COEFFS);
            let yc = y.clamp(0.0, 1.0);
            let t = ((yc - lo) / (hi - lo)).clamp(0.0, 1.0);
            let expected = value * (t / yc);
            for observed in &frame[index][..3] {
                close(*observed, expected, 2.0e-6, "stretched luma");
            }
            assert_eq!(frame[index][3], 1.0);
        }
        assert_eq!(frame[0][0], 0.0, "below lo stretches to pure black");
        assert_eq!(frame[1][0], 0.0, "the anchor bin itself maps to zero");
        assert!(frame[2][0] > 0.0 && frame[2][0] < frame[3][0]);
        assert!(frame[9][0] > 1.0 || (frame[9][0] - 1.0).abs() < 1.0e-6);

        // Whole-bin tie behaviour is inherited unchanged from Auto Correct.
        let mut histogram = [0_u64; 256];
        histogram[26] = 2;
        histogram[230] = 2;
        assert_eq!(crate::auto_correct::lower_trim_bin(&histogram, 4, 0.0), 26);
        assert_eq!(crate::auto_correct::upper_trim_bin(&histogram, 4, 0.0), 230);
        assert_eq!(crate::auto_correct::lower_trim_bin(&histogram, 4, 25.0), 26);
        assert_eq!(
            crate::auto_correct::upper_trim_bin(&histogram, 4, 25.0),
            230
        );
        assert_eq!(crate::auto_correct::lower_trim_bin(&histogram, 4, 50.0), 26);
        assert_eq!(
            crate::auto_correct::upper_trim_bin(&histogram, 4, 50.0),
            230
        );

        // Flat frames use the degenerate t = Yc rule (no division by hi-lo),
        // so neutral amounts leave them bit-identical even at 50% clips.
        let mut flat = gray_frame(&[0.5; 4]);
        let before = flat.clone();
        assert!(!apply(
            &mut flat,
            4,
            1,
            ShadowHighlightParameters {
                black_clip: 50.0,
                white_clip: 50.0,
                ..neutral_gains()
            }
        ));
        assert_eq!(flat, before);

        // A quantised-flat frame (all tones land in one bin) also takes the
        // flat rule and stays bit-identical with neutral gains.
        let mut quantised_flat = gray_frame(&[0.4, 0.401, 0.4, 0.401]);
        let before = quantised_flat.clone();
        assert!(!apply(&mut quantised_flat, 4, 1, neutral_gains()));
        assert_eq!(quantised_flat, before);

        // Zero clips anchor at the occupied extreme bins: with tones in bin 0
        // and bin 255 the stretch is the identity, including over-range HDR.
        let mut extremes = vec![gray(0.001), gray(0.3), gray(0.7), gray(0.999), gray(1.5)];
        let before = extremes.clone();
        assert!(!apply(
            &mut extremes,
            5,
            1,
            ShadowHighlightParameters {
                black_clip: 0.0,
                white_clip: 0.0,
                ..neutral_gains()
            }
        ));
        assert_eq!(extremes, before, "lo=0/hi=1 stretch is bit-exact identity");

        // Both clips independently move the luma anchors and output.
        let run_clips = |black_clip: f32, white_clip: f32| {
            let mut frame = gray_frame(&values);
            assert!(apply(
                &mut frame,
                10,
                1,
                ShadowHighlightParameters { black_clip, white_clip, ..neutral_gains() }
            ));
            frame
        };
        let both_clips = run_clips(20.0, 20.0);
        let black_only = run_clips(20.0, 0.0);
        let white_only = run_clips(0.0, 20.0);
        let no_clips = run_clips(0.0, 0.0);
        assert_ne!(
            no_clips, input,
            "zero/zero clips still anchor at the occupied extreme bins (0.1..1.0 is not bin 0..255)"
        );
        assert_ne!(both_clips, black_only);
        assert_ne!(both_clips, white_only);
        assert_ne!(black_only, white_only);
    }

    #[test]
    fn shadow_and_highlight_amounts_lift_and_attenuate_flat_and_uniform_frames() {
        let dark = ShadowHighlightParameters { shadow_tonal_width: 100.0, ..Default::default() };
        let mut by_amount = Vec::new();
        for amount in [0.0_f32, 50.0, 100.0] {
            let parameters = ShadowHighlightParameters { shadow_amount: amount, ..dark };
            let mut frame = gray_frame(&[0.001; 3]);
            assert_eq!(apply(&mut frame, 3, 1, parameters), amount > 0.0);
            by_amount.push(frame[0][0]);
        }
        assert_eq!(
            by_amount[0], 0.001,
            "amount 0 leaves the dark tone untouched"
        );
        assert!(by_amount[0] < by_amount[1] && by_amount[1] < by_amount[2]);
        let t = luminance([0.001; 3], COEFFS);
        let expected50 = 0.001 * (1.0 + 0.5 * (1.0 - t) * (1.0 - t));
        close(by_amount[1], expected50, 2.0e-6, "uniform dark lift at 50");
        let expected100 = 0.001 * (1.0 + (1.0 - t) * (1.0 - t));
        close(
            by_amount[2],
            expected100,
            2.0e-6,
            "uniform dark lift at 100",
        );

        // A uniform dark frame still responds because both the own tone and
        // the local mean are in the shadow range (radius 30 covers 3 pixels).
        assert!(by_amount[2] > 0.001);

        let bright = ShadowHighlightParameters {
            shadow_amount: 0.0,
            highlight_tonal_width: 100.0,
            ..Default::default()
        };
        let mut bright_by_amount = Vec::new();
        for amount in [0.0_f32, 50.0, 100.0] {
            let parameters = ShadowHighlightParameters { highlight_amount: amount, ..bright };
            let mut frame = gray_frame(&[0.999; 3]);
            assert_eq!(apply(&mut frame, 3, 1, parameters), amount > 0.0);
            bright_by_amount.push(frame[0][0]);
        }
        assert_eq!(bright_by_amount[0], 0.999);
        assert!(bright_by_amount[0] > bright_by_amount[1]);
        assert!(bright_by_amount[1] > bright_by_amount[2]);
        let t = luminance([0.999; 3], COEFFS);
        let expected50 = 0.999 * (1.0 - 0.5 * t * t * 0.75);
        close(
            bright_by_amount[1],
            expected50,
            2.0e-6,
            "uniform bright attenuation at 50",
        );
        let expected100 = 0.999 * (1.0 - t * t * 0.75);
        close(
            bright_by_amount[2],
            expected100,
            2.0e-6,
            "uniform bright attenuation at 100",
        );

        // Isolation with default width 50: a dark tone has wh=0 and a bright
        // tone has ws=0, so the other control leaves the frame bit-identical.
        let mut dark_highlight = gray_frame(&[0.001; 3]);
        let before = dark_highlight.clone();
        assert!(!apply(
            &mut dark_highlight,
            3,
            1,
            ShadowHighlightParameters {
                shadow_amount: 0.0,
                highlight_amount: 100.0,
                ..Default::default()
            }
        ));
        assert_eq!(
            dark_highlight, before,
            "highlight amount alone ignores dark tones"
        );
        let mut bright_shadow = gray_frame(&[0.999; 3]);
        let before = bright_shadow.clone();
        assert!(!apply(
            &mut bright_shadow,
            3,
            1,
            ShadowHighlightParameters {
                shadow_amount: 100.0,
                highlight_amount: 0.0,
                ..Default::default()
            }
        ));
        assert_eq!(
            bright_shadow, before,
            "shadow amount alone ignores bright tones"
        );

        // Flat mid-gray does not respond to either amount at width 50:
        // ws(.5)=wh(.5)=0, so both masks are zero (the documented flat
        // mid-gray fixed point).
        let mut mid = gray_frame(&[0.5; 3]);
        let before = mid.clone();
        assert!(!apply(
            &mut mid,
            3,
            1,
            ShadowHighlightParameters { shadow_amount: 100.0, ..Default::default() }
        ));
        assert_eq!(mid, before, "flat mid-gray ignores the shadow amount");
        let mut mid = gray_frame(&[0.5; 3]);
        let before = mid.clone();
        assert!(!apply(
            &mut mid,
            3,
            1,
            ShadowHighlightParameters {
                shadow_amount: 0.0,
                highlight_amount: 100.0,
                ..Default::default()
            }
        ));
        assert_eq!(mid, before, "flat mid-gray ignores the highlight amount");
    }

    #[test]
    fn tonal_width_expands_or_restricts_the_affected_tone_range() {
        // Uniform mid-dark 0.4: flat rule gives t=Yc. Width 0/25 leave it
        // outside the shadow bucket; 50 and 100 progressively lift more.
        let mut outputs = Vec::new();
        for width in [0.0_f32, 25.0, 50.0, 100.0] {
            let mut frame = gray_frame(&[0.4; 3]);
            let changed = apply(
                &mut frame,
                3,
                1,
                ShadowHighlightParameters {
                    shadow_amount: 100.0,
                    shadow_tonal_width: width,
                    ..Default::default()
                },
            );
            outputs.push((changed, frame[0][0]));
        }
        assert!(!outputs[0].0 && outputs[0].1 == 0.4, "width 0 excludes 0.4");
        assert!(
            !outputs[1].0 && outputs[1].1 == 0.4,
            "width 25 excludes 0.4"
        );
        assert!(outputs[2].0 && outputs[2].1 > 0.4);
        assert!(outputs[3].0 && outputs[3].1 > outputs[2].1);
        let t = luminance([0.4; 3], COEFFS);
        let ws50 = (1.0 - t / 0.5).clamp(0.0, 1.0);
        close(
            outputs[2].1,
            0.4 * (1.0 + ws50 * ws50),
            2.0e-6,
            "shadow width 50",
        );
        let ws100 = (1.0 - t).clamp(0.0, 1.0);
        close(
            outputs[3].1,
            0.4 * (1.0 + ws100 * ws100),
            2.0e-6,
            "shadow width 100",
        );

        // Uniform bright 0.75: highlight widths 0/25 exclude it; 50 then 100
        // attenuate progressively more.
        let mut outputs = Vec::new();
        for width in [0.0_f32, 25.0, 50.0, 100.0] {
            let mut frame = gray_frame(&[0.75; 3]);
            let changed = apply(
                &mut frame,
                3,
                1,
                ShadowHighlightParameters {
                    shadow_amount: 0.0,
                    highlight_amount: 100.0,
                    highlight_tonal_width: width,
                    ..Default::default()
                },
            );
            outputs.push((changed, frame[0][0]));
        }
        assert!(
            !outputs[0].0 && outputs[0].1 == 0.75,
            "width 0 excludes 0.75"
        );
        assert!(
            !outputs[1].0 && outputs[1].1 == 0.75,
            "width 25 excludes 0.75"
        );
        assert!(outputs[2].0 && outputs[2].1 < 0.75);
        assert!(outputs[3].0 && outputs[3].1 < outputs[2].1);
        let t = luminance([0.75; 3], COEFFS);
        let wh50 = ((t - 0.5) / 0.5).clamp(0.0, 1.0);
        close(
            outputs[2].1,
            0.75 * (1.0 - 1.0 * wh50 * wh50 * 0.75),
            2.0e-6,
            "highlight width 50",
        );
        let wh100 = t.clamp(0.0, 1.0);
        close(
            outputs[3].1,
            0.75 * (1.0 - wh100 * wh100 * 0.75),
            2.0e-6,
            "highlight width 100",
        );
    }

    #[test]
    fn radius_rounding_edges_and_nonuniform_means_change_the_shadow_mask() {
        // k = max(1, round(radius)).
        assert_eq!(kernel_half_width(0.0), 1);
        assert_eq!(kernel_half_width(0.4), 1);
        assert_eq!(kernel_half_width(0.49), 1);
        assert_eq!(kernel_half_width(0.5), 1);
        assert_eq!(kernel_half_width(0.6), 1);
        assert_eq!(kernel_half_width(1.4), 1);
        assert_eq!(kernel_half_width(1.5), 2);
        assert_eq!(kernel_half_width(30.4), 30);
        assert_eq!(kernel_half_width(100.0), 100);

        // Tones in bin 0 and bin 255 make lo=0/hi=1 so t equals Yc.
        let values = [0.001_f32, 0.2, 0.4, 0.6, 0.999];
        let input = gray_frame(&values);
        let grade_with_radius = |shadow_radius: f32| ShadowHighlightParameters {
            shadow_amount: 100.0,
            shadow_tonal_width: 100.0,
            shadow_radius,
            ..Default::default()
        };
        let run = |shadow_radius: f32| {
            let mut frame = input.clone();
            assert!(apply(&mut frame, 5, 1, grade_with_radius(shadow_radius)));
            frame
        };
        let k1 = run(0.0);
        let k1_again = run(0.4);
        let k1_round_up = run(0.5);
        let k3 = run(3.0);
        let k50 = run(50.0);
        assert_eq!(k1, k1_again, "radius 0 and 0.4 both clamp to k=1");
        assert_eq!(k1, run(1.0), "radius 1 is k=1");
        assert_eq!(k1, k1_round_up, "radius 0.5 rounds to k=1");
        assert_ne!(k1[2], k3[2], "radius 3 changes the centre mean/mask");
        assert_ne!(k3[2], k50[2], "radius 50 changes the centre mean/mask");

        // Hand oracle for radius 1 at the centre: mean of t[1..=3].
        let t: Vec<f32> = values
            .iter()
            .map(|value| luminance([*value; 3], COEFFS).clamp(0.0, 1.0))
            .collect();
        let local = ((t[1] + t[2] + t[3]) as f64 / 3.0) as f32;
        let mask = (1.0 - t[2]) * (1.0 - local);
        close(k1[2][0], 0.4 * (1.0 + mask), 3.0e-6, "radius 1 centre");

        // Radius 3 at the centre: offsets -3..=3 clamp to [0,0,1,2,3,4,4].
        let local3 = (2.0 * f64::from(t[0])
            + f64::from(t[1])
            + f64::from(t[2])
            + f64::from(t[3])
            + 2.0 * f64::from(t[4])) as f32
            / 7.0;
        let mask3 = (1.0 - t[2]) * (1.0 - local3);
        close(k3[2][0], 0.4 * (1.0 + mask3), 3.0e-6, "radius 3 centre");

        // A uniform frame has the same mean for every radius, so the output is
        // bit-identical for radius 0 and radius 100.
        let mut uniform_small = gray_frame(&[0.3; 7]);
        let mut uniform_large = uniform_small.clone();
        assert!(apply(&mut uniform_small, 7, 1, grade_with_radius(0.0)));
        assert!(apply(&mut uniform_large, 7, 1, grade_with_radius(100.0)));
        assert_eq!(
            uniform_small, uniform_large,
            "uniform frame radius independence"
        );
        assert!(uniform_small[0][0] > 0.3);

        // 1xN frame: vertical pass repeats row 0, so the mean is the weighted
        // horizontal mean. A larger radius still changes a non-uniform column.
        let column = gray_frame(&values);
        let mut narrow = column.clone();
        let mut wide = column;
        assert!(apply(&mut narrow, 1, 5, grade_with_radius(1.0)));
        assert!(apply(&mut wide, 1, 5, grade_with_radius(3.0)));
        assert_ne!(narrow[2], wide[2]);
    }

    #[test]
    fn color_correction_only_touches_changed_pixels_preserves_luma_and_endpoints() {
        let base = vec![
            gray(0.001),
            [0.10, 0.02, 0.001, 1.0],
            [0.001, 0.10, 0.02, 1.0],
            [0.02, 0.001, 0.10, 1.0],
            gray(0.999),
        ];
        let parameters = |color_correction: f32| ShadowHighlightParameters {
            shadow_amount: 100.0,
            shadow_tonal_width: 50.0,
            highlight_amount: 0.0,
            shadow_radius: 30.0,
            color_correction,
            ..Default::default()
        };
        let run = |color_correction: f32| {
            let mut frame = base.clone();
            assert!(apply(&mut frame, 5, 1, parameters(color_correction)));
            frame
        };
        let neutral = run(0.0);
        let saturated = run(100.0);
        let desaturated = run(-100.0);

        // Tone 0.999 has ws(t)=0 at width 50 => c=0 => s=1: the bright pixel
        // is bit-identical to the untouched input under every colour correction.
        for result in [&neutral, &saturated, &desaturated] {
            assert_eq!(result[4], base[4], "c=0 bright pixel stays exact");
        }
        // Every dark coloured pixel changes when cc=100/-100 and keeps its
        // luma (color correction is a saturation-only luma-preserving step).
        for index in 1..=3 {
            let luma_neutral = luminance(
                [neutral[index][0], neutral[index][1], neutral[index][2]],
                COEFFS,
            );
            for result in [&saturated, &desaturated] {
                let luma = luminance(
                    [result[index][0], result[index][1], result[index][2]],
                    COEFFS,
                );
                close(
                    luma,
                    luma_neutral,
                    2.0e-6,
                    "colour correction preserves luma",
                );
                assert_ne!(result[index], neutral[index]);
            }
            let chroma = |pixel: [f32; 4]| {
                pixel[0].max(pixel[1]).max(pixel[2]) - pixel[0].min(pixel[1]).min(pixel[2])
            };
            assert!(
                chroma(saturated[index]) > chroma(neutral[index]),
                "positive correction saturates changed pixels"
            );
            assert!(
                chroma(desaturated[index]) < chroma(neutral[index]),
                "negative correction desaturates changed pixels"
            );
        }

        // With both amounts zero c=0 everywhere, so cc=100 is a bit-exact
        // no-op even on strongly coloured pixels.
        let no_change = ShadowHighlightParameters { color_correction: 100.0, ..neutral_gains() };
        let mut untouched = base.clone();
        assert!(!apply(&mut untouched, 5, 1, no_change));
        assert_eq!(untouched, base);
    }

    #[test]
    fn midtone_contrast_matches_the_hand_curve_and_leaves_endpoints_and_hdr() {
        let curve = |value: f32, midtone_contrast: f32| {
            let y = luminance([value; 3], COEFFS);
            let y3 = if y > 0.0 && y < 1.0 {
                y + (midtone_contrast / 100.0) * 2.0 * y * (1.0 - y) * (y - 0.5)
            } else {
                y
            };
            value * (y3 / y)
        };
        let run = |value: f32, midtone_contrast: f32| {
            let mut frame = gray_frame(&[value; 3]);
            let changed = apply(
                &mut frame,
                3,
                1,
                ShadowHighlightParameters { midtone_contrast, ..neutral_gains() },
            );
            (changed, frame[0][0])
        };
        for (value, mc, direction) in [
            (0.25_f32, 100.0_f32, -1.0_f32),
            (0.75, 100.0, 1.0),
            (0.25, -100.0, 1.0),
            (0.75, -100.0, -1.0),
        ] {
            let (changed, observed) = run(value, mc);
            assert!(changed);
            let expected = curve(value, mc);
            close(observed, expected, 2.0e-6, "midtone curve");
            assert!(
                if direction > 0.0 {
                    observed > value
                } else {
                    observed < value
                },
                "midtone direction at {value}/{mc}"
            );
        }
        // The midpoint is a fixed point of the contrast weight.
        let (_, midpoint) = run(0.5, 100.0);
        close(midpoint, 0.5, 1.0e-5, "midtone midpoint fixed");
        let (_, midpoint_negative) = run(0.5, -100.0);
        close(
            midpoint_negative,
            0.5,
            1.0e-5,
            "negative midtone midpoint fixed",
        );

        // mc=0 is a bit-exact no-op when the tones span bin 0 and bin 255
        // (so the clip stretch is the identity), as are HDR/over-one endpoints.
        let mut zero = gray_frame(&[0.001, 0.25, 0.75, 0.999]);
        let before = zero.clone();
        assert!(!apply(&mut zero, 4, 1, neutral_gains()));
        assert_eq!(zero, before, "mc=0 is exact identity on neutral gains");

        let mut hdr = gray_frame(&[1.2; 3]);
        let before = hdr.clone();
        assert!(!apply(
            &mut hdr,
            3,
            1,
            ShadowHighlightParameters { midtone_contrast: 100.0, ..neutral_gains() }
        ));
        assert_eq!(hdr, before, "Y>=1 is left untouched by the midtone curve");

        let mut bright = gray_frame(&[1.5; 3]);
        let before = bright.clone();
        assert!(!apply(&mut bright, 3, 1, neutral_gains()));
        assert_eq!(
            bright, before,
            "HDR passes the neutral pipeline bit-exactly"
        );
    }

    #[test]
    fn blend_with_original_mixes_partial_values_and_blend_100_is_exact_identity() {
        let input = gray_frame(&[0.001, 0.2, 0.4, 0.6, 0.999]);
        let base = ShadowHighlightParameters {
            shadow_amount: 100.0,
            highlight_amount: 100.0,
            shadow_tonal_width: 60.0,
            highlight_tonal_width: 80.0,
            shadow_radius: 2.0,
            highlight_radius: 3.0,
            color_correction: 60.0,
            midtone_contrast: 40.0,
            ..Default::default()
        };
        let run = |blend: f32| {
            let mut frame = input.clone();
            let changed = apply(
                &mut frame,
                5,
                1,
                ShadowHighlightParameters { blend_with_original: blend, ..base },
            );
            (changed, frame)
        };
        let (changed0, out0) = run(0.0);
        assert!(changed0);
        assert_ne!(out0, input);
        assert_eq!(run(0.0).1, out0, "blend 0 uses rgb3 directly");
        for blend in [10.0_f32, 25.0, 50.0, 75.0, 99.5] {
            let (changed, mixed) = run(blend);
            assert!(changed);
            let b = blend / 100.0;
            for (index, (pixel, original)) in mixed.iter().zip(&input).enumerate() {
                assert_eq!(pixel[3], original[3], "alpha preserved with blend");
                for channel in 0..3 {
                    let expected = (1.0 - b) * out0[index][channel] + b * original[channel];
                    close(pixel[channel], expected, 2.0e-6, "blend mix");
                }
            }
        }
        // Solving the mix at 25% recovers the authored retention.
        let (_, quarter) = run(25.0);
        let index = 2;
        let delta0 = out0[index][0] - input[index][0];
        let delta25 = quarter[index][0] - input[index][0];
        assert!(delta0.abs() > 1.0e-4);
        close(
            delta25 / delta0,
            0.75,
            1.0e-5,
            "25% blend keeps 75% of the effect",
        );

        // Blend 100 is the exact identity: the grade short-circuits before any
        // processing and the frame returns changed=false with original bits.
        let (changed100, out100) = run(100.0);
        assert!(!changed100);
        assert_eq!(out100, input, "blend 100 returns original RGB bits exactly");
        assert!(
            grade(ShadowHighlightParameters { blend_with_original: 100.0, ..base }).is_identity()
        );
    }

    #[test]
    fn eligibility_nonfinite_negative_luma_alpha_and_no_clamp_safeguards() {
        let mut frame = vec![
            [0.3, 0.2, 0.1, 1.0],
            [f32::NAN, 0.2, 0.1, 1.0],
            [f32::INFINITY, 0.2, 0.1, 1.0],
            [0.3, 0.2, 0.1, 0.0],
            [0.3, 0.2, 0.1, -0.5],
            [-0.5, -0.2, -0.1, 1.0],
            [0.0, 0.0, 0.0, 1.0],
            [2.0, 1.6, 0.4, 0.75],
            [1.0, 0.2, -0.5, 1.0],
        ];
        let untouched = frame.clone();
        let parameters = ShadowHighlightParameters {
            shadow_amount: 100.0,
            highlight_amount: 100.0,
            shadow_tonal_width: 100.0,
            highlight_tonal_width: 100.0,
            color_correction: 100.0,
            midtone_contrast: 100.0,
            ..Default::default()
        };
        assert!(apply(&mut frame, 9, 1, parameters));
        for index in [1, 2, 3, 4, 5, 6] {
            for channel in 0..4 {
                assert_eq!(
                    frame[index][channel].to_bits(),
                    untouched[index][channel].to_bits(),
                    "ineligible pixel {index} channel {channel} is byte-identical"
                );
            }
        }
        for (index, (pixel, original)) in frame.iter().zip(&untouched).enumerate() {
            assert_eq!(pixel[3].to_bits(), original[3].to_bits(), "alpha {index}");
            if index != 1 && index != 2 {
                assert!(
                    pixel.iter().all(|value| value.is_finite()),
                    "finite output {index}"
                );
            }
        }
        assert_ne!(frame[0], untouched[0]);
        assert!(frame[8][2] < 0.0, "negative channel is not clamped upward");

        // No output clamp: a shadow lift on a pixel with a negative blue channel
        // keeps the blue value negative and finite.
        let mut negative_channel = vec![gray(0.001), [0.5, 0.1, -0.02, 1.0], gray(0.999)];
        let before_negative = negative_channel[1];
        assert!(apply(
            &mut negative_channel,
            3,
            1,
            ShadowHighlightParameters {
                shadow_amount: 100.0,
                shadow_tonal_width: 100.0,
                ..neutral_gains()
            }
        ));
        assert!(negative_channel[1][2] < before_negative[2]);
        assert!(
            negative_channel[1][2] < 0.0,
            "negative output is not clamped"
        );
        assert!(negative_channel[1].iter().all(|value| value.is_finite()));

        // Non-finite intermediate: saturation of an extreme HDR/negative
        // pixel overflows to infinity; that pixel is left untouched while a
        // neighbouring normal pixel still processes and stays finite.
        let mut overflow = vec![
            [-f32::MAX, f32::MAX, 0.0, 1.0],
            gray(0.001),
            [0.9, 0.85, 0.8, 1.0],
        ];
        let before_overflow = overflow.clone();
        apply(
            &mut overflow,
            3,
            1,
            ShadowHighlightParameters {
                shadow_amount: 0.0,
                highlight_amount: 1.0,
                highlight_tonal_width: 100.0,
                color_correction: 100.0,
                midtone_contrast: 0.0,
                ..Default::default()
            },
        );
        for channel in 0..4 {
            assert_eq!(
                overflow[0][channel].to_bits(),
                before_overflow[0][channel].to_bits(),
                "non-finite intermediate leaves the original pixel untouched"
            );
        }
        assert!(overflow[2].iter().all(|value| value.is_finite()));
        assert_ne!(overflow[2], before_overflow[2]);

        // All-ineligible frames report no change.
        let mut empty = vec![[0.3, 0.2, 0.1, 0.0], [-0.5, -0.2, -0.1, 1.0]];
        let before_empty = empty.clone();
        assert!(!apply(
            &mut empty,
            2,
            1,
            ShadowHighlightParameters::default()
        ));
        assert_eq!(empty, before_empty);
    }

    #[test]
    fn fresh_default_is_non_identity_but_flat_midgray_and_blend_100_are_exact() {
        let defaults = ShadowHighlightParameters::default();
        assert!(!grade(defaults).is_identity());
        let mut non_flat = gray_frame(&[0.001, 0.2, 0.4, 0.6, 0.999]);
        assert!(apply(&mut non_flat, 5, 1, defaults));
        assert!(non_flat.iter().all(|pixel| pixel[3] == 1.0));

        // Flat mid-gray is a fixed point of the defaults: ws(.5)=wh(.5)=0,
        // no color correction change (c=0), no midtone (mc=0), and t=Yc gives
        // rgb_s = rgb * (Yc/Yc) bit-exactly.
        let mut flat_mid = gray_frame(&[0.5; 4]);
        let before = flat_mid.clone();
        assert!(!apply(&mut flat_mid, 4, 1, defaults));
        assert_eq!(flat_mid, before);

        // The default shadow amount does lift a flat dark frame (both mask
        // factors are non-zero for a uniform dark frame).
        let mut flat_dark = gray_frame(&[0.1; 4]);
        assert!(apply(&mut flat_dark, 4, 1, defaults));
        assert!(flat_dark[0][0] > 0.1);

        // Blend 100 short-circuits the default grade to the exact identity.
        let mut identity = gray_frame(&[0.001, 0.2, 0.4, 0.6, 0.999]);
        let before = identity.clone();
        assert!(!apply(
            &mut identity,
            5,
            1,
            ShadowHighlightParameters { blend_with_original: 100.0, ..defaults }
        ));
        assert_eq!(identity, before);
    }

    #[test]
    fn working_space_changes_luma_and_pixels_on_chromatic_frames() {
        let spaces = [
            WorkingColorSpace::LinearRec709,
            WorkingColorSpace::LinearRec2020,
            WorkingColorSpace::LinearP3D65,
            WorkingColorSpace::AcesCg,
        ];
        let parameters = ShadowHighlightParameters {
            shadow_amount: 80.0,
            highlight_amount: 40.0,
            shadow_radius: 2.0,
            highlight_radius: 2.0,
            ..Default::default()
        };
        let frame = vec![
            [0.35, 0.08, 0.02, 1.0],
            [0.02, 0.3, 0.08, 1.0],
            [0.05, 0.04, 0.4, 1.0],
            [0.6, 0.5, 0.2, 1.0],
        ];
        let mut outputs = Vec::new();
        for (position, space) in spaces.into_iter().enumerate() {
            let mut out = frame.clone();
            let grade = ShadowHighlightGrade::new(parameters, space).expect("space grade");
            assert!(shadow_highlight_frame_f32(&mut out, 4, 1, &grade).expect("frame"));
            for previous in &outputs {
                let previous: &Vec<[f32; 4]> = previous;
                assert_ne!(
                    &out, previous,
                    "space {position} must differ from earlier spaces"
                );
            }
            outputs.push(out);
        }
    }

    #[test]
    fn frame_raster_errors_empty_frames_and_tiny_frames_are_handled() {
        let default_grade = ShadowHighlightGrade::default();
        let mut empty: Vec<[f32; 4]> = Vec::new();
        assert!(
            !shadow_highlight_frame_f32(&mut empty, 0, 0, &default_grade)
                .expect("zero dims are no change")
        );
        assert!(
            !shadow_highlight_frame_f32(&mut empty, 0, 5, &default_grade)
                .expect("zero width is no change")
        );
        assert!(
            !shadow_highlight_frame_f32(&mut empty, 5, 0, &default_grade)
                .expect("zero height is no change")
        );
        assert_eq!(
            shadow_highlight_frame_f32(&mut empty, 1, 1, &default_grade),
            Err(ShadowHighlightError::InvalidRaster),
            "buffer length mismatch"
        );
        assert_eq!(
            shadow_highlight_frame_f32(&mut empty, usize::MAX, 2, &default_grade),
            Err(ShadowHighlightError::InvalidRaster),
            "dimension overflow"
        );
        // 1x1 active pixel and a 1xN frame both run without panics.
        let mut single = vec![[0.2, 0.2, 0.2, 1.0]];
        assert!(shadow_highlight_frame_f32(&mut single, 1, 1, &default_grade).expect("1x1 frame"));
        let mut row = vec![[0.2, 0.2, 0.2, 1.0]; 6];
        assert!(shadow_highlight_frame_f32(&mut row, 6, 1, &default_grade).expect("1xN frame"));
        assert!(row.iter().all(|pixel| pixel.iter().all(|value| value.is_finite())));

        // Frame-level helpers report the exact identity and empty eligible sets
        // as no-change without touching the buffer.
        let mut frame = vec![[0.2, 0.2, 0.2, 1.0]; 2];
        let before = frame.clone();
        let identity = ShadowHighlightGrade::new(
            ShadowHighlightParameters { blend_with_original: 100.0, ..Default::default() },
            WS,
        )
        .expect("identity grade");
        assert!(!shadow_highlight_frame_f32(&mut frame, 2, 1, &identity).expect("identity"));
        assert_eq!(frame, before);
        let mut ineligible = vec![
            [0.2, 0.2, 0.2, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [-1.0, 0.2, 0.1, 1.0],
        ];
        let before = ineligible.clone();
        assert!(
            !shadow_highlight_frame_f32(&mut ineligible, 3, 1, &default_grade).expect("ineligible")
        );
        assert_eq!(ineligible, before);
    }

    #[test]
    fn checkpoints_fire_at_every_phase_and_cancellation_is_propagated() {
        let parameters = ShadowHighlightParameters {
            shadow_amount: 90.0,
            highlight_amount: 70.0,
            shadow_radius: 1.0,
            highlight_radius: 2.0,
            color_correction: 50.0,
            midtone_contrast: 30.0,
            ..Default::default()
        };
        let active_grade = grade(parameters);
        let input = vec![
            [0.3, 0.2, 0.1, 1.0],
            [0.8, 0.7, 0.5, 1.0],
            [0.1, 0.4, 0.6, 1.0],
            [0.05, 0.05, 0.05, 1.0],
            [0.9, 0.85, 0.8, 1.0],
            [0.4, 0.5, 0.2, 0.5],
        ];
        // 3x2 frame: 1 entry + 2 tone-prep chunks + 4 rows per radius pass
        // (2 radii) + 1 final chunk + 1 trailing checkpoint = 13 calls.
        let mut count = 0_usize;
        let mut frame = input.clone();
        let mut recording = || {
            count += 1;
            Ok::<(), Infallible>(())
        };
        apply_shadow_highlight_f32_controlled(&mut frame, 3, 2, active_grade, &mut recording)
            .expect("recording run");
        assert_eq!(
            count, 13,
            "expected checkpoint call count for 3x2, two radii"
        );
        assert_ne!(frame, input, "test fixture is active");

        let final_first = 11_usize;
        for fail_at in 0..count {
            let mut frame = input.clone();
            let mut call = 0_usize;
            let mut checkpoint = || {
                let current = call;
                call += 1;
                if current == fail_at {
                    Err("cancel")
                } else {
                    Ok(())
                }
            };
            assert_eq!(
                apply_shadow_highlight_f32_controlled(
                    &mut frame,
                    3,
                    2,
                    active_grade,
                    &mut checkpoint,
                ),
                Err("cancel"),
                "cancel at call {fail_at}"
            );
            if fail_at < final_first {
                assert_eq!(
                    frame, input,
                    "cancellation before the final map must not touch the caller buffer"
                );
            }
        }
        // The trailing checkpoint fires after the complete final map.
        let mut frame = input.clone();
        let mut call = 0_usize;
        let mut checkpoint = || {
            let current = call;
            call += 1;
            if current == count - 1 {
                Err("cancel")
            } else {
                Ok(())
            }
        };
        assert_eq!(
            apply_shadow_highlight_f32_controlled(&mut frame, 3, 2, active_grade, &mut checkpoint,),
            Err("cancel")
        );
        assert_ne!(
            frame, input,
            "trailing cancellation follows the private final map"
        );

        // Equal radii share one mean pass: 1 + 2 + 4 rows (k=1) + 1 + 1 = 9?
        // 3x2 => heights 2 for horizontal + 2 for vertical => 1 + 2 + 4 + 1 + 1 = 9.
        let equal_grade = grade(ShadowHighlightParameters {
            shadow_radius: 1.0,
            highlight_radius: 1.2,
            ..parameters
        });
        let mut frame = input.clone();
        let mut equal_count = 0_usize;
        let mut checkpoint = || {
            equal_count += 1;
            Ok::<(), Infallible>(())
        };
        apply_shadow_highlight_f32_controlled(&mut frame, 3, 2, equal_grade, &mut checkpoint)
            .expect("equal radius run");
        assert_eq!(equal_count, 9, "equal k shares one radius pass");

        // Identity short-circuits after the entry checkpoint; no-eligible
        // frames stop after the first tone-prep chunk.
        let identity = ShadowHighlightGrade::new(
            ShadowHighlightParameters { blend_with_original: 100.0, ..parameters },
            WS,
        )
        .expect("identity");
        let mut frame = input.clone();
        let mut identity_count = 0_usize;
        let mut checkpoint = || {
            identity_count += 1;
            Ok::<(), Infallible>(())
        };
        assert!(!apply_shadow_highlight_f32_controlled(
            &mut frame,
            3,
            2,
            identity,
            &mut checkpoint
        )
        .expect("identity short circuit"));
        assert_eq!(identity_count, 1, "identity only fires entry checkpoint");
        assert_eq!(frame, input);
    }

    #[test]
    fn auto_amounts_switch_is_frame_local_and_equals_equivalent_manual_amounts() {
        // Four pixels: one deep-dark (bin 0), two mid tones (neither dark nor
        // bright), one deep-bright (bin 255). H1 gives dark=bright=1/4, so
        // As=Ah=100*(0.25)/0.50=50. Auto must equal the manual (50, 50) grade
        // bit-for-bit and ignore the authored manual amounts.
        let input = gray_frame(&[0.001, 0.5, 0.6, 0.999]);
        let auto = ShadowHighlightParameters {
            auto_amounts: true,
            shadow_amount: 0.0,
            highlight_amount: 100.0,
            ..Default::default()
        };
        let mut auto_frame = input.clone();
        assert!(apply(&mut auto_frame, 4, 1, auto));
        let mut manual_frame = input.clone();
        assert!(apply(
            &mut manual_frame,
            4,
            1,
            ShadowHighlightParameters {
                auto_amounts: false,
                shadow_amount: 50.0,
                highlight_amount: 50.0,
                ..Default::default()
            }
        ));
        assert_eq!(
            auto_frame, manual_frame,
            "auto amounts equal the equivalent manual amounts bit-for-bit"
        );
        // Changing either manual amount under auto changes neither grade
        // parameters (they stay authored) nor pixels; the manual fields still
        // exist in the grade/hash.
        let auto_other_manual = ShadowHighlightParameters {
            shadow_amount: 100.0,
            highlight_amount: 0.0,
            ..auto
        };
        let mut other_manual_frame = input.clone();
        assert!(apply(&mut other_manual_frame, 4, 1, auto_other_manual));
        assert_eq!(
            other_manual_frame, auto_frame,
            "manual amounts are ignored under auto"
        );
        assert_ne!(
            ShadowHighlightGrade::new(auto, WS).expect("auto grade"),
            ShadowHighlightGrade::new(auto_other_manual, WS).expect("auto other grade"),
            "manual amounts are still part of the canonical grade"
        );
        // The default manual (50, 0) grade differs from auto (50, 50).
        let mut manual_default = input.clone();
        assert!(apply(
            &mut manual_default,
            4,
            1,
            ShadowHighlightParameters::default()
        ));
        assert_ne!(manual_default, auto_frame);

        // All-dark frame: dark=1 => As=100 (clamped), bright=0 => Ah=0.
        let dark = gray_frame(&[0.001; 4]);
        let mut auto_dark = dark.clone();
        assert!(apply(
            &mut auto_dark,
            4,
            1,
            ShadowHighlightParameters {
                auto_amounts: true,
                shadow_amount: 0.0,
                highlight_amount: 100.0,
                ..Default::default()
            }
        ));
        let mut manual_dark = dark.clone();
        assert!(apply(
            &mut manual_dark,
            4,
            1,
            ShadowHighlightParameters {
                shadow_amount: 100.0,
                highlight_amount: 0.0,
                ..Default::default()
            }
        ));
        assert_eq!(auto_dark, manual_dark, "all-dark auto uses As=100, Ah=0");
        assert_ne!(auto_dark, dark);

        // All-bright frame: bright=1 => Ah=100, dark=0 => As=0.
        let bright = gray_frame(&[0.999; 4]);
        let mut auto_bright = bright.clone();
        assert!(apply(
            &mut auto_bright,
            4,
            1,
            ShadowHighlightParameters {
                auto_amounts: true,
                shadow_amount: 100.0,
                highlight_amount: 0.0,
                ..Default::default()
            }
        ));
        let mut manual_bright = bright.clone();
        assert!(apply(
            &mut manual_bright,
            4,
            1,
            ShadowHighlightParameters {
                shadow_amount: 0.0,
                highlight_amount: 100.0,
                ..Default::default()
            }
        ));
        assert_eq!(
            auto_bright, manual_bright,
            "all-bright auto uses As=0, Ah=100"
        );
        assert_ne!(auto_bright, bright);

        // Mid-only frame: dark=bright=0 => auto amounts 0 => identity.
        let mid = gray_frame(&[0.5; 4]);
        let mut auto_mid = mid.clone();
        assert!(!apply(
            &mut auto_mid,
            4,
            1,
            ShadowHighlightParameters {
                auto_amounts: true,
                shadow_amount: 100.0,
                highlight_amount: 100.0,
                ..Default::default()
            }
        ));
        assert_eq!(auto_mid, mid, "mid-only auto frame has zero amounts");
        let mut mid_histogram = [0_u64; 256];
        mid_histogram[128] = 4;
        assert_eq!(auto_amounts(&mid_histogram, 4), (0.0, 0.0));
    }

    // -----------------------------------------------------------------------
    // Independent oracle for the normative Stage-A stage order
    // -----------------------------------------------------------------------

    fn oracle_tone(pixel: &[f32; 4], coefficients: [f32; 3]) -> Option<(f32, f32)> {
        if !pixel.iter().all(|value| value.is_finite()) || pixel[3] <= 0.0 {
            return None;
        }
        let y =
            pixel[0] * coefficients[0] + pixel[1] * coefficients[1] + pixel[2] * coefficients[2];
        if !y.is_finite() || y <= 0.0 {
            return None;
        }
        Some((y, y.clamp(0.0, 1.0)))
    }

    fn oracle_tone_bin(tone: f32) -> usize {
        (tone.clamp(0.0, 1.0) * 255.0).round() as usize
    }

    fn oracle(
        parameters: &ShadowHighlightParameters,
        coefficients: [f32; 3],
        input: &[[f32; 4]],
        width: usize,
        height: usize,
    ) -> Vec<[f32; 4]> {
        let count = width * height;
        let mut out = input.to_vec();
        let mut active = vec![false; count];
        let mut tone = vec![0.0_f32; count];
        let mut raw_histogram = [0_u64; 256];
        let mut eligible = 0_u64;
        for index in 0..count {
            if let Some((_, yc)) = oracle_tone(&input[index], coefficients) {
                active[index] = true;
                tone[index] = yc;
                raw_histogram[oracle_tone_bin(yc)] += 1;
                eligible += 1;
            }
        }
        if eligible == 0 {
            return out;
        }
        let lo = f32::from(crate::auto_correct::lower_trim_bin(
            &raw_histogram,
            eligible,
            parameters.black_clip,
        )) / 255.0;
        let hi = f32::from(crate::auto_correct::upper_trim_bin(
            &raw_histogram,
            eligible,
            parameters.white_clip,
        )) / 255.0;
        let mut tone_histogram = [0_u64; 256];
        for index in 0..count {
            if !active[index] {
                continue;
            }
            let yc = tone[index];
            let stretched = if hi > lo {
                ((yc - lo) / (hi - lo)).clamp(0.0, 1.0)
            } else {
                yc
            };
            tone[index] = stretched;
            tone_histogram[oracle_tone_bin(stretched)] += 1;
        }
        let (shadow_amount, highlight_amount) = if parameters.auto_amounts {
            let mut dark = 0_u64;
            let mut bright = 0_u64;
            for (bin, votes) in tone_histogram.iter().enumerate() {
                let bin_tone = bin as f32 / 255.0;
                if bin_tone < 0.25 {
                    dark += *votes;
                }
                if bin_tone > 0.75 {
                    bright += *votes;
                }
            }
            (
                (100.0 * (dark as f32 / eligible as f32) / 0.50).clamp(0.0, 100.0),
                (100.0 * (bright as f32 / eligible as f32) / 0.50).clamp(0.0, 100.0),
            )
        } else {
            (parameters.shadow_amount, parameters.highlight_amount)
        };
        let mean_plane = |k: usize| -> Vec<f32> {
            let mut means = vec![0.0_f32; count];
            for y in 0..height {
                for x in 0..width {
                    let mut sum = 0.0_f64;
                    let mut weights = 0.0_f64;
                    for dy in -(k as isize)..=(k as isize) {
                        let yy = (y as isize + dy).clamp(0, height as isize - 1) as usize;
                        for dx in -(k as isize)..=(k as isize) {
                            let xx = (x as isize + dx).clamp(0, width as isize - 1) as usize;
                            let index = yy * width + xx;
                            if active[index] {
                                sum += f64::from(tone[index]);
                                weights += 1.0;
                            }
                        }
                    }
                    let index = y * width + x;
                    means[index] = if weights > 0.0 {
                        (sum / weights) as f32
                    } else {
                        tone[index]
                    };
                }
            }
            means
        };
        let shadow_k = (parameters.shadow_radius.round() as usize).max(1);
        let highlight_k = (parameters.highlight_radius.round() as usize).max(1);
        let shadow_means = mean_plane(shadow_k);
        let highlight_means = if shadow_k == highlight_k {
            shadow_means.clone()
        } else {
            mean_plane(highlight_k)
        };
        let shadow_fraction = (parameters.shadow_tonal_width / 100.0).max(1.0 / 256.0);
        let highlight_fraction = (parameters.highlight_tonal_width / 100.0).max(1.0 / 256.0);
        let highlight_floor = 1.0 - highlight_fraction;
        for index in 0..count {
            if !active[index] {
                continue;
            }
            let original = input[index];
            let (_y, yc) = oracle_tone(&original, coefficients).expect("active");
            let t = tone[index];
            let shadow_own = (1.0 - t / shadow_fraction).clamp(0.0, 1.0);
            let shadow_local = (1.0 - shadow_means[index] / shadow_fraction).clamp(0.0, 1.0);
            let shadow_mask = shadow_own * shadow_local;
            let highlight_own = ((t - highlight_floor) / highlight_fraction).clamp(0.0, 1.0);
            let highlight_local =
                ((highlight_means[index] - highlight_floor) / highlight_fraction).clamp(0.0, 1.0);
            let highlight_mask = highlight_own * highlight_local;
            let shadow_gain = 1.0 + (shadow_amount / 100.0) * shadow_mask * 1.0;
            let highlight_gain = 1.0 - (highlight_amount / 100.0) * highlight_mask * 0.75;
            let gain = shadow_gain * highlight_gain;
            let ratio = t / yc;
            let mut rgb = [
                original[0] * ratio * gain,
                original[1] * ratio * gain,
                original[2] * ratio * gain,
            ];
            if rgb.iter().any(|value| !value.is_finite()) {
                continue;
            }
            let change = ((shadow_gain - 1.0) + (1.0 - highlight_gain)).clamp(0.0, 1.0);
            let saturation = (1.0 + (parameters.color_correction / 100.0) * change).clamp(0.0, 2.0);
            if saturation != 1.0 {
                let y1 =
                    rgb[0] * coefficients[0] + rgb[1] * coefficients[1] + rgb[2] * coefficients[2];
                if !y1.is_finite() {
                    continue;
                }
                rgb = [
                    y1 + (rgb[0] - y1) * saturation,
                    y1 + (rgb[1] - y1) * saturation,
                    y1 + (rgb[2] - y1) * saturation,
                ];
                if rgb.iter().any(|value| !value.is_finite()) {
                    continue;
                }
            }
            if parameters.midtone_contrast != 0.0 {
                let y2 =
                    rgb[0] * coefficients[0] + rgb[1] * coefficients[1] + rgb[2] * coefficients[2];
                if !y2.is_finite() {
                    continue;
                }
                if y2 > 0.0 && y2 < 1.0 {
                    let y3 = y2
                        + (parameters.midtone_contrast / 100.0)
                            * 2.0
                            * y2
                            * (1.0 - y2)
                            * (y2 - 0.5);
                    if !y3.is_finite() {
                        continue;
                    }
                    let factor = y3 / y2;
                    rgb = [rgb[0] * factor, rgb[1] * factor, rgb[2] * factor];
                    if rgb.iter().any(|value| !value.is_finite()) {
                        continue;
                    }
                }
            }
            let blend = parameters.blend_with_original / 100.0;
            let output = if blend == 0.0 {
                rgb
            } else {
                let keep = 1.0 - blend;
                [
                    keep * rgb[0] + blend * original[0],
                    keep * rgb[1] + blend * original[1],
                    keep * rgb[2] + blend * original[2],
                ]
            };
            if output.iter().any(|value| !value.is_finite()) {
                continue;
            }
            out[index] = [output[0], output[1], output[2], original[3]];
        }
        out
    }

    fn patterned_frame(width: usize, height: usize) -> Vec<[f32; 4]> {
        let mut frame = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let u = x as f32 / (width - 1).max(1) as f32;
                let v = y as f32 / (height - 1).max(1) as f32;
                let alpha = match (x + 2 * y) % 7 {
                    0 => 0.0,
                    3 => 0.3,
                    _ => 1.0,
                };
                frame.push([
                    0.001 + 0.9 * u + 0.1 * v,
                    0.02 + 0.7 * v + 0.05 * u,
                    0.001 + 0.5 * u * v,
                    alpha,
                ]);
            }
        }
        frame
    }

    #[test]
    fn kernel_matches_independent_direct_oracle_across_grades_and_raster_shapes() {
        let mut grades = vec![
            ShadowHighlightParameters::default(),
            ShadowHighlightParameters { auto_amounts: true, ..Default::default() },
            ShadowHighlightParameters {
                shadow_amount: 100.0,
                highlight_amount: 80.0,
                shadow_tonal_width: 35.0,
                shadow_radius: 2.0,
                highlight_tonal_width: 60.0,
                highlight_radius: 5.0,
                color_correction: -80.0,
                midtone_contrast: -55.0,
                black_clip: 12.0,
                white_clip: 7.0,
                blend_with_original: 35.0,
                auto_amounts: false,
                ..Default::default()
            },
            ShadowHighlightParameters {
                shadow_amount: 30.0,
                highlight_amount: 40.0,
                shadow_tonal_width: 100.0,
                shadow_radius: 0.4,
                highlight_tonal_width: 100.0,
                highlight_radius: 0.2,
                color_correction: 100.0,
                midtone_contrast: 100.0,
                black_clip: 0.0,
                white_clip: 0.0,
                blend_with_original: 0.0,
                auto_amounts: false,
                ..Default::default()
            },
            ShadowHighlightParameters {
                auto_amounts: true,
                shadow_tonal_width: 100.0,
                shadow_radius: 3.0,
                highlight_tonal_width: 100.0,
                highlight_radius: 4.0,
                color_correction: 100.0,
                midtone_contrast: 100.0,
                black_clip: 1.5,
                white_clip: 2.5,
                blend_with_original: 10.0,
                ..Default::default()
            },
            ShadowHighlightParameters {
                shadow_amount: 65.0,
                highlight_amount: 35.0,
                shadow_tonal_width: 0.0,
                shadow_radius: 8.0,
                highlight_tonal_width: 0.0,
                highlight_radius: 8.0,
                color_correction: 25.0,
                midtone_contrast: 0.0,
                black_clip: 5.0,
                white_clip: 5.0,
                blend_with_original: 60.0,
                auto_amounts: false,
                ..Default::default()
            },
        ];
        let shapes = [(7_usize, 5_usize), (1, 6), (6, 1), (4, 4), (2, 1), (5, 3)];
        for (grade_index, parameters) in grades.drain(..).enumerate() {
            for &(width, height) in &shapes {
                let mut input = patterned_frame(width, height);
                // Add a few ineligible/extended samples to exercise the guards.
                if width > 1 && height > 1 {
                    let index = width * height - 1;
                    input[index] = [f32::NAN, 0.2, 0.1, 1.0];
                    let index = width + 1;
                    input[index] = [-0.3, -0.1, 0.2, 1.0];
                }
                let expected = oracle(&parameters, COEFFS, &input, width, height);
                let mut actual = input.clone();
                apply(&mut actual, width, height, parameters);
                pixels_close(
                    &actual,
                    &expected,
                    2.0e-5,
                    &format!("grade {grade_index} shape {width}x{height}"),
                );
                for (index, (out, original)) in actual.iter().zip(&input).enumerate() {
                    assert_eq!(out[3].to_bits(), original[3].to_bits(), "alpha {index}");
                }
            }
        }
    }

    #[test]
    fn temporal_capability_table_requires_auto_and_smoothing_and_respects_identity() {
        // auto=false never becomes temporal, however smoothing behaves.
        assert!(!shadow_highlight_temporal_capability(
            false,
            Some(false),
            false,
            Some(2.0),
            false,
            Some(0.0),
        ));
        assert!(!shadow_highlight_temporal_capability(
            false,
            Some(false),
            true,
            Some(0.0),
            false,
            Some(0.0),
        ));
        // auto animated but smoothing statically zero: scene only is inert.
        assert!(!shadow_highlight_temporal_capability(
            true,
            None,
            false,
            Some(0.0),
            false,
            Some(0.0),
        ));
        // static auto true + static nonzero smoothing.
        assert!(shadow_highlight_temporal_capability(
            false,
            Some(true),
            false,
            Some(0.5),
            false,
            Some(0.0),
        ));
        // animated smoothing always temporal even at resolved W == 0.
        assert!(shadow_highlight_temporal_capability(
            false,
            Some(true),
            true,
            Some(0.0),
            false,
            Some(0.0),
        ));
        // animated auto with static nonzero smoothing stays temporal at auto=false.
        assert!(shadow_highlight_temporal_capability(
            true,
            None,
            false,
            Some(0.5),
            false,
            Some(0.0),
        ));
        // unreadable/invalid smoothing is treated as capable (fail-closed).
        assert!(shadow_highlight_temporal_capability(
            false,
            Some(true),
            false,
            Some(f32::NAN),
            false,
            Some(0.0),
        ));
        assert!(shadow_highlight_temporal_capability(
            false,
            Some(true),
            false,
            Some(11.0),
            false,
            Some(0.0),
        ));
        // static blend 100 is the universal identity; animated blend keeps it.
        assert!(!shadow_highlight_temporal_capability(
            false,
            Some(true),
            false,
            Some(0.5),
            false,
            Some(100.0),
        ));
        assert!(shadow_highlight_temporal_capability(
            false,
            Some(true),
            false,
            Some(0.5),
            true,
            Some(100.0),
        ));
    }

    #[test]
    fn temporal_hash_payload_is_tag_200_plus_all_17_controls_coefficients_and_plan() {
        let grade = ShadowHighlightGrade::new(
            ShadowHighlightParameters {
                auto_amounts: true,
                temporal_smoothing: 0.5,
                scene_detection: 0.25,
                blend_with_original: 35.0,
                ..Default::default()
            },
            WS,
        )
        .expect("temporal grade");
        let plan = crate::AutoCorrectTemporalPlan::new(
            [
                TimelineTime::new(-1, 25).expect("time"),
                TimelineTime::ZERO,
                TimelineTime::new(1, 25).expect("time"),
                TimelineTime::ZERO,
                TimelineTime::ZERO,
            ],
            3,
        )
        .expect("plan");
        let op = crate::EffectRenderOp::ShadowHighlightTemporal { grade, plan };
        let mut hasher = RecordingHasher::default();
        op.hash_signature(&mut hasher);
        let source = grade.parameters();
        let mut expected = vec![200_u8, 1_u8];
        for value in [
            source.shadow_amount,
            source.highlight_amount,
            source.shadow_tonal_width,
            source.shadow_radius,
            source.highlight_tonal_width,
            source.highlight_radius,
            source.color_correction,
            source.midtone_contrast,
            source.black_clip,
            source.white_clip,
            source.blend_with_original,
            source.temporal_smoothing,
            source.scene_detection,
        ] {
            expected.extend_from_slice(&value.to_bits().to_ne_bytes());
        }
        for value in grade.luminance_coefficients() {
            expected.extend_from_slice(&value.to_bits().to_ne_bytes());
        }
        expected.push(3);
        for shift in plan.shifts() {
            expected.extend_from_slice(&shift.numerator().to_ne_bytes());
            expected.extend_from_slice(&shift.denominator().to_ne_bytes());
        }
        assert_eq!(
            hasher.bytes, expected,
            "tag 200 + schema-order payload + exact plan"
        );
        assert_eq!(hasher.bytes.len(), 115);

        // Temporal-off hash_state still writes tag 198 with only the old 58 bytes.
        let mut static_hasher = RecordingHasher::default();
        grade.hash_state(&mut static_hasher);
        assert_eq!(static_hasher.bytes.len(), 58);
        assert_eq!(static_hasher.bytes[0], 198);
    }
}
