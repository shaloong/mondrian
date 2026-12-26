//! COL-09 Three-Way Color Corrector Stage A — additive v2 on `builtin.color_wheel`.
//!
//! # Scope
//!
//! The existing `builtin.color_wheel` four-row Primaries dialect is frozen:
//! `offset`/`lift`/`gamma`/`gain` keep their descriptors (via
//! [`crate::legacy_color_wheel_properties`]), their legacy
//! `EffectRenderOp::Primaries` op (hash tag 11, shape tag 12), its CPU/GPU
//! pixels and its GPU admission. Any saved subset of those four keys is a
//! legacy bag; the fresh `with_defaults` node never contains them.
//!
//! A fresh node is the **Stage A** three-way dialect: exactly the 35
//! v2-exclusive workbook controls (rows 4–38) in workbook order, grouped as
//! Balance / Tonal Range / Master Wheel / Input-Output Levels / Shadows /
//! Midtones / Highlights. Rows 1–3 (split-view preview only) and Stage B rows
//! 39–53 (secondary colour correction) are deliberately **not** represented by
//! schema, placeholder controls or inert keys in this delivery. The honest
//! Stage A coverage is therefore **35/53 effective**, with a 50/53 ceiling once
//! the 15 secondary controls exist; legacy Primaries keys count for none of
//! the 53 workbook rows.
//!
//! Any v2 key selects the three-way dialect and requires exactly the complete
//! 35-key Stage A bag. Partial (1..34), extra, mixed legacy+v2, stale
//! descriptors, wrong types, non-finite numbers and out-of-range values fail
//! closed naming the offending parameter; nothing is backfilled, migrated or
//! silently treated as legacy.
//!
//! # Clean-room CPU f32 contract
//!
//! Every numeric choice below is a Mondrian contract (`[I]`), not an
//! Adobe/Premiere/Resolve algorithm or pixel-parity claim. The workbook labels
//! and defaults come from the archived parameter tables; the formulas are
//! defined only by `.work/col09-design.md` §4.
//!
//! All arithmetic is f32 and follows this fixed order for each eligible pixel:
//!
//! 1. **Reference balance** (global): subtract the black sample, apply a
//!    signed power with per-channel exponent `ln(G0)/ln(gray)` clamped to
//!    `[0.125, 8]`, then divide by the white sample (`max(w, 1/255)`), where
//!    `G0 = 128/255`. The default `(0, G0, 1)` is the exact identity and skips
//!    the stage; otherwise every channel runs the written arithmetic.
//! 2. **Input levels** (global, with the three input pickers): per-channel
//!    `B = clamp(black_level/255 + black_picker, 0, 1)`,
//!    `W = clamp(white_level/255 + white_picker - 1, 0, 1)`,
//!    `G = clamp(gray_level * ln(clamp(gray_picker, 1/255, 254/255)) / ln(G0),
//!    0.1, 9.97)`; `t = (W == B) ? step(x > B) : (x - B)/(W - B)`;
//!    `x = max(t, 0)^(1/G)` (no upper clamp). When all channels are exactly
//!    `B=0, W=1, G=1` the whole stage is skipped, preserving negative HDR.
//! 3. **Tonal weights** from clamped working luma after input levels:
//!    `ws = 1 - smoothstep(ts-ss, ts+ss, y)`,
//!    `wh = smoothstep(th-sh, th+sh, y)`,
//!    `wm = clamp(1 - ws - wh, 0, 1)`; the `hsl_space::smoothstep` edge rule
//!    gives a hard threshold when softness is zero. Overlapping ranges are
//!    allowed and are not renormalised.
//! 4. **Wheel stage**: the master block always applies; the shadow, midtone
//!    and highlight blocks are each applied to the *current* colour and then
//!    mixed as whole-block results with `x = x + w*(block(x) - x)` in
//!    shadow → midtone → highlight order. Each block is, in order: HSL hue
//!    rotation by `hue_angle/360` turns (chroma and lightness preserved;
//!    achromatic pixels skipped); a zero-luma balance axis at
//!    `balance_angle` scaled by `clamp(luma,0,1) * magnitude/100 * gain/50`;
//!    saturation scaling around the current working luma by `saturation/100`.
//!    Default blocks `(0, 0, 50, 0, 100)` are the exact identity.
//! 5. **Output levels** (global): `x = OB + x*(OW-OB)` with
//!    `OB = output_black_level/255`, `OW = output_white_level/255`, no clamp;
//!    default `0/1` skips the stage.
//!
//! Eligibility is straight `alpha > 0` **and** all four channels finite;
//! ineligible pixels (including hidden RGB under zero coverage and non-finite
//! samples) are returned bit-for-bit unchanged. Alpha is never written.
//! Neighbour passes do not exist in Stage A: the kernel is a single per-pixel
//! pass. It allocates no scratch at all — the 8-byte-per-pixel (two f32 mask
//! planes) budget is reserved only as the future Stage B upper bound of one
//! RGBA-f32 scratch frame — is deterministic, stateless and reads only the
//! current frame. The builder elides the op exactly for the documented primary
//! defaults; the thresholds alone are inert without a non-neutral wheel block
//! and therefore do not defeat elision.
//!
//! Stage B fields are carried internally as a fixed neutral tail so the hash
//! and op tag are stable for the Stage B follow-up, but Stage A neither reads
//! them from authored bags nor accepts non-neutral values: a 50-key Stage B
//! bag fails closed with a "Stage B unavailable" diagnostic.
//!
//! The grade is CPU Float32 only, full-frame, cost `8`. There is no GPU
//! lowering, point kind or spatial pass; rendering reaches the typed
//! `UnsupportedOperation { op: "three_way_color" }` refusal. Nothing here
//! claims host Three-Way Color Corrector pixel equality.

use std::collections::HashSet;
use std::fmt;
use std::hash::{Hash, Hasher};

use mondrian_core::{
    automation::PropertyValue, Color, ParameterId, TimelineTime, WorkingColorSpace,
};
use sha2::{Digest, Sha256};

use crate::{EffectNode, EffectType};

/// Frozen legacy `builtin.color_wheel` Primaries keys (in legacy schema order).
pub const LEGACY_COLOR_WHEEL_PARAMETER_IDS: [&str; 4] = ["offset", "lift", "gamma", "gain"];

/// Stage A three-way workbook controls in schema order (workbook rows 4–38).
pub const THREE_WAY_COLOR_STAGE_A_PARAMETER_IDS: [&str; 35] = [
    "black_balance",
    "gray_balance",
    "white_balance",
    "shadow_threshold",
    "shadow_softness",
    "highlight_threshold",
    "highlight_softness",
    "master_hue_angle",
    "master_balance_magnitude",
    "master_balance_gain",
    "master_balance_angle",
    "master_saturation",
    "input_black_level",
    "input_black_picker",
    "input_gray_level",
    "input_gray_picker",
    "input_white_level",
    "input_white_picker",
    "output_black_level",
    "output_white_level",
    "shadow_hue_angle",
    "shadow_balance_magnitude",
    "shadow_balance_gain",
    "shadow_balance_angle",
    "shadow_saturation",
    "midtone_hue_angle",
    "midtone_balance_magnitude",
    "midtone_balance_gain",
    "midtone_balance_angle",
    "midtone_saturation",
    "highlight_hue_angle",
    "highlight_balance_magnitude",
    "highlight_balance_gain",
    "highlight_balance_angle",
    "highlight_saturation",
];

/// Stage B secondary-colour-correction keys (workbook rows 39–53). They are
/// carried only for the fixed 50-field internal hash/order; Stage A does not
/// expose or accept them.
pub const THREE_WAY_COLOR_STAGE_B_PARAMETER_IDS: [&str; 15] = [
    "hue_start_threshold",
    "hue_start_softness",
    "hue_end_threshold",
    "hue_end_softness",
    "saturation_start_threshold",
    "saturation_start_softness",
    "saturation_end_threshold",
    "saturation_end_softness",
    "luminance_start_threshold",
    "luminance_start_softness",
    "luminance_end_threshold",
    "luminance_end_softness",
    "soften",
    "edge_thinning",
    "invert",
];

/// The full canonical 50-field order: 35 Stage A controls followed by the 15
/// neutral Stage B placeholders.
pub const THREE_WAY_COLOR_PARAMETER_IDS: [&str; 50] = [
    "black_balance",
    "gray_balance",
    "white_balance",
    "shadow_threshold",
    "shadow_softness",
    "highlight_threshold",
    "highlight_softness",
    "master_hue_angle",
    "master_balance_magnitude",
    "master_balance_gain",
    "master_balance_angle",
    "master_saturation",
    "input_black_level",
    "input_black_picker",
    "input_gray_level",
    "input_gray_picker",
    "input_white_level",
    "input_white_picker",
    "output_black_level",
    "output_white_level",
    "shadow_hue_angle",
    "shadow_balance_magnitude",
    "shadow_balance_gain",
    "shadow_balance_angle",
    "shadow_saturation",
    "midtone_hue_angle",
    "midtone_balance_magnitude",
    "midtone_balance_gain",
    "midtone_balance_angle",
    "midtone_saturation",
    "highlight_hue_angle",
    "highlight_balance_magnitude",
    "highlight_balance_gain",
    "highlight_balance_angle",
    "highlight_saturation",
    "hue_start_threshold",
    "hue_start_softness",
    "hue_end_threshold",
    "hue_end_softness",
    "saturation_start_threshold",
    "saturation_start_softness",
    "saturation_end_threshold",
    "saturation_end_softness",
    "luminance_start_threshold",
    "luminance_start_softness",
    "luminance_end_threshold",
    "luminance_end_softness",
    "soften",
    "edge_thinning",
    "invert",
];

/// Fixed incremental per-pixel cost estimate for the three-way kernel.
pub const THREE_WAY_COLOR_ESTIMATED_COST: u32 = 8;

/// Stage B's declared upper bound: two scalar f32 mask planes (8 B/px), charged
/// conservatively as one RGBA-f32 scratch frame. Stage A itself allocates zero.
pub const THREE_WAY_COLOR_MAX_MASK_PLANES: usize = 2;

/// Domain separator of the optional SHA-256 semantic fingerprint. The render
/// op hash itself is the shared tag-203 + canonical-field stream.
pub const THREE_WAY_COLOR_FINGERPRINT_DOMAIN: &[u8] = b"mondrian.three-way-color.v1";

/// Actual `group` literals of the seven Stage A groups (workbook order).
pub const THREE_WAY_COLOR_GROUP_BALANCE: &str = "三向色轮 · 色彩平衡";
/// Actual group literal for the four tonal-range controls.
pub const THREE_WAY_COLOR_GROUP_TONE_RANGE: &str = "三向色轮 · 色调范围";
/// Actual group literal for the five master wheel controls.
pub const THREE_WAY_COLOR_GROUP_MASTER: &str = "三向色轮 · 主色轮";
/// Actual group literal for the eight input/output levels and picker rows.
pub const THREE_WAY_COLOR_GROUP_LEVELS: &str = "三向色轮 · 输入输出色阶";
/// Actual group literal for the five shadow wheel controls.
pub const THREE_WAY_COLOR_GROUP_SHADOWS: &str = "三向色轮 · 阴影";
/// Actual group literal for the five midtone wheel controls.
pub const THREE_WAY_COLOR_GROUP_MIDTONES: &str = "三向色轮 · 中间调";
/// Actual group literal for the five highlight wheel controls.
pub const THREE_WAY_COLOR_GROUP_HIGHLIGHTS: &str = "三向色轮 · 高光";

/// `128/255`, the default gray balance/picker and the reference mid-gray.
pub const THREE_WAY_COLOR_REFERENCE_GRAY: f32 = 128.0 / 255.0;
/// `1/255`, the lower clamp of every sampled color channel.
const MIN_CHANNEL_SAMPLE: f32 = 1.0 / 255.0;
/// `254/255`, the upper clamp of the gray sample/exponent denominator.
const MAX_GRAY_SAMPLE: f32 = 254.0 / 255.0;
/// Lower clamp of the reference-balance exponent.
const MIN_REFERENCE_EXPONENT: f32 = 0.125;
/// Upper clamp of the reference-balance exponent.
const MAX_REFERENCE_EXPONENT: f32 = 8.0;
/// Lower clamp of the input-levels gamma.
const MIN_INPUT_GAMMA: f32 = 0.1;
/// Upper clamp of the input-levels gamma.
const MAX_INPUT_GAMMA: f32 = 9.97;
/// Cooperative checkpoint granularity of the scalar full-frame pass.
const CHECKPOINT_PIXELS: usize = 4096;

fn canonical_zero(value: f32) -> f32 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

fn signed_pow(value: f32, exponent: f32) -> f32 {
    let magnitude = value.abs().powf(exponent);
    if value < 0.0 {
        -magnitude
    } else {
        magnitude
    }
}

fn dot(rgb: [f32; 3], luminance: [f32; 3]) -> f32 {
    rgb[0] * luminance[0] + rgb[1] * luminance[1] + rgb[2] * luminance[2]
}

fn pixel_is_eligible(pixel: &[f32; 4]) -> bool {
    pixel.iter().all(|channel| channel.is_finite()) && pixel[3] > 0.0
}

/// Dialect selected by the keys stored in one `builtin.color_wheel` bag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorWheelDialect {
    /// Only a saved subset of the frozen `offset`/`lift`/`gamma`/`gain` keys.
    Legacy,
    /// Exactly the complete 35-key Stage A three-way bag.
    ThreeWay,
    /// A complete 50-key Stage A+B bag. Recognised so Stage A can reject it
    /// with a precise "Stage B unavailable" diagnostic; no schema exists yet.
    ThreeWayStageB,
}

/// The (future) Stage B invert menu. Stage A carries only its neutral `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThreeWayColorInvert {
    /// No inversion (`0`).
    None,
    /// Invert the colour-domain limit before refinement (`1`).
    InvertLimitColor,
    /// Invert the mask after refinement (`2`).
    InvertMask,
}

impl ThreeWayColorInvert {
    /// Compact hash code (`0`/`1`/`2`).
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::InvertLimitColor => 1,
            Self::InvertMask => 2,
        }
    }
}

/// Author/compile-time failure of the three-way Stage A dialect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreeWayColorError {
    /// The node is not a `builtin.color_wheel`.
    WrongEffectType,
    /// The bag is a legacy Primaries bag and must not enter the v2 compiler.
    WrongDialect,
    /// The bag or parameter set requests Stage B secondary correction, which
    /// this Stage A build does not implement.
    StageBUnsupported {
        /// Offending parameter name(s) or a short reason.
        parameter: String,
    },
    /// A canonical Stage A parameter has no evaluated value.
    MissingParameter {
        /// Schema key / full builtin parameter id.
        parameter: &'static str,
    },
    /// A canonical parameter carried a non-Float / non-Color value.
    WrongType {
        /// Schema key.
        parameter: &'static str,
    },
    /// A Float or Color channel was NaN or infinite.
    NonFinite {
        /// Schema key.
        parameter: &'static str,
    },
    /// A Finite Float or Color channel lay outside its inclusive range.
    OutOfRange {
        /// Schema key.
        parameter: &'static str,
    },
    /// The bag's stored parameter identities are partial, mixed, duplicated or
    /// otherwise not a canonical dialect (message carries the details).
    InvalidDialect {
        /// Human-readable diagnostic naming missing/unexpected identities.
        reason: String,
    },
}

impl fmt::Display for ThreeWayColorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongEffectType => formatter.write_str("not a builtin.color_wheel effect"),
            Self::WrongDialect => {
                formatter.write_str("legacy Primaries color wheel is not a three-way bag")
            }
            Self::StageBUnsupported { parameter } => write!(
                formatter,
                "COL-09 Stage B secondary controls are not available in this Stage-A build: {parameter}"
            ),
            Self::MissingParameter { parameter } => {
                write!(formatter, "missing three-way color parameter `{parameter}`")
            }
            Self::WrongType { parameter } => {
                write!(formatter, "three-way color parameter `{parameter}` has the wrong type")
            }
            Self::NonFinite { parameter } => {
                write!(formatter, "three-way color parameter `{parameter}` must be finite")
            }
            Self::OutOfRange { parameter } => {
                write!(formatter, "three-way color parameter `{parameter}` is out of range")
            }
            Self::InvalidDialect { reason } => formatter.write_str(reason),
        }
    }
}

impl std::error::Error for ThreeWayColorError {}

/// Failure to execute the three-way Stage A CPU kernel. `E` is the caller's
/// cooperative checkpoint error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreeWayColorExecutionError<E> {
    /// The caller's checkpoint cancelled further work.
    Checkpoint(E),
    /// `width * height` does not fit in `usize`.
    ExtentOverflow,
    /// The supplied buffer carries fewer than `width * height` pixels.
    FrameTooSmall {
        /// Required pixel count.
        expected: usize,
        /// Supplied pixel count.
        actual: usize,
    },
}

impl<E: fmt::Display> fmt::Display for ThreeWayColorExecutionError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Checkpoint(error) => {
                write!(formatter, "three-way color checkpoint failed: {error}")
            }
            Self::ExtentOverflow => formatter.write_str("three-way color extent overflow"),
            Self::FrameTooSmall { expected, actual } => write!(
                formatter,
                "three-way color frame holds {actual} pixels, expected {expected}"
            ),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for ThreeWayColorExecutionError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Checkpoint(error) => Some(error),
            Self::ExtentOverflow | Self::FrameTooSmall { .. } => None,
        }
    }
}

/// Canonical 50-control parameter set in schema order.
///
/// Stage A authors populate the first 35 fields; the final 15 are fixed neutral
/// placeholders so the canonical field hash and op tag stay stable when Stage B
/// secondary correction lands. [`ThreeWayColorGrade::new`] rejects non-neutral
/// Stage B values in this build, and [`three_way_color_parameters`] never reads
/// them from an authored bag.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThreeWayColorParameters {
    /// Reference black sample (RGB, `0..=1`).
    pub black_balance: [f32; 3],
    /// Reference gray sample (RGB, `0..=1`).
    pub gray_balance: [f32; 3],
    /// Reference white sample (RGB, `0..=1`).
    pub white_balance: [f32; 3],
    /// Shadow-range threshold (`0..=255`).
    pub shadow_threshold: f32,
    /// Shadow-range softness (`0..=255`).
    pub shadow_softness: f32,
    /// Highlight-range threshold (`0..=253`).
    pub highlight_threshold: f32,
    /// Highlight-range softness (`0..=255`).
    pub highlight_softness: f32,
    /// Master hue rotation (`-180..=180` degrees).
    pub master_hue_angle: f32,
    /// Master balance magnitude (`0..=100`).
    pub master_balance_magnitude: f32,
    /// Master balance gain (`1..=100`).
    pub master_balance_gain: f32,
    /// Master balance angle (`0..=360` degrees).
    pub master_balance_angle: f32,
    /// Master saturation (`0..=200` percent).
    pub master_saturation: f32,
    /// Input black level (`0..=253`).
    pub input_black_level: f32,
    /// Input black picker offset (RGB, `0..=1`).
    pub input_black_picker: [f32; 3],
    /// Input gray level (`0.1..=9.97`).
    pub input_gray_level: f32,
    /// Input gray picker reference (RGB, `0..=1`).
    pub input_gray_picker: [f32; 3],
    /// Input white level (`2..=255`).
    pub input_white_level: f32,
    /// Input white picker offset (RGB, `0..=1`).
    pub input_white_picker: [f32; 3],
    /// Output black level (`0..=253`).
    pub output_black_level: f32,
    /// Output white level (`2..=255`).
    pub output_white_level: f32,
    /// Shadow hue rotation (`-180..=180` degrees).
    pub shadow_hue_angle: f32,
    /// Shadow balance magnitude (`0..=100`).
    pub shadow_balance_magnitude: f32,
    /// Shadow balance gain (`1..=100`).
    pub shadow_balance_gain: f32,
    /// Shadow balance angle (`0..=360` degrees).
    pub shadow_balance_angle: f32,
    /// Shadow saturation (`0..=200` percent).
    pub shadow_saturation: f32,
    /// Midtone hue rotation (`-180..=180` degrees).
    pub midtone_hue_angle: f32,
    /// Midtone balance magnitude (`0..=100`).
    pub midtone_balance_magnitude: f32,
    /// Midtone balance gain (`1..=100`).
    pub midtone_balance_gain: f32,
    /// Midtone balance angle (`0..=360` degrees).
    pub midtone_balance_angle: f32,
    /// Midtone saturation (`0..=200` percent).
    pub midtone_saturation: f32,
    /// Highlight hue rotation (`-180..=180` degrees).
    pub highlight_hue_angle: f32,
    /// Highlight balance magnitude (`0..=100`).
    pub highlight_balance_magnitude: f32,
    /// Highlight balance gain (`1..=100`).
    pub highlight_balance_gain: f32,
    /// Highlight balance angle (`0..=360` degrees).
    pub highlight_balance_angle: f32,
    /// Highlight saturation (`0..=200` percent).
    pub highlight_saturation: f32,
    /// Stage B placeholder: hue start threshold (`0..=100`).
    pub hue_start_threshold: f32,
    /// Stage B placeholder: hue start softness (`0..=100`).
    pub hue_start_softness: f32,
    /// Stage B placeholder: hue end threshold (`0..=100`).
    pub hue_end_threshold: f32,
    /// Stage B placeholder: hue end softness (`0..=100`).
    pub hue_end_softness: f32,
    /// Stage B placeholder: saturation start threshold (`0..=100`).
    pub saturation_start_threshold: f32,
    /// Stage B placeholder: saturation start softness (`0..=100`).
    pub saturation_start_softness: f32,
    /// Stage B placeholder: saturation end threshold (`0..=100`).
    pub saturation_end_threshold: f32,
    /// Stage B placeholder: saturation end softness (`0..=100`).
    pub saturation_end_softness: f32,
    /// Stage B placeholder: luminance start threshold (`0..=100`).
    pub luminance_start_threshold: f32,
    /// Stage B placeholder: luminance start softness (`0..=100`).
    pub luminance_start_softness: f32,
    /// Stage B placeholder: luminance end threshold (`0..=100`).
    pub luminance_end_threshold: f32,
    /// Stage B placeholder: luminance end softness (`0..=100`).
    pub luminance_end_softness: f32,
    /// Stage B placeholder: soften radius (`0..=50` pixels).
    pub soften: f32,
    /// Stage B placeholder: edge thinning (`-100..=100`).
    pub edge_thinning: f32,
    /// Stage B placeholder: invert menu (neutral `None`).
    pub invert: ThreeWayColorInvert,
}

impl ThreeWayColorParameters {
    /// The documented workbook defaults, including the neutral Stage B tail.
    #[must_use]
    pub const fn documented_defaults() -> Self {
        Self {
            black_balance: [0.0; 3],
            gray_balance: [THREE_WAY_COLOR_REFERENCE_GRAY; 3],
            white_balance: [1.0; 3],
            shadow_threshold: 64.0,
            shadow_softness: 10.0,
            highlight_threshold: 192.0,
            highlight_softness: 10.0,
            master_hue_angle: 0.0,
            master_balance_magnitude: 0.0,
            master_balance_gain: 50.0,
            master_balance_angle: 0.0,
            master_saturation: 100.0,
            input_black_level: 0.0,
            input_black_picker: [0.0; 3],
            input_gray_level: 1.0,
            input_gray_picker: [THREE_WAY_COLOR_REFERENCE_GRAY; 3],
            input_white_level: 255.0,
            input_white_picker: [1.0; 3],
            output_black_level: 0.0,
            output_white_level: 255.0,
            shadow_hue_angle: 0.0,
            shadow_balance_magnitude: 0.0,
            shadow_balance_gain: 50.0,
            shadow_balance_angle: 0.0,
            shadow_saturation: 100.0,
            midtone_hue_angle: 0.0,
            midtone_balance_magnitude: 0.0,
            midtone_balance_gain: 50.0,
            midtone_balance_angle: 0.0,
            midtone_saturation: 100.0,
            highlight_hue_angle: 0.0,
            highlight_balance_magnitude: 0.0,
            highlight_balance_gain: 50.0,
            highlight_balance_angle: 0.0,
            highlight_saturation: 100.0,
            hue_start_threshold: 0.0,
            hue_start_softness: 0.0,
            hue_end_threshold: 100.0,
            hue_end_softness: 0.0,
            saturation_start_threshold: 0.0,
            saturation_start_softness: 0.0,
            saturation_end_threshold: 100.0,
            saturation_end_softness: 0.0,
            luminance_start_threshold: 0.0,
            luminance_start_softness: 0.0,
            luminance_end_threshold: 100.0,
            luminance_end_softness: 0.0,
            soften: 0.0,
            edge_thinning: 0.0,
            invert: ThreeWayColorInvert::None,
        }
    }

    fn canonicalize_negative_zero(&mut self) {
        let colors = [
            &mut self.black_balance,
            &mut self.gray_balance,
            &mut self.white_balance,
            &mut self.input_black_picker,
            &mut self.input_gray_picker,
            &mut self.input_white_picker,
        ];
        for channel in colors.into_iter().flatten() {
            *channel = canonical_zero(*channel);
        }
        let scalars = [
            &mut self.shadow_threshold,
            &mut self.shadow_softness,
            &mut self.highlight_threshold,
            &mut self.highlight_softness,
            &mut self.master_hue_angle,
            &mut self.master_balance_magnitude,
            &mut self.master_balance_gain,
            &mut self.master_balance_angle,
            &mut self.master_saturation,
            &mut self.input_black_level,
            &mut self.input_gray_level,
            &mut self.input_white_level,
            &mut self.output_black_level,
            &mut self.output_white_level,
            &mut self.shadow_hue_angle,
            &mut self.shadow_balance_magnitude,
            &mut self.shadow_balance_gain,
            &mut self.shadow_balance_angle,
            &mut self.shadow_saturation,
            &mut self.midtone_hue_angle,
            &mut self.midtone_balance_magnitude,
            &mut self.midtone_balance_gain,
            &mut self.midtone_balance_angle,
            &mut self.midtone_saturation,
            &mut self.highlight_hue_angle,
            &mut self.highlight_balance_magnitude,
            &mut self.highlight_balance_gain,
            &mut self.highlight_balance_angle,
            &mut self.highlight_saturation,
            &mut self.hue_start_threshold,
            &mut self.hue_start_softness,
            &mut self.hue_end_threshold,
            &mut self.hue_end_softness,
            &mut self.saturation_start_threshold,
            &mut self.saturation_start_softness,
            &mut self.saturation_end_threshold,
            &mut self.saturation_end_softness,
            &mut self.luminance_start_threshold,
            &mut self.luminance_start_softness,
            &mut self.luminance_end_threshold,
            &mut self.luminance_end_softness,
            &mut self.soften,
            &mut self.edge_thinning,
        ];
        for value in scalars {
            *value = canonical_zero(*value);
        }
    }

    /// Whether the 15 Stage B fields are all at their neutral placeholders.
    #[must_use]
    pub fn stage_b_is_neutral(&self) -> bool {
        self.hue_start_threshold == 0.0
            && self.hue_start_softness == 0.0
            && self.hue_end_threshold == 100.0
            && self.hue_end_softness == 0.0
            && self.saturation_start_threshold == 0.0
            && self.saturation_start_softness == 0.0
            && self.saturation_end_threshold == 100.0
            && self.saturation_end_softness == 0.0
            && self.luminance_start_threshold == 0.0
            && self.luminance_start_softness == 0.0
            && self.luminance_end_threshold == 100.0
            && self.luminance_end_softness == 0.0
            && self.soften == 0.0
            && self.edge_thinning == 0.0
            && self.invert == ThreeWayColorInvert::None
    }

    fn reference_balance_is_default(&self) -> bool {
        self.black_balance == [0.0; 3]
            && self.gray_balance == [THREE_WAY_COLOR_REFERENCE_GRAY; 3]
            && self.white_balance == [1.0; 3]
    }

    fn input_levels_are_default(&self) -> bool {
        self.input_black_level == 0.0
            && self.input_black_picker == [0.0; 3]
            && self.input_gray_level == 1.0
            && self.input_gray_picker == [THREE_WAY_COLOR_REFERENCE_GRAY; 3]
            && self.input_white_level == 255.0
            && self.input_white_picker == [1.0; 3]
    }

    fn output_levels_are_default(&self) -> bool {
        self.output_black_level == 0.0 && self.output_white_level == 255.0
    }

    fn wheel_blocks_are_default(&self) -> bool {
        (
            self.master_hue_angle,
            self.master_balance_magnitude,
            self.master_balance_gain,
            self.master_balance_angle,
            self.master_saturation,
        ) == (0.0, 0.0, 50.0, 0.0, 100.0)
            && (
                self.shadow_hue_angle,
                self.shadow_balance_magnitude,
                self.shadow_balance_gain,
                self.shadow_balance_angle,
                self.shadow_saturation,
            ) == (0.0, 0.0, 50.0, 0.0, 100.0)
            && (
                self.midtone_hue_angle,
                self.midtone_balance_magnitude,
                self.midtone_balance_gain,
                self.midtone_balance_angle,
                self.midtone_saturation,
            ) == (0.0, 0.0, 50.0, 0.0, 100.0)
            && (
                self.highlight_hue_angle,
                self.highlight_balance_magnitude,
                self.highlight_balance_gain,
                self.highlight_balance_angle,
                self.highlight_saturation,
            ) == (0.0, 0.0, 50.0, 0.0, 100.0)
    }

    fn primary_controls_are_default(&self) -> bool {
        self.reference_balance_is_default()
            && self.input_levels_are_default()
            && self.wheel_blocks_are_default()
            && self.output_levels_are_default()
    }
}

impl Default for ThreeWayColorParameters {
    fn default() -> Self {
        Self::documented_defaults()
    }
}

fn check_float(
    parameter: &'static str,
    value: f32,
    minimum: f32,
    maximum: f32,
) -> Result<(), ThreeWayColorError> {
    if !value.is_finite() {
        return Err(ThreeWayColorError::NonFinite { parameter });
    }
    if !(minimum..=maximum).contains(&value) {
        return Err(ThreeWayColorError::OutOfRange { parameter });
    }
    Ok(())
}

fn check_color(parameter: &'static str, rgb: [f32; 3]) -> Result<(), ThreeWayColorError> {
    if rgb.iter().any(|channel| !channel.is_finite()) {
        return Err(ThreeWayColorError::NonFinite { parameter });
    }
    if rgb.iter().any(|channel| !(0.0..=1.0).contains(channel)) {
        return Err(ThreeWayColorError::OutOfRange { parameter });
    }
    Ok(())
}

fn validate_parameters(parameters: &ThreeWayColorParameters) -> Result<(), ThreeWayColorError> {
    check_color("black_balance", parameters.black_balance)?;
    check_color("gray_balance", parameters.gray_balance)?;
    check_color("white_balance", parameters.white_balance)?;
    check_float("shadow_threshold", parameters.shadow_threshold, 0.0, 255.0)?;
    check_float("shadow_softness", parameters.shadow_softness, 0.0, 255.0)?;
    check_float(
        "highlight_threshold",
        parameters.highlight_threshold,
        0.0,
        253.0,
    )?;
    check_float(
        "highlight_softness",
        parameters.highlight_softness,
        0.0,
        255.0,
    )?;
    check_float(
        "master_hue_angle",
        parameters.master_hue_angle,
        -180.0,
        180.0,
    )?;
    check_float(
        "master_balance_magnitude",
        parameters.master_balance_magnitude,
        0.0,
        100.0,
    )?;
    check_float(
        "master_balance_gain",
        parameters.master_balance_gain,
        1.0,
        100.0,
    )?;
    check_float(
        "master_balance_angle",
        parameters.master_balance_angle,
        0.0,
        360.0,
    )?;
    check_float(
        "master_saturation",
        parameters.master_saturation,
        0.0,
        200.0,
    )?;
    check_float(
        "input_black_level",
        parameters.input_black_level,
        0.0,
        253.0,
    )?;
    check_color("input_black_picker", parameters.input_black_picker)?;
    check_float("input_gray_level", parameters.input_gray_level, 0.1, 9.97)?;
    check_color("input_gray_picker", parameters.input_gray_picker)?;
    check_float(
        "input_white_level",
        parameters.input_white_level,
        2.0,
        255.0,
    )?;
    check_color("input_white_picker", parameters.input_white_picker)?;
    check_float(
        "output_black_level",
        parameters.output_black_level,
        0.0,
        253.0,
    )?;
    check_float(
        "output_white_level",
        parameters.output_white_level,
        2.0,
        255.0,
    )?;
    check_float(
        "shadow_hue_angle",
        parameters.shadow_hue_angle,
        -180.0,
        180.0,
    )?;
    check_float(
        "shadow_balance_magnitude",
        parameters.shadow_balance_magnitude,
        0.0,
        100.0,
    )?;
    check_float(
        "shadow_balance_gain",
        parameters.shadow_balance_gain,
        1.0,
        100.0,
    )?;
    check_float(
        "shadow_balance_angle",
        parameters.shadow_balance_angle,
        0.0,
        360.0,
    )?;
    check_float(
        "shadow_saturation",
        parameters.shadow_saturation,
        0.0,
        200.0,
    )?;
    check_float(
        "midtone_hue_angle",
        parameters.midtone_hue_angle,
        -180.0,
        180.0,
    )?;
    check_float(
        "midtone_balance_magnitude",
        parameters.midtone_balance_magnitude,
        0.0,
        100.0,
    )?;
    check_float(
        "midtone_balance_gain",
        parameters.midtone_balance_gain,
        1.0,
        100.0,
    )?;
    check_float(
        "midtone_balance_angle",
        parameters.midtone_balance_angle,
        0.0,
        360.0,
    )?;
    check_float(
        "midtone_saturation",
        parameters.midtone_saturation,
        0.0,
        200.0,
    )?;
    check_float(
        "highlight_hue_angle",
        parameters.highlight_hue_angle,
        -180.0,
        180.0,
    )?;
    check_float(
        "highlight_balance_magnitude",
        parameters.highlight_balance_magnitude,
        0.0,
        100.0,
    )?;
    check_float(
        "highlight_balance_gain",
        parameters.highlight_balance_gain,
        1.0,
        100.0,
    )?;
    check_float(
        "highlight_balance_angle",
        parameters.highlight_balance_angle,
        0.0,
        360.0,
    )?;
    check_float(
        "highlight_saturation",
        parameters.highlight_saturation,
        0.0,
        200.0,
    )?;
    check_float(
        "hue_start_threshold",
        parameters.hue_start_threshold,
        0.0,
        100.0,
    )?;
    check_float(
        "hue_start_softness",
        parameters.hue_start_softness,
        0.0,
        100.0,
    )?;
    check_float(
        "hue_end_threshold",
        parameters.hue_end_threshold,
        0.0,
        100.0,
    )?;
    check_float("hue_end_softness", parameters.hue_end_softness, 0.0, 100.0)?;
    check_float(
        "saturation_start_threshold",
        parameters.saturation_start_threshold,
        0.0,
        100.0,
    )?;
    check_float(
        "saturation_start_softness",
        parameters.saturation_start_softness,
        0.0,
        100.0,
    )?;
    check_float(
        "saturation_end_threshold",
        parameters.saturation_end_threshold,
        0.0,
        100.0,
    )?;
    check_float(
        "saturation_end_softness",
        parameters.saturation_end_softness,
        0.0,
        100.0,
    )?;
    check_float(
        "luminance_start_threshold",
        parameters.luminance_start_threshold,
        0.0,
        100.0,
    )?;
    check_float(
        "luminance_start_softness",
        parameters.luminance_start_softness,
        0.0,
        100.0,
    )?;
    check_float(
        "luminance_end_threshold",
        parameters.luminance_end_threshold,
        0.0,
        100.0,
    )?;
    check_float(
        "luminance_end_softness",
        parameters.luminance_end_softness,
        0.0,
        100.0,
    )?;
    check_float("soften", parameters.soften, 0.0, 50.0)?;
    check_float("edge_thinning", parameters.edge_thinning, -100.0, 100.0)?;
    Ok(())
}

/// Validated Stage A grade compiled for one working colour space.
///
/// Holds the canonical 35 authored controls (plus the fixed neutral Stage B
/// tail), the working-space luminance coefficients that participate in the
/// hash, and no other derived state. Cloning is cheap and deterministic.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThreeWayColorGrade {
    parameters: ThreeWayColorParameters,
    working_color_space: WorkingColorSpace,
    luminance: [f32; 3],
}

impl ThreeWayColorGrade {
    /// Validates every control, canonicalises negative zeros and compiles the
    /// working-space coefficients. Non-neutral Stage B fields are rejected in
    /// this Stage A build with [`ThreeWayColorError::StageBUnsupported`].
    pub fn new(
        parameters: ThreeWayColorParameters,
        working_color_space: WorkingColorSpace,
    ) -> Result<Self, ThreeWayColorError> {
        let mut parameters = parameters;
        parameters.canonicalize_negative_zero();
        validate_parameters(&parameters)?;
        if !parameters.stage_b_is_neutral() {
            return Err(ThreeWayColorError::StageBUnsupported {
                parameter: "Stage B secondary controls are neutral placeholders in Stage A"
                    .to_owned(),
            });
        }
        Ok(Self {
            parameters,
            working_color_space,
            luminance: working_color_space.luminance_coefficients(),
        })
    }

    /// The compiled canonical 50-field parameter set.
    #[must_use]
    pub const fn parameters(&self) -> &ThreeWayColorParameters {
        &self.parameters
    }

    /// The working colour space used to derive the luminance coefficients.
    #[must_use]
    pub const fn working_color_space(&self) -> WorkingColorSpace {
        self.working_color_space
    }

    /// The working-space luminance coefficients participating in the hash.
    #[must_use]
    pub const fn luminance_coefficients(&self) -> [f32; 3] {
        self.luminance
    }

    /// Fixed incremental cost estimate (`8`).
    #[must_use]
    pub const fn estimated_cost(&self) -> u32 {
        THREE_WAY_COLOR_ESTIMATED_COST
    }

    /// Whether the grade is the documented primary identity.
    ///
    /// Only the reference balance, all five input-level controls (levels and
    /// pickers), all four five-control wheel blocks and both output levels are
    /// required to be at their defaults. Threshold/softness rows and the future
    /// Stage B rows are inert without a non-neutral primary and therefore do
    /// not defeat elision. The default fresh bag is this identity; changing
    /// e.g. only a balance gain or angle is *not* the identity even though its
    /// block may be visually inert at magnitude zero.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.parameters.primary_controls_are_default()
    }

    /// Iterates over the 50 canonical controls in schema order, yielding each
    /// as compact canonical bits (Float bits, three RGB bits per Color, invert
    /// index `0/1/2`). Negative zero is canonicalised to positive zero.
    fn for_each_control_bits(&self, mut visit: impl FnMut(u32)) {
        let p = &self.parameters;
        for color in [
            p.black_balance,
            p.gray_balance,
            p.white_balance,
            p.input_black_picker,
            p.input_gray_picker,
            p.input_white_picker,
        ] {
            for channel in color {
                visit(canonical_zero(channel).to_bits());
            }
        }
        for value in [
            p.shadow_threshold,
            p.shadow_softness,
            p.highlight_threshold,
            p.highlight_softness,
            p.master_hue_angle,
            p.master_balance_magnitude,
            p.master_balance_gain,
            p.master_balance_angle,
            p.master_saturation,
            p.input_black_level,
            p.input_gray_level,
            p.input_white_level,
            p.output_black_level,
            p.output_white_level,
            p.shadow_hue_angle,
            p.shadow_balance_magnitude,
            p.shadow_balance_gain,
            p.shadow_balance_angle,
            p.shadow_saturation,
            p.midtone_hue_angle,
            p.midtone_balance_magnitude,
            p.midtone_balance_gain,
            p.midtone_balance_angle,
            p.midtone_saturation,
            p.highlight_hue_angle,
            p.highlight_balance_magnitude,
            p.highlight_balance_gain,
            p.highlight_balance_angle,
            p.highlight_saturation,
            p.hue_start_threshold,
            p.hue_start_softness,
            p.hue_end_threshold,
            p.hue_end_softness,
            p.saturation_start_threshold,
            p.saturation_start_softness,
            p.saturation_end_threshold,
            p.saturation_end_softness,
            p.luminance_start_threshold,
            p.luminance_start_softness,
            p.luminance_end_threshold,
            p.luminance_end_softness,
            p.soften,
            p.edge_thinning,
        ] {
            visit(canonical_zero(value).to_bits());
        }
        visit(u32::from(p.invert.as_u8()));
    }

    /// Hashes the 50 canonical controls in schema order, then the three
    /// working-space luminance coefficients. The outer render-op hash adds
    /// tag `203`; this method deliberately excludes it. Derived values are
    /// not hashed.
    pub fn hash_state(&self, state: &mut impl Hasher) {
        self.for_each_control_bits(|bits| bits.hash(state));
        for coefficient in self.luminance {
            coefficient.to_bits().hash(state);
        }
    }

    /// Optional SHA-256 semantic fingerprint over the domain separator, the 50
    /// canonical controls and the working-space coefficients. This is a
    /// convenience for diagnostics/tests; the render-op hash above is the
    /// authoritative effect hash.
    #[must_use]
    pub fn semantic_fingerprint(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(THREE_WAY_COLOR_FINGERPRINT_DOMAIN);
        self.for_each_control_bits(|bits| hasher.update(bits.to_le_bytes()));
        for coefficient in self.luminance {
            hasher.update(coefficient.to_bits().to_le_bytes());
        }
        let digest = hasher.finalize();
        let mut fingerprint = [0_u8; 32];
        fingerprint.copy_from_slice(&digest);
        fingerprint
    }

    /// Applies the primary pipeline to one finite RGB triple.
    ///
    /// Non-finite triples are returned bit-for-bit unchanged. The documented
    /// primary identity and default-identity elision return the input bits
    /// untouched. Alpha is not part of this helper; see [`Self::apply_pixel`]
    /// and [`Self::apply_frame`] for the straight-coverage eligibility gate.
    #[must_use]
    pub fn apply_rgb(&self, rgb: [f32; 3]) -> [f32; 3] {
        if rgb.iter().any(|channel| !channel.is_finite()) || self.is_identity() {
            return rgb;
        }
        self.apply_pipeline(rgb)
    }

    /// Applies the grade to one straight RGBA pixel.
    ///
    /// `alpha > 0` and all four channels finite are required; every other
    /// pixel (zero coverage, non-finite RGB or non-finite alpha) is returned
    /// bit-for-bit unchanged. Alpha is never written.
    #[must_use]
    pub fn apply_pixel(&self, pixel: [f32; 4]) -> [f32; 4] {
        if !pixel_is_eligible(&pixel) {
            return pixel;
        }
        let rgb = self.apply_rgb([pixel[0], pixel[1], pixel[2]]);
        [rgb[0], rgb[1], rgb[2], pixel[3]]
    }

    /// Applies the grade in place to a dense straight RGBA row slice.
    ///
    /// This is the unchecked convenience helper for kernel tests and callers
    /// that already own a contiguous frame; use
    /// [`apply_three_way_color_rgba_f32_controlled`] for extent validation and
    /// cooperative cancellation.
    pub fn apply_frame(&self, pixels: &mut [[f32; 4]]) {
        for pixel in pixels {
            *pixel = self.apply_pixel(*pixel);
        }
    }

    fn apply_pipeline(&self, mut x: [f32; 3]) -> [f32; 3] {
        x = self.reference_balance(x);
        x = self.input_levels(x);
        let y = dot(x, self.luminance).clamp(0.0, 1.0);
        let (shadow_weight, midtone_weight, highlight_weight) = self.tone_weights(y);
        x = self.wheel_stage(x, shadow_weight, midtone_weight, highlight_weight);
        self.output_levels(x)
    }

    fn reference_balance(&self, x: [f32; 3]) -> [f32; 3] {
        let p = &self.parameters;
        if p.reference_balance_is_default() {
            return x;
        }
        let reference_log = THREE_WAY_COLOR_REFERENCE_GRAY.ln();
        let mut out = x;
        for (channel, value) in out.iter_mut().enumerate() {
            let gray = p.gray_balance[channel].clamp(MIN_CHANNEL_SAMPLE, MAX_GRAY_SAMPLE);
            let exponent =
                (reference_log / gray.ln()).clamp(MIN_REFERENCE_EXPONENT, MAX_REFERENCE_EXPONENT);
            let shifted = *value - p.black_balance[channel];
            let powered = signed_pow(shifted, exponent);
            *value = powered / p.white_balance[channel].max(MIN_CHANNEL_SAMPLE);
        }
        out
    }

    fn input_levels(&self, x: [f32; 3]) -> [f32; 3] {
        let p = &self.parameters;
        let reference_log = THREE_WAY_COLOR_REFERENCE_GRAY.ln();
        let mut black = [0.0_f32; 3];
        let mut white = [0.0_f32; 3];
        let mut gamma = [0.0_f32; 3];
        for channel in 0..3 {
            black[channel] =
                (p.input_black_level / 255.0 + p.input_black_picker[channel]).clamp(0.0, 1.0);
            white[channel] =
                (p.input_white_level / 255.0 + p.input_white_picker[channel] - 1.0).clamp(0.0, 1.0);
            let gray = p.input_gray_picker[channel].clamp(MIN_CHANNEL_SAMPLE, MAX_GRAY_SAMPLE);
            gamma[channel] = (p.input_gray_level * gray.ln() / reference_log)
                .clamp(MIN_INPUT_GAMMA, MAX_INPUT_GAMMA);
        }
        if (0..3)
            .all(|channel| black[channel] == 0.0 && white[channel] == 1.0 && gamma[channel] == 1.0)
        {
            return x;
        }
        let mut out = x;
        for channel in 0..3 {
            let t = if white[channel] == black[channel] {
                if x[channel] > black[channel] {
                    1.0
                } else {
                    0.0
                }
            } else {
                (x[channel] - black[channel]) / (white[channel] - black[channel])
            };
            out[channel] = t.max(0.0).powf(1.0 / gamma[channel]);
        }
        out
    }

    fn tone_weights(&self, y: f32) -> (f32, f32, f32) {
        let p = &self.parameters;
        let shadow_threshold = p.shadow_threshold / 255.0;
        let shadow_softness = p.shadow_softness / 255.0;
        let highlight_threshold = p.highlight_threshold / 255.0;
        let highlight_softness = p.highlight_softness / 255.0;
        let shadow = 1.0
            - crate::hsl_space::smoothstep(
                shadow_threshold - shadow_softness,
                shadow_threshold + shadow_softness,
                y,
            );
        let highlight = crate::hsl_space::smoothstep(
            highlight_threshold - highlight_softness,
            highlight_threshold + highlight_softness,
            y,
        );
        let midtone = (1.0 - shadow - highlight).clamp(0.0, 1.0);
        (shadow, midtone, highlight)
    }

    fn wheel_stage(&self, x: [f32; 3], shadow: f32, midtone: f32, highlight: f32) -> [f32; 3] {
        let p = &self.parameters;
        let mut x = self.apply_wheel_block(
            x,
            WheelBlock {
                hue_angle: p.master_hue_angle,
                balance_magnitude: p.master_balance_magnitude,
                balance_gain: p.master_balance_gain,
                balance_angle: p.master_balance_angle,
                saturation: p.master_saturation,
            },
        );
        let shadow_block = self.apply_wheel_block(
            x,
            WheelBlock {
                hue_angle: p.shadow_hue_angle,
                balance_magnitude: p.shadow_balance_magnitude,
                balance_gain: p.shadow_balance_gain,
                balance_angle: p.shadow_balance_angle,
                saturation: p.shadow_saturation,
            },
        );
        x = mix(x, shadow_block, shadow);
        let midtone_block = self.apply_wheel_block(
            x,
            WheelBlock {
                hue_angle: p.midtone_hue_angle,
                balance_magnitude: p.midtone_balance_magnitude,
                balance_gain: p.midtone_balance_gain,
                balance_angle: p.midtone_balance_angle,
                saturation: p.midtone_saturation,
            },
        );
        x = mix(x, midtone_block, midtone);
        let highlight_block = self.apply_wheel_block(
            x,
            WheelBlock {
                hue_angle: p.highlight_hue_angle,
                balance_magnitude: p.highlight_balance_magnitude,
                balance_gain: p.highlight_balance_gain,
                balance_angle: p.highlight_balance_angle,
                saturation: p.highlight_saturation,
            },
        );
        mix(x, highlight_block, highlight)
    }

    fn apply_wheel_block(&self, mut v: [f32; 3], block: WheelBlock) -> [f32; 3] {
        if block.hue_angle != 0.0 {
            let (high, low) = crate::hsl_space::extremes(v);
            let chroma = high - low;
            if chroma > crate::hsl_space::NEUTRAL_CHROMA {
                let hue = crate::hsl_space::hue_turns(v, high, chroma);
                let rotated = (hue + block.hue_angle / 360.0).rem_euclid(1.0);
                v = crate::hsl_space::from_hue_chroma_lightness(
                    rotated,
                    chroma,
                    (high + low) / 2.0,
                );
            }
        }
        if block.balance_magnitude != 0.0 {
            let luma = dot(v, self.luminance).clamp(0.0, 1.0);
            let pure =
                crate::hsl_space::from_hue_chroma_lightness(block.balance_angle / 360.0, 1.0, 0.5);
            let pure_luma = dot(pure, self.luminance);
            let axis = [
                pure[0] - pure_luma,
                pure[1] - pure_luma,
                pure[2] - pure_luma,
            ];
            let peak = axis[0].abs().max(axis[1].abs()).max(axis[2].abs());
            let scale = luma * (block.balance_magnitude / 100.0) * (block.balance_gain / 50.0);
            let axis = [axis[0] / peak, axis[1] / peak, axis[2] / peak];
            v = [
                v[0] + scale * axis[0],
                v[1] + scale * axis[1],
                v[2] + scale * axis[2],
            ];
        }
        if block.saturation != 100.0 {
            let luma = dot(v, self.luminance);
            let saturation = block.saturation / 100.0;
            v = [
                luma + (v[0] - luma) * saturation,
                luma + (v[1] - luma) * saturation,
                luma + (v[2] - luma) * saturation,
            ];
        }
        v
    }

    fn output_levels(&self, x: [f32; 3]) -> [f32; 3] {
        let p = &self.parameters;
        if p.output_levels_are_default() {
            return x;
        }
        let black = p.output_black_level / 255.0;
        let white = p.output_white_level / 255.0;
        [
            black + x[0] * (white - black),
            black + x[1] * (white - black),
            black + x[2] * (white - black),
        ]
    }
}

impl Default for ThreeWayColorGrade {
    fn default() -> Self {
        Self::new(
            ThreeWayColorParameters::default(),
            WorkingColorSpace::LinearRec709,
        )
        .expect("the documented three-way defaults are valid and neutral")
    }
}

#[derive(Debug, Clone, Copy)]
struct WheelBlock {
    hue_angle: f32,
    balance_magnitude: f32,
    balance_gain: f32,
    balance_angle: f32,
    saturation: f32,
}

fn mix(a: [f32; 3], b: [f32; 3], weight: f32) -> [f32; 3] {
    [
        a[0] + weight * (b[0] - a[0]),
        a[1] + weight * (b[1] - a[1]),
        a[2] + weight * (b[2] - a[2]),
    ]
}

fn color_wheel_parameter_id(parameter: &str) -> ParameterId {
    EffectType::ColorWheel
        .parameter_id(parameter)
        .unwrap_or_else(|_| panic!("builtin color wheel parameter `{parameter}`"))
}

fn legacy_parameter_id(parameter: &str) -> ParameterId {
    color_wheel_parameter_id(parameter)
}

fn is_legacy_color_wheel_id(parameter_id: &ParameterId) -> bool {
    LEGACY_COLOR_WHEEL_PARAMETER_IDS
        .iter()
        .any(|parameter| &legacy_parameter_id(parameter) == parameter_id)
}

fn stage_a_parameter_id(parameter: &str) -> ParameterId {
    color_wheel_parameter_id(parameter)
}

/// Structurally classifies a `builtin.color_wheel` bag and enforces the
/// complete-bag rule.
///
/// * Legacy: any saved subset (0–4 keys) of `offset`/`lift`/`gamma`/`gain` and
///   no other key. Missing legacy keys keep the frozen old defaults.
/// * Three-way Stage A: exactly the 35 v2-exclusive Stage A identities.
/// * Three-way Stage B: exactly the 50 Stage A+B identities. This Stage A build
///   recognises that shape so it can fail closed with a Stage B diagnostic;
///   no Stage B schema exists yet.
///
/// Any duplicate, partial, mixed, stale or unknown key fails with an error
/// naming the missing/unexpected parameter identities. Classification uses
/// definition-stable parameter ids, so clip placement namespacing does not
/// change the answer.
///
/// # Errors
///
/// Returns a human-readable diagnostic for non-`builtin.color_wheel` effects
/// and for every non-canonical bag; graph/prepared validation maps it to
/// `InvalidAuthorState`.
pub fn color_wheel_dialect(effect: &EffectNode) -> Result<ColorWheelDialect, String> {
    if effect.effect_type != EffectType::ColorWheel {
        return Err(format!(
            "effect `{}` is not a builtin.color_wheel instance",
            effect.effect_type.key()
        ));
    }
    let stored = effect
        .properties
        .iter()
        .map(|(_, property)| property.descriptor.parameter_id())
        .collect::<Vec<&ParameterId>>();
    let mut unique = HashSet::with_capacity(stored.len());
    for parameter_id in &stored {
        if !unique.insert(*parameter_id) {
            return Err(format!(
                "duplicate builtin.color_wheel parameter identity `{}`",
                parameter_id.as_str()
            ));
        }
    }
    if stored.iter().all(|parameter_id| is_legacy_color_wheel_id(parameter_id)) {
        return Ok(ColorWheelDialect::Legacy);
    }
    let stage_a_ids = THREE_WAY_COLOR_STAGE_A_PARAMETER_IDS.map(stage_a_parameter_id);
    let stage_b_ids = THREE_WAY_COLOR_STAGE_B_PARAMETER_IDS.map(color_wheel_parameter_id);
    let mut missing = stage_a_ids
        .iter()
        .filter(|id| !stored.contains(id))
        .map(|id| id.as_str().to_owned())
        .collect::<Vec<_>>();
    let mut unexpected = stored
        .iter()
        .filter(|id| !stage_a_ids.contains(*id))
        .map(|id| id.as_str().to_owned())
        .collect::<Vec<_>>();
    missing.sort_unstable();
    unexpected.sort_unstable();
    if missing.is_empty() && unexpected.is_empty() {
        return Ok(ColorWheelDialect::ThreeWay);
    }
    if missing.is_empty()
        && stored.len() == THREE_WAY_COLOR_PARAMETER_IDS.len()
        && stage_b_ids.iter().all(|id| stored.iter().any(|stored_id| **stored_id == *id))
    {
        return Ok(ColorWheelDialect::ThreeWayStageB);
    }
    let stage_b_present = unexpected
        .iter()
        .any(|id| stage_b_ids.iter().any(|stage_b| stage_b.as_str() == id.as_str()));
    Err(format!(
        "three-way color bag must carry exactly the 35 Stage-A controls; missing: {missing:?}; unexpected: {unexpected:?}{}",
        if stage_b_present {
            " (COL-09 Stage B secondary controls are not available in this Stage-A build)"
        } else {
            ""
        }
    ))
}

/// Presentation predicate: true when a `builtin.color_wheel` bag stores at
/// least one key that is not one of the four frozen legacy Primaries ids.
///
/// It is deliberately structural rather than validity-based: a malformed bag
/// carrying any v2 (or unknown) key is presented as a three-way attempt and
/// never falls back to the legacy four-row editor. An empty bag and any saved
/// legacy subset return false. Definition-stable parameter ids keep the answer
/// unchanged after clip placement namespaces the authoring paths.
#[must_use]
pub fn color_wheel_uses_three_way_dialect(effect: &EffectNode) -> bool {
    effect.effect_type == EffectType::ColorWheel
        && effect
            .properties
            .iter()
            .any(|(_, property)| !is_legacy_color_wheel_id(property.descriptor.parameter_id()))
}

/// Evaluates the 35 Stage A controls of a canonical three-way bag at `time`
/// and compiles the validated grade for `working_color_space`.
///
/// Every stored canonical value is evaluated at the exact authored time and
/// validated: missing, wrong-typed, non-finite or out-of-range values fail
/// closed with a parameter-naming error. Legacy bags and Stage B bags are not
/// accepted here. This is the single compiler shared by the graph builder and
/// `prepared` author-state validation, so animated frames and zero-time checks
/// agree.
///
/// # Errors
///
/// Returns [`ThreeWayColorError`]; [`ThreeWayColorError::InvalidDialect`]
/// carries the structural classification diagnostic for partial/mixed bags.
pub fn three_way_color_parameters(
    effect: &EffectNode,
    time: TimelineTime,
    working_color_space: WorkingColorSpace,
) -> Result<ThreeWayColorGrade, ThreeWayColorError> {
    if effect.effect_type != EffectType::ColorWheel {
        return Err(ThreeWayColorError::WrongEffectType);
    }
    let dialect = color_wheel_dialect(effect)
        .map_err(|reason| ThreeWayColorError::InvalidDialect { reason })?;
    match dialect {
        ColorWheelDialect::Legacy => return Err(ThreeWayColorError::WrongDialect),
        ColorWheelDialect::ThreeWayStageB => {
            return Err(ThreeWayColorError::StageBUnsupported {
                parameter: "50-key Stage B bag".to_owned(),
            });
        }
        ColorWheelDialect::ThreeWay => {}
    }
    let number = |parameter: &'static str| -> Result<f32, ThreeWayColorError> {
        match effect.evaluate_parameter(&stage_a_parameter_id(parameter), time) {
            Some(PropertyValue::Float(value)) => Ok(value),
            Some(_) => Err(ThreeWayColorError::WrongType { parameter }),
            None => Err(ThreeWayColorError::MissingParameter { parameter }),
        }
    };
    let color = |parameter: &'static str| -> Result<[f32; 3], ThreeWayColorError> {
        match effect.evaluate_parameter(&stage_a_parameter_id(parameter), time) {
            Some(PropertyValue::Color(Color { r, g, b, .. })) => Ok([r, g, b]),
            Some(_) => Err(ThreeWayColorError::WrongType { parameter }),
            None => Err(ThreeWayColorError::MissingParameter { parameter }),
        }
    };
    let parameters = ThreeWayColorParameters {
        black_balance: color("black_balance")?,
        gray_balance: color("gray_balance")?,
        white_balance: color("white_balance")?,
        shadow_threshold: number("shadow_threshold")?,
        shadow_softness: number("shadow_softness")?,
        highlight_threshold: number("highlight_threshold")?,
        highlight_softness: number("highlight_softness")?,
        master_hue_angle: number("master_hue_angle")?,
        master_balance_magnitude: number("master_balance_magnitude")?,
        master_balance_gain: number("master_balance_gain")?,
        master_balance_angle: number("master_balance_angle")?,
        master_saturation: number("master_saturation")?,
        input_black_level: number("input_black_level")?,
        input_black_picker: color("input_black_picker")?,
        input_gray_level: number("input_gray_level")?,
        input_gray_picker: color("input_gray_picker")?,
        input_white_level: number("input_white_level")?,
        input_white_picker: color("input_white_picker")?,
        output_black_level: number("output_black_level")?,
        output_white_level: number("output_white_level")?,
        shadow_hue_angle: number("shadow_hue_angle")?,
        shadow_balance_magnitude: number("shadow_balance_magnitude")?,
        shadow_balance_gain: number("shadow_balance_gain")?,
        shadow_balance_angle: number("shadow_balance_angle")?,
        shadow_saturation: number("shadow_saturation")?,
        midtone_hue_angle: number("midtone_hue_angle")?,
        midtone_balance_magnitude: number("midtone_balance_magnitude")?,
        midtone_balance_gain: number("midtone_balance_gain")?,
        midtone_balance_angle: number("midtone_balance_angle")?,
        midtone_saturation: number("midtone_saturation")?,
        highlight_hue_angle: number("highlight_hue_angle")?,
        highlight_balance_magnitude: number("highlight_balance_magnitude")?,
        highlight_balance_gain: number("highlight_balance_gain")?,
        highlight_balance_angle: number("highlight_balance_angle")?,
        highlight_saturation: number("highlight_saturation")?,
        ..ThreeWayColorParameters::documented_defaults()
    };
    ThreeWayColorGrade::new(parameters, working_color_space)
}

/// Applies a validated Stage A grade in place to a dense straight RGBA-f32
/// frame with cooperative checkpointing.
///
/// The pass is full-frame and per-pixel; it allocates no scratch (the Stage B
/// two-f32-plane budget is not used in Stage A). The checkpoint is polled at
/// entry, once per 4096-pixel output chunk and once at the end; a checkpoint
/// failure is returned unchanged.
///
/// `width * height` must fit in `usize`, and `pixels` must hold at least
/// `width * height` pixels. Extras beyond that count are not read or written.
/// On a checkpoint failure the caller's buffer may already contain a processed
/// prefix; callers own the private working buffer and must not publish it.
///
/// # Errors
///
/// Returns [`ThreeWayColorExecutionError`] for checkpoint cancellation, extent
/// overflow or an undersized pixel slice.
pub fn apply_three_way_color_rgba_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &ThreeWayColorGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), ThreeWayColorExecutionError<E>> {
    checkpoint().map_err(ThreeWayColorExecutionError::Checkpoint)?;
    let Some(pixel_count) = width.checked_mul(height) else {
        return Err(ThreeWayColorExecutionError::ExtentOverflow);
    };
    if pixel_count == 0 {
        return Ok(());
    }
    if pixels.len() < pixel_count {
        return Err(ThreeWayColorExecutionError::FrameTooSmall {
            expected: pixel_count,
            actual: pixels.len(),
        });
    }
    for chunk in pixels[..pixel_count].chunks_mut(CHECKPOINT_PIXELS) {
        checkpoint().map_err(ThreeWayColorExecutionError::Checkpoint)?;
        for pixel in chunk {
            *pixel = grade.apply_pixel(*pixel);
        }
    }
    checkpoint().map_err(ThreeWayColorExecutionError::Checkpoint)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;
    const WORKING_SPACES: [WorkingColorSpace; 4] = [
        WorkingColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg,
    ];

    fn default_parameters() -> ThreeWayColorParameters {
        ThreeWayColorParameters::documented_defaults()
    }

    fn grade_with(mutate: impl FnOnce(&mut ThreeWayColorParameters)) -> ThreeWayColorGrade {
        let mut parameters = default_parameters();
        mutate(&mut parameters);
        ThreeWayColorGrade::new(parameters, WS).expect("valid test grade")
    }

    fn close(actual: f32, expected: f32, tolerance: f32) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "expected {expected}, got {actual} (tolerance {tolerance})"
        );
    }

    fn channels_close(actual: [f32; 3], expected: [f32; 3], tolerance: f32) {
        for channel in 0..3 {
            close(actual[channel], expected[channel], tolerance);
        }
    }

    fn weights_close(actual: (f32, f32, f32), expected: (f32, f32, f32), tolerance: f32) {
        close(actual.0, expected.0, tolerance);
        close(actual.1, expected.1, tolerance);
        close(actual.2, expected.2, tolerance);
    }

    fn reference_log() -> f32 {
        THREE_WAY_COLOR_REFERENCE_GRAY.ln()
    }

    fn expected_red_axis() -> [f32; 3] {
        let l = WS.luminance_coefficients();
        // The zero-luma red hue axis is `pure - dot(pure, L)` (the scalar luma
        // is broadcast to all channels), normalised by its largest magnitude:
        // [1 - Lr, -Lr, -Lr] / (1 - Lr).
        let lr = f64::from(l[0]);
        let peak = 1.0 - lr;
        [1.0_f32, (-lr / peak) as f32, (-lr / peak) as f32]
    }

    #[derive(Default)]
    struct RecordingHasher(Vec<u8>);

    impl Hasher for RecordingHasher {
        fn finish(&self) -> u64 {
            0
        }
        fn write(&mut self, bytes: &[u8]) {
            self.0.extend_from_slice(bytes);
        }
    }

    fn hash_bytes(grade: &ThreeWayColorGrade) -> Vec<u8> {
        let mut hasher = RecordingHasher::default();
        grade.hash_state(&mut hasher);
        hasher.0
    }

    type ControlMutation = (&'static str, fn(&mut ThreeWayColorParameters));

    fn expect_out_of_range(
        parameter: &'static str,
        mutate: impl FnOnce(&mut ThreeWayColorParameters),
    ) {
        let mut parameters = default_parameters();
        mutate(&mut parameters);
        match ThreeWayColorGrade::new(parameters, WS) {
            Err(ThreeWayColorError::OutOfRange { parameter: actual }) => {
                assert_eq!(actual, parameter)
            }
            other => panic!("expected out-of-range `{parameter}`, got {other:?}"),
        }
    }

    fn expect_non_finite(
        parameter: &'static str,
        mutate: impl FnOnce(&mut ThreeWayColorParameters),
    ) {
        let mut parameters = default_parameters();
        mutate(&mut parameters);
        match ThreeWayColorGrade::new(parameters, WS) {
            Err(ThreeWayColorError::NonFinite { parameter: actual }) => {
                assert_eq!(actual, parameter)
            }
            other => panic!("expected non-finite `{parameter}`, got {other:?}"),
        }
    }

    #[test]
    fn documented_defaults_are_identity_in_every_working_space_and_preserve_bits() {
        let defaults = ThreeWayColorParameters::documented_defaults();
        assert_eq!(defaults, ThreeWayColorParameters::default());
        assert_eq!(defaults.black_balance, [0.0; 3]);
        assert_eq!(defaults.gray_balance, [THREE_WAY_COLOR_REFERENCE_GRAY; 3]);
        assert_eq!(defaults.white_balance, [1.0; 3]);
        assert_eq!(defaults.input_black_picker, [0.0; 3]);
        assert_eq!(
            defaults.input_gray_picker,
            [THREE_WAY_COLOR_REFERENCE_GRAY; 3]
        );
        assert_eq!(defaults.input_white_picker, [1.0; 3]);
        assert_eq!(defaults.master_balance_gain, 50.0);
        assert_eq!(defaults.master_saturation, 100.0);
        assert_eq!(defaults.invert, ThreeWayColorInvert::None);
        assert!(defaults.stage_b_is_neutral());

        let pixels = [
            [0.2_f32, 0.4, 0.8, 0.5],
            [-0.25, 2.0, 3.5, 1.0],
            [-0.0, 0.0, -0.0, 0.0],
            [f32::NAN, 0.2, 0.3, 1.0],
            [0.2, f32::INFINITY, 0.3, 1.0],
            [0.2, 0.3, f32::NEG_INFINITY, 1.0],
            [0.2, 0.3, 0.4, f32::NAN],
            [0.2, 0.3, 0.4, -0.5],
            [0.2, 0.3, 0.4, f32::INFINITY],
        ];
        for space in WORKING_SPACES {
            let grade =
                ThreeWayColorGrade::new(defaults, space).expect("documented defaults compile");
            assert!(grade.is_identity(), "{space:?}");
            assert_eq!(grade.estimated_cost(), 8);
            assert_eq!(grade.working_color_space(), space);
            assert_eq!(
                grade.luminance_coefficients(),
                space.luminance_coefficients()
            );
            let mut frame = pixels;
            grade.apply_frame(&mut frame);
            for (input, output) in pixels.iter().zip(frame.iter()) {
                assert_eq!(
                    input.map(f32::to_bits),
                    output.map(f32::to_bits),
                    "default identity must preserve every bit in {space:?}"
                );
            }
            assert_eq!(
                grade.apply_rgb([f32::NAN, 0.2, 0.3]).map(f32::to_bits),
                [f32::NAN, 0.2, 0.3].map(f32::to_bits)
            );
        }
        assert_eq!(ThreeWayColorGrade::default(), grade_with(|_| {}));
    }

    #[test]
    fn reference_balance_maps_samples_neutralizes_each_channel_and_composes_in_order() {
        let black = grade_with(|p| p.black_balance = [0.2, 0.1, 0.05]);
        channels_close(black.apply_rgb([0.2, 0.6, 0.8]), [0.0, 0.5, 0.75], 1.0e-6);

        // Each gray sample neutralises its own channel to G0.
        let gray = grade_with(|p| p.gray_balance = [0.3, 0.5, 0.7]);
        channels_close(
            gray.apply_rgb([0.3, 0.5, 0.7]),
            [THREE_WAY_COLOR_REFERENCE_GRAY; 3],
            2.0e-6,
        );

        // Each white sample is pushed to one by the per-channel division.
        let white = grade_with(|p| p.white_balance = [0.9, 0.85, 0.75]);
        channels_close(white.apply_rgb([0.9, 0.85, 0.75]), [1.0; 3], 2.0e-6);
        channels_close(white.apply_rgb([0.45, 0.425, 0.375]), [0.5; 3], 2.0e-6);

        // Fixed order: subtract black -> signed power -> divide by white.
        let grade = grade_with(|p| {
            p.black_balance = [0.2; 3];
            p.gray_balance = [0.3; 3];
            p.white_balance = [0.8; 3];
        });
        let exponent = (reference_log() / 0.3_f32.ln()).clamp(0.125, 8.0);
        let input = [0.5_f32, 0.6, 0.7];
        let expected = input.map(|value| (value - 0.2).powf(exponent) / 0.8);
        channels_close(grade.apply_rgb(input), expected, 2.0e-6);

        // Clamped samples and exponents stay finite: g=0 -> 1/255, g=1 ->
        // 254/255, w=0 -> division by 1/255. Negative inputs use signed power.
        let clamped = grade_with(|p| {
            p.gray_balance = [0.0, 1.0, 0.5];
            p.white_balance = [0.0, 0.5, 1.0];
        });
        let input = [-0.3_f32, 0.4, 0.6];
        let exponent_zero = (reference_log() / (1.0_f32 / 255.0).ln()).clamp(0.125, 8.0);
        let l0 = -0.3_f32.powf(exponent_zero) / (1.0_f32 / 255.0);
        let l1 = 0.4_f32.powf((reference_log() / (254.0_f32 / 255.0).ln()).clamp(0.125, 8.0));
        let l2 = 0.6_f32.powf((reference_log() / 0.5_f32.ln()).clamp(0.125, 8.0));
        let expected = [l0, l1 / 0.5, l2];
        let actual = clamped.apply_rgb(input);
        channels_close(actual, expected, 2.0e-5);
        assert!(actual.iter().all(|channel| channel.is_finite()));

        // Alpha is not read by the reference stage and the pixel entry keeps
        // it bit-for-bit.
        let alpha_grade = grade_with(|p| p.black_balance = [0.2, 0.1, 0.05]);
        let pixel = alpha_grade.apply_pixel([0.2, 0.6, 0.8, 0.37]);
        assert_eq!(pixel[3].to_bits(), 0.37_f32.to_bits());
        channels_close([pixel[0], pixel[1], pixel[2]], [0.0, 0.5, 0.75], 1.0e-6);
    }

    #[test]
    fn input_levels_handle_levels_pickers_gamma_inversion_step_and_default_skip() {
        let levels = grade_with(|p| {
            p.input_black_level = 51.0; // B = 0.2
            p.input_white_level = 204.0; // W = 0.8
        });
        channels_close(levels.apply_rgb([0.2, 0.5, 0.8]), [0.0, 0.5, 1.0], 2.0e-6);
        channels_close(levels.apply_rgb([-0.5, 0.0, 0.1]), [0.0, 0.0, 0.0], 1.0e-6);

        // No upper clamp: above W the linear t exceeds one and is powered only.
        let lifted = grade_with(|p| {
            p.input_black_level = 128.0; // B = 128/255, W = 1
        });
        let black = 128.0_f32 / 255.0;
        channels_close(
            lifted.apply_rgb([0.0, 0.5, 1.5]),
            [
                0.0,
                ((0.5 - black) / (1.0 - black)).max(0.0),
                ((1.5 - black) / (1.0 - black)).max(0.0),
            ],
            2.0e-6,
        );
        assert!(lifted.apply_rgb([1.5, 1.5, 1.5])[0] > 1.0);

        // B == W is the Levels hard step: x > B maps to one, otherwise zero.
        // A zero white picker with the default white level makes
        // W = 1 + 0 - 1 = 0 exactly equal to the default B = 0 in f32.
        let hard = grade_with(|p| p.input_white_picker = [0.0; 3]);
        channels_close(hard.apply_rgb([0.0, 0.4, 0.6]), [0.0, 1.0, 1.0], 1.0e-6);

        // W < B inverts the mapping without an error.
        let inverted = grade_with(|p| {
            p.input_black_level = 204.0; // B = 0.8
            p.input_white_level = 51.0; // W = 0.2
        });
        let inverted_out = inverted.apply_rgb([0.8, 0.5, 0.2]);
        channels_close(inverted_out, [0.0, 0.5, 1.0], 2.0e-6);
        assert!(inverted.apply_rgb([0.0, 0.0, 0.0])[0] > 1.0);
        channels_close(inverted.apply_rgb([1.0, 1.0, 1.0]), [0.0; 3], 1.0e-6);

        // Numeric Levels gamma: gray_level=2 is the square root.
        let gamma = grade_with(|p| p.input_gray_level = 2.0);
        channels_close(gamma.apply_rgb([0.25, 0.36, 0.81]), [0.5, 0.6, 0.9], 2.0e-6);

        // The gray picker maps its sample to G0; the numeric control then
        // multiplies the exponent (master x picker composition).
        let picker_gray = grade_with(|p| p.input_gray_picker = [0.3; 3]);
        channels_close(
            picker_gray.apply_rgb([0.3, 0.3, 0.3]),
            [THREE_WAY_COLOR_REFERENCE_GRAY; 3],
            2.0e-6,
        );
        let composed = grade_with(|p| {
            p.input_gray_level = 2.0;
            p.input_gray_picker = [0.3; 3];
        });
        let expected = THREE_WAY_COLOR_REFERENCE_GRAY.sqrt();
        channels_close(composed.apply_rgb([0.3; 3]), [expected; 3], 2.0e-6);

        // Black picker is a per-channel black-point offset.
        let picker_black = grade_with(|p| p.input_black_picker = [0.1, 0.08, 0.06]);
        channels_close(picker_black.apply_rgb([0.1, 0.08, 0.06]), [0.0; 3], 1.0e-6);
        channels_close(
            picker_black.apply_rgb([0.2, 0.18, 0.16]),
            [
                (0.2 - 0.1) / 0.9,
                (0.18 - 0.08) / 0.92,
                (0.16 - 0.06) / 0.94,
            ],
            2.0e-6,
        );

        // White picker subtracts one from the per-channel white point.
        let picker_white = grade_with(|p| p.input_white_picker = [0.9, 0.85, 0.75]);
        channels_close(picker_white.apply_rgb([0.9, 0.85, 0.75]), [1.0; 3], 2.0e-6);
        channels_close(
            picker_white.apply_rgb([1.0, 1.0, 1.0]),
            [1.0 / 0.9, 1.0 / 0.85, 1.0 / 0.75],
            2.0e-6,
        );

        // When every channel is exactly B=0,W=1,G=1 the whole stage skips and
        // leaves negative/extended values untouched (including the -0 sign).
        let output_offset = grade_with(|p| p.output_black_level = 10.0);
        let negative = [-0.25_f32, 2.0, -0.0];
        assert_eq!(
            output_offset.input_levels(negative).map(f32::to_bits),
            negative.map(f32::to_bits)
        );
        assert_eq!(
            gamma.input_levels([-0.25, 2.0, 0.0])[0].to_bits(),
            0.0_f32.to_bits(),
            "a non-identity levels stage clamps negative t through max(t,0)"
        );
    }

    #[test]
    fn tone_weights_partition_softness_hard_step_and_overlap_are_bounded() {
        let defaults = grade_with(|_| {});
        assert_eq!(defaults.tone_weights(0.1), (1.0, 0.0, 0.0));
        assert_eq!(defaults.tone_weights(0.5), (0.0, 1.0, 0.0));
        weights_close(defaults.tone_weights(0.9), (0.0, 0.0, 1.0), 0.0);
        weights_close(
            defaults.tone_weights(64.0_f32 / 255.0),
            (0.5, 0.5, 0.0),
            2.0e-6,
        );

        let hard = grade_with(|p| {
            p.shadow_threshold = 128.0;
            p.shadow_softness = 0.0;
            p.highlight_threshold = 192.0;
            p.highlight_softness = 0.0;
        });
        let shadow_threshold = 128.0_f32 / 255.0;
        let highlight_threshold = 192.0_f32 / 255.0;
        assert_eq!(hard.tone_weights(shadow_threshold - 1.0e-5).0, 1.0);
        assert_eq!(hard.tone_weights(shadow_threshold).0, 0.0);
        assert_eq!(hard.tone_weights(highlight_threshold - 1.0e-5).2, 0.0);
        assert_eq!(hard.tone_weights(highlight_threshold).2, 1.0);

        // Overlapping ranges are legal: both side blocks act and midtone is
        // clamped to zero without renormalising shadow/highlight.
        let overlap = grade_with(|p| {
            p.shadow_threshold = 200.0;
            p.shadow_softness = 0.0;
            p.highlight_threshold = 100.0;
            p.highlight_softness = 0.0;
        });
        assert_eq!(overlap.tone_weights(0.1), (1.0, 0.0, 0.0));
        assert_eq!(overlap.tone_weights(0.5), (1.0, 0.0, 1.0));
        assert_eq!(overlap.tone_weights(0.9), (0.0, 0.0, 1.0));

        // Every sampled weight is finite and bounded, and midtone never goes
        // negative even where shadow + highlight exceed one.
        for coarse in 0..=255_u32 {
            let y = coarse as f32 / 255.0;
            for (grade, label) in [
                (&defaults, "default"),
                (&hard, "hard"),
                (&overlap, "overlap"),
            ] {
                let (ws, wm, wh) = grade.tone_weights(y);
                for weight in [ws, wm, wh] {
                    assert!(weight.is_finite(), "{label} y={y}");
                    assert!((0.0..=1.0).contains(&weight), "{label} y={y}: {weight}");
                }
            }
        }
    }

    #[test]
    fn wheel_hue_rotation_matches_standard_hsl_direction_and_preserves_chroma() {
        let red = [1.0_f32, 0.0, 0.0];
        let plus = grade_with(|p| p.master_hue_angle = 120.0);
        channels_close(plus.apply_rgb(red), [0.0, 1.0, 0.0], 2.0e-6);
        let minus = grade_with(|p| p.master_hue_angle = -120.0);
        channels_close(minus.apply_rgb(red), [0.0, 0.0, 1.0], 2.0e-6);
        let half = grade_with(|p| p.master_hue_angle = 180.0);
        channels_close(half.apply_rgb(red), [0.0, 1.0, 1.0], 2.0e-6);

        // Positive angle increases standard HSL hue: red 20deg + 90deg is 110deg,
        // with the original chroma 0.6 and lightness 0.5 preserved.
        let pixel = [0.8_f32, 0.4, 0.2];
        let (high, low) = crate::hsl_space::extremes(pixel);
        let chroma = high - low;
        let lightness = (high + low) / 2.0;
        let hue = crate::hsl_space::hue_turns(pixel, high, chroma);
        let turned = grade_with(|p| p.master_hue_angle = 90.0).apply_rgb(pixel);
        let expected =
            crate::hsl_space::from_hue_chroma_lightness(hue + 90.0 / 360.0, chroma, lightness);
        channels_close(turned, expected, 2.0e-5);
        let (turned_high, turned_low) = crate::hsl_space::extremes(turned);
        close(turned_high - turned_low, chroma, 2.0e-5);
        close((turned_high + turned_low) / 2.0, lightness, 2.0e-5);

        // Negative angles rotate the other way around the turn.
        let negative = grade_with(|p| p.master_hue_angle = -30.0).apply_rgb(red);
        channels_close(
            negative,
            crate::hsl_space::from_hue_chroma_lightness(1.0 - 30.0 / 360.0, 1.0, 0.5),
            2.0e-5,
        );

        // Achromatic pixels are skipped (no hue exists) and extended-range
        // chromatic pixels preserve their chroma and lightness too.
        let neutral = grade_with(|p| p.master_hue_angle = 120.0).apply_rgb([0.4, 0.4, 0.4]);
        channels_close(neutral, [0.4, 0.4, 0.4], 1.0e-7);
        let extended = [1.5_f32, 0.5, -0.5];
        let (high, low) = crate::hsl_space::extremes(extended);
        let chroma = high - low;
        let lightness = (high + low) / 2.0;
        let hue = crate::hsl_space::hue_turns(extended, high, chroma);
        let turned = plus.apply_rgb(extended);
        channels_close(
            turned,
            crate::hsl_space::from_hue_chroma_lightness(hue + 120.0 / 360.0, chroma, lightness),
            2.0e-5,
        );
        let (turned_high, turned_low) = crate::hsl_space::extremes(turned);
        close(turned_high - turned_low, chroma, 2.0e-5);
        close((turned_high + turned_low) / 2.0, lightness, 2.0e-5);
    }

    #[test]
    fn wheel_balance_axis_gain_magnitude_luma_and_zone_selection_are_written() {
        let l = WS.luminance_coefficients();
        let red_axis = expected_red_axis();
        let red = grade_with(|p| {
            p.master_balance_magnitude = 100.0;
            p.master_balance_angle = 0.0;
        });
        // y=0.5: default ranges put this in midtone, whose block is identity,
        // so the result is the master red-axis tint at clamp(0.5)*1*1.
        let out = red.apply_rgb([0.5; 3]);
        channels_close(
            out,
            [
                0.5 + 0.5 * red_axis[0],
                0.5 + 0.5 * red_axis[1],
                0.5 + 0.5 * red_axis[2],
            ],
            2.0e-5,
        );
        close(dot(out, l), 0.5, 2.0e-5);
        assert!(out[0] > out[1], "red axis peaks on red");
        close(out[1], out[2], 1.0e-6);

        // 120deg = green axis, 240deg = blue axis; each has zero luma and peaks
        // on its own primary.
        for (angle, dominant) in [(120.0_f32, 1_usize), (240.0, 2)] {
            let grade = grade_with(|p| {
                p.master_balance_magnitude = 100.0;
                p.master_balance_angle = angle;
            });
            let out = grade.apply_rgb([0.5; 3]);
            let delta = [out[0] - 0.5, out[1] - 0.5, out[2] - 0.5];
            assert!(delta[dominant] > 0.0);
            assert!(delta.iter().enumerate().all(|(i, d)| i == dominant || *d < 0.0));
            close(dot(out, l), 0.5, 2.0e-5);
            let peak = delta[dominant]
                .abs()
                .max(delta[0].abs())
                .max(delta[1].abs())
                .max(delta[2].abs());
            close(peak, 0.5, 2.0e-5);
        }

        // Magnitude and gain are linear multipliers: gain 25/50/100 gives
        // 0.5x/1x/2x, and magnitude 50 gives half of magnitude 100.
        let delta_for = |magnitude: f32, gain: f32| {
            let grade = grade_with(|p| {
                p.master_balance_magnitude = magnitude;
                p.master_balance_gain = gain;
                p.master_balance_angle = 0.0;
            });
            grade.apply_rgb([0.5; 3])[0] - 0.5
        };
        let full = delta_for(100.0, 50.0);
        close(full, 0.5, 2.0e-5);
        close(delta_for(100.0, 25.0), 0.5 * full, 2.0e-5);
        close(delta_for(100.0, 100.0), 2.0 * full, 2.0e-5);
        close(delta_for(50.0, 50.0), 0.5 * full, 2.0e-5);
        close(delta_for(100.0, 50.0), full, 0.0);

        // Delta follows clamp(luma,0,1): dark 0.1 is one eighth of bright 0.8;
        // over-bright 2 clamps to the same 1.0 luma as 1.0; negative luma is 0.
        let delta_on = |pixel: [f32; 3]| red.apply_rgb(pixel)[0] - pixel[0];
        close(delta_on([0.1; 3]), 0.1, 2.0e-5);
        close(delta_on([0.8; 3]), 0.8, 2.0e-5);
        close(delta_on([1.0; 3]), 1.0, 2.0e-5);
        close(delta_on([2.0; 3]), 1.0, 2.0e-5);
        close(delta_on([-0.2; 3]), 0.0, 1.0e-7);
        assert_eq!(
            red.apply_rgb([-0.2; 3]).map(f32::to_bits),
            [-0.2_f32; 3].map(f32::to_bits)
        );

        // Magnitude zero disables the tint even with a non-default gain/angle;
        // that grade is not the identity (so the builder emits an op) but the
        // pixels are unchanged.
        let magnitude_zero = grade_with(|p| {
            p.master_balance_magnitude = 0.0;
            p.master_balance_gain = 100.0;
            p.master_balance_angle = 90.0;
        });
        assert!(!magnitude_zero.is_identity());
        channels_close(magnitude_zero.apply_rgb([0.5, 0.5, 0.5]), [0.5; 3], 1.0e-7);
    }

    #[test]
    fn wheel_saturation_master_and_zone_weights_and_block_order_are_exact() {
        let pixel = [0.2_f32, 0.5, 0.8];
        let l = WS.luminance_coefficients();
        let luma = dot(pixel, l);
        let zero = grade_with(|p| p.master_saturation = 0.0);
        let gray = zero.apply_rgb(pixel);
        channels_close(gray, [luma; 3], 2.0e-5);
        close(dot(gray, l), luma, 2.0e-5);

        let double = grade_with(|p| p.master_saturation = 200.0);
        channels_close(
            double.apply_rgb(pixel),
            [
                luma + (pixel[0] - luma) * 2.0,
                luma + (pixel[1] - luma) * 2.0,
                luma + (pixel[2] - luma) * 2.0,
            ],
            2.0e-5,
        );

        // Default ranges place these three samples unambiguously in shadow,
        // midtone and highlight. A zone saturation row acts only in its zone;
        // the master row acts everywhere.
        let dark = [0.05_f32, 0.08, 0.1];
        let mid = [0.4_f32, 0.5, 0.6];
        let bright = [0.95_f32, 0.9, 0.85];
        let dark_y = dot(dark, l);
        let mid_y = dot(mid, l);
        let bright_y = dot(bright, l);
        close(defaults_weights(&grade_with(|_| {}), dark_y).0, 1.0, 1.0e-7);
        close(defaults_weights(&grade_with(|_| {}), mid_y).1, 1.0, 1.0e-7);
        close(
            defaults_weights(&grade_with(|_| {}), bright_y).2,
            1.0,
            1.0e-7,
        );

        let shadow_zero = grade_with(|p| p.shadow_saturation = 0.0);
        channels_close(shadow_zero.apply_rgb(dark), [dark_y; 3], 2.0e-5);
        assert_eq!(
            shadow_zero.apply_rgb(mid).map(f32::to_bits),
            mid.map(f32::to_bits)
        );
        assert_eq!(
            shadow_zero.apply_rgb(bright).map(f32::to_bits),
            bright.map(f32::to_bits)
        );
        let mid_zero = grade_with(|p| p.midtone_saturation = 0.0);
        assert_eq!(
            mid_zero.apply_rgb(dark).map(f32::to_bits),
            dark.map(f32::to_bits)
        );
        channels_close(mid_zero.apply_rgb(mid), [mid_y; 3], 2.0e-5);
        assert_eq!(
            mid_zero.apply_rgb(bright).map(f32::to_bits),
            bright.map(f32::to_bits)
        );
        let highlight_zero = grade_with(|p| p.highlight_saturation = 0.0);
        assert_eq!(
            highlight_zero.apply_rgb(dark).map(f32::to_bits),
            dark.map(f32::to_bits)
        );
        assert_eq!(
            highlight_zero.apply_rgb(mid).map(f32::to_bits),
            mid.map(f32::to_bits)
        );
        channels_close(highlight_zero.apply_rgb(bright), [bright_y; 3], 2.0e-5);
        let master_zero = grade_with(|p| p.master_saturation = 0.0);
        for sample in [dark, mid, bright] {
            let out = master_zero.apply_rgb(sample);
            let y = dot(sample, l);
            channels_close(out, [y; 3], 2.0e-5);
        }

        // Overlapping shadow/highlight ranges: ws=wh=1, wm=0. Shadow saturation
        // runs first (to gray at its luma), then the highlight red-axis tint is
        // added at that luma. Reversing the block order would leave gray, so
        // this pins the written shadow -> midtone -> highlight order.
        let order = grade_with(|p| {
            p.shadow_threshold = 200.0;
            p.shadow_softness = 0.0;
            p.highlight_threshold = 100.0;
            p.highlight_softness = 0.0;
            p.shadow_saturation = 0.0;
            p.highlight_balance_magnitude = 100.0;
            p.highlight_balance_gain = 50.0;
            p.highlight_balance_angle = 0.0;
        });
        let sample = [0.7_f32, 0.45, 0.35];
        let y = dot(sample, l);
        let (ws, wm, wh) = order.tone_weights(y);
        close(ws, 1.0, 1.0e-6);
        close(wm, 0.0, 1.0e-6);
        close(wh, 1.0, 1.0e-6);
        let axis = expected_red_axis();
        channels_close(
            order.apply_rgb(sample),
            [y + y * axis[0], y + y * axis[1], y + y * axis[2]],
            3.0e-5,
        );
        assert!(
            order.apply_rgb(sample)[0] > y + 0.1,
            "highlight tint is added after desaturation"
        );

        // Tone weights are computed after input levels: a dark pre-level sample
        // brightens into the midtone zone, so a shadow-only saturation row must
        // not desaturate it.
        let after_levels = grade_with(|p| {
            p.input_gray_level = 2.0;
            p.shadow_saturation = 0.0;
        });
        channels_close(
            after_levels.apply_rgb([0.04, 0.25, 0.64]),
            [0.2, 0.5, 0.8],
            2.0e-6,
        );
    }

    #[test]
    fn pipeline_runs_reference_before_levels_and_output_levels_without_clamp() {
        // Reference balance precedes input levels: black 0.2 then sqrt is
        // sqrt(x - 0.2), not sqrt(x) - 0.2.
        let ordered = grade_with(|p| {
            p.black_balance = [0.2; 3];
            p.input_gray_level = 2.0;
        });
        channels_close(ordered.apply_rgb([0.6; 3]), [0.4_f32.sqrt(); 3], 2.0e-6);
        let reversed = 0.6_f32.sqrt() - 0.2;
        assert!((ordered.apply_rgb([0.6; 3])[0] - reversed).abs() > 0.05);

        // Output levels are the final global affine transform with no upper or
        // lower clamp; black > white is allowed and simply reverses.
        let output = grade_with(|p| {
            p.output_black_level = 51.0; // 0.2
            p.output_white_level = 204.0; // 0.8
        });
        channels_close(output.apply_rgb([0.0, 0.5, 1.0]), [0.2, 0.5, 0.8], 2.0e-6);
        channels_close(output.apply_rgb([2.0, 3.0, 4.0]), [1.4, 2.0, 2.6], 2.0e-5);

        let reversed = grade_with(|p| {
            p.output_black_level = 204.0;
            p.output_white_level = 51.0;
        });
        channels_close(reversed.apply_rgb([0.0, 0.5, 1.0]), [0.8, 0.5, 0.2], 2.0e-6);
    }

    #[test]
    fn eligibility_alpha_and_nonfinite_pixels_are_bit_preserved_while_alpha_never_changes() {
        let grade = grade_with(|p| p.master_saturation = 0.0);
        let pixels = [
            [0.2_f32, 0.4, 0.8, 0.5],
            [0.9, 0.1, 0.2, 0.0],
            [0.9, 0.1, 0.2, -0.25],
            [f32::NAN, 0.4, 0.8, 1.0],
            [0.2, f32::INFINITY, 0.8, 1.0],
            [0.2, 0.4, f32::NEG_INFINITY, 1.0],
            [0.2, 0.4, 0.8, f32::NAN],
            [0.2, 0.4, 0.8, f32::INFINITY],
            [2.0, -1.0, 0.5, 1.0],
        ];
        let mut frame = pixels;
        grade.apply_frame(&mut frame);
        // Eligible finite pixel and eligible extended pixel are transformed;
        // alpha bits are never written.
        for index in [0_usize, 8] {
            assert_ne!(
                frame[index].map(f32::to_bits),
                pixels[index].map(f32::to_bits),
                "eligible pixel {index} must be processed"
            );
            assert_eq!(
                frame[index][3].to_bits(),
                pixels[index][3].to_bits(),
                "alpha must stay bit-identical at {index}"
            );
            assert!(frame[index][..3].iter().all(|channel| channel.is_finite()));
        }
        for index in 1..=7 {
            assert_eq!(
                frame[index].map(f32::to_bits),
                pixels[index].map(f32::to_bits),
                "ineligible pixel {index} must be bit-identical"
            );
        }
        close(
            frame[0][0],
            dot(
                [frame[0][0], frame[0][1], frame[0][2]],
                WS.luminance_coefficients(),
            ),
            2.0e-5,
        );
        // Hidden RGB under zero coverage is untouched, and a non-finite alpha
        // excludes an otherwise finite RGB sample.
        assert_eq!(frame[1][0].to_bits(), 0.9_f32.to_bits());
        assert_eq!(frame[6][0].to_bits(), 0.2_f32.to_bits());
    }

    #[test]
    fn controlled_pass_reports_extent_errors_and_checkpoint_cancellation() {
        let grade = grade_with(|p| p.master_saturation = 0.0);
        let pixels: Vec<[f32; 4]> = (0..5000)
            .map(|index| [0.1 + (index % 60) as f32 / 100.0, 0.2, 0.7, 0.75])
            .collect();
        let mut direct = pixels.clone();
        grade.apply_frame(&mut direct);

        let mut working = pixels.clone();
        let mut calls = 0_usize;
        apply_three_way_color_rgba_f32_controlled(&mut working, 50, 100, &grade, &mut || {
            calls += 1;
            Ok::<(), ()>(())
        })
        .expect("controlled pass");
        assert_eq!(working, direct, "controlled pass equals apply_frame");
        // Entry + two 4096-pixel chunks + final checkpoint.
        assert_eq!(calls, 4);

        // Cancellation at the first chunk leaves the caller buffer untouched.
        let mut working = pixels.clone();
        let mut calls = 0_usize;
        let error =
            apply_three_way_color_rgba_f32_controlled(&mut working, 50, 100, &grade, &mut || {
                calls += 1;
                if calls >= 2 {
                    Err("cancel")
                } else {
                    Ok(())
                }
            })
            .expect_err("second checkpoint cancels");
        assert_eq!(error, ThreeWayColorExecutionError::Checkpoint("cancel"));
        assert_eq!(calls, 2);
        assert_eq!(
            working, pixels,
            "cancellation before the first chunk changed nothing"
        );

        // Cancellation at the second chunk (third checkpoint) returns the error
        // with the first 4096-pixel prefix processed; callers own the private
        // working buffer and must not publish a partially processed frame.
        let mut working = pixels.clone();
        let mut calls = 0_usize;
        let error =
            apply_three_way_color_rgba_f32_controlled(&mut working, 50, 100, &grade, &mut || {
                calls += 1;
                if calls >= 3 {
                    Err("mid-frame cancel")
                } else {
                    Ok(())
                }
            })
            .expect_err("third checkpoint cancels mid-frame");
        assert_eq!(
            error,
            ThreeWayColorExecutionError::Checkpoint("mid-frame cancel")
        );
        assert_eq!(calls, 3);
        assert_eq!(&working[..4096], &direct[..4096]);
        assert_eq!(&working[4096..], &pixels[4096..]);

        // Undersized frame, zero extent and extent overflow are typed.
        let mut short = vec![[0.0_f32; 4]; 3];
        let before = short.clone();
        assert_eq!(
            apply_three_way_color_rgba_f32_controlled(
                &mut short,
                2,
                2,
                &grade,
                &mut || Ok::<(), ()>(()),
            ),
            Err(ThreeWayColorExecutionError::FrameTooSmall { expected: 4, actual: 3 })
        );
        assert_eq!(short, before);
        let mut empty: Vec<[f32; 4]> = Vec::new();
        assert_eq!(
            apply_three_way_color_rgba_f32_controlled(
                &mut empty,
                0,
                7,
                &grade,
                &mut || Ok::<(), ()>(()),
            ),
            Ok(())
        );
        assert_eq!(
            apply_three_way_color_rgba_f32_controlled(
                &mut empty,
                usize::MAX,
                2,
                &grade,
                &mut || Ok::<(), ()>(()),
            ),
            Err(ThreeWayColorExecutionError::ExtentOverflow)
        );

        // Pixels beyond width*height are neither read nor written.
        let mut extra = vec![[0.2_f32, 0.4, 0.8, 0.5]; 5];
        let tail = [0.33_f32, 0.44, 0.55, 0.66];
        extra[4] = tail;
        apply_three_way_color_rgba_f32_controlled(&mut extra, 2, 2, &grade, &mut || {
            Ok::<(), ()>(())
        })
        .expect("four-pixel prefix");
        assert_eq!(extra[4], tail);
        assert_ne!(extra[0], [0.2_f32, 0.4, 0.8, 0.5]);
    }

    #[test]
    fn validation_rejects_nonfinite_out_of_range_and_non_neutral_stage_b() {
        for (parameter, mutate) in [
            (
                "black_balance",
                (|p: &mut ThreeWayColorParameters| p.black_balance[0] = 1.01)
                    as fn(&mut ThreeWayColorParameters),
            ),
            ("gray_balance", |p| p.gray_balance[2] = -0.01),
            ("white_balance", |p| p.white_balance[1] = 1.5),
            ("shadow_threshold", |p| p.shadow_threshold = 255.01),
            ("shadow_softness", |p| p.shadow_softness = -0.01),
            ("highlight_threshold", |p| p.highlight_threshold = 253.01),
            ("highlight_softness", |p| p.highlight_softness = 255.01),
            ("master_hue_angle", |p| p.master_hue_angle = 180.01),
            ("master_balance_magnitude", |p| {
                p.master_balance_magnitude = 100.01
            }),
            ("master_balance_gain", |p| p.master_balance_gain = 0.99),
            ("master_balance_angle", |p| p.master_balance_angle = 360.01),
            ("master_saturation", |p| p.master_saturation = 200.01),
            ("input_black_level", |p| p.input_black_level = 253.01),
            ("input_black_picker", |p| p.input_black_picker[0] = 1.01),
            ("input_gray_level", |p| p.input_gray_level = 9.9701),
            ("input_gray_picker", |p| p.input_gray_picker[1] = -0.01),
            ("input_white_level", |p| p.input_white_level = 1.99),
            ("input_white_picker", |p| p.input_white_picker[2] = 1.01),
            ("output_black_level", |p| p.output_black_level = 253.01),
            ("output_white_level", |p| p.output_white_level = 255.01),
            ("shadow_hue_angle", |p| p.shadow_hue_angle = -180.01),
            ("shadow_balance_magnitude", |p| {
                p.shadow_balance_magnitude = 100.01
            }),
            ("shadow_balance_gain", |p| p.shadow_balance_gain = 100.01),
            ("shadow_balance_angle", |p| p.shadow_balance_angle = -0.01),
            ("shadow_saturation", |p| p.shadow_saturation = 200.01),
            ("midtone_hue_angle", |p| p.midtone_hue_angle = 180.01),
            ("midtone_balance_magnitude", |p| {
                p.midtone_balance_magnitude = 100.01
            }),
            ("midtone_balance_gain", |p| p.midtone_balance_gain = 0.5),
            ("midtone_balance_angle", |p| {
                p.midtone_balance_angle = 360.01
            }),
            ("midtone_saturation", |p| p.midtone_saturation = 200.01),
            ("highlight_hue_angle", |p| p.highlight_hue_angle = -180.01),
            ("highlight_balance_magnitude", |p| {
                p.highlight_balance_magnitude = 100.01
            }),
            ("highlight_balance_gain", |p| {
                p.highlight_balance_gain = 100.01
            }),
            ("highlight_balance_angle", |p| {
                p.highlight_balance_angle = 360.01
            }),
            ("highlight_saturation", |p| p.highlight_saturation = -0.01),
        ] {
            expect_out_of_range(parameter, mutate);
        }
        for (parameter, mutate) in [
            (
                "black_balance",
                (|p: &mut ThreeWayColorParameters| p.black_balance[1] = f32::NAN)
                    as fn(&mut ThreeWayColorParameters),
            ),
            ("gray_balance", |p| p.gray_balance[0] = f32::INFINITY),
            ("master_hue_angle", |p| p.master_hue_angle = f32::NAN),
            ("input_gray_level", |p| {
                p.input_gray_level = f32::NEG_INFINITY
            }),
            ("highlight_saturation", |p| {
                p.highlight_saturation = f32::INFINITY
            }),
        ] {
            expect_non_finite(parameter, mutate);
        }

        // Inclusive endpoints accepted by the compiler (the schema's f32
        // projection keeps 9.97 inside its declared f64 maximum).
        let mut boundaries = default_parameters();
        boundaries.black_balance = [1.0; 3];
        boundaries.gray_balance = [0.0, 1.0, 0.5];
        boundaries.white_balance = [0.0, 0.5, 1.0];
        boundaries.shadow_threshold = 255.0;
        boundaries.shadow_softness = 255.0;
        boundaries.highlight_threshold = 253.0;
        boundaries.highlight_softness = 255.0;
        boundaries.master_hue_angle = -180.0;
        boundaries.master_balance_magnitude = 100.0;
        boundaries.master_balance_gain = 100.0;
        boundaries.master_balance_angle = 360.0;
        boundaries.master_saturation = 200.0;
        boundaries.input_black_level = 253.0;
        boundaries.input_black_picker = [1.0, 0.0, 0.5];
        boundaries.input_gray_level = 9.97;
        boundaries.input_gray_picker = [0.0, 1.0, 0.5];
        boundaries.input_white_level = 2.0;
        boundaries.input_white_picker = [0.0, 1.0, 0.5];
        boundaries.output_black_level = 253.0;
        boundaries.output_white_level = 2.0;
        boundaries.shadow_hue_angle = 180.0;
        boundaries.shadow_balance_magnitude = 100.0;
        boundaries.shadow_balance_gain = 1.0;
        boundaries.shadow_balance_angle = 0.0;
        boundaries.shadow_saturation = 200.0;
        boundaries.midtone_hue_angle = -180.0;
        boundaries.midtone_balance_magnitude = 100.0;
        boundaries.midtone_balance_gain = 100.0;
        boundaries.midtone_balance_angle = 360.0;
        boundaries.midtone_saturation = 200.0;
        boundaries.highlight_hue_angle = 180.0;
        boundaries.highlight_balance_magnitude = 100.0;
        boundaries.highlight_balance_gain = 1.0;
        boundaries.highlight_balance_angle = 360.0;
        boundaries.highlight_saturation = 200.0;
        let boundary_grade =
            ThreeWayColorGrade::new(boundaries, WS).expect("inclusive endpoints compile");
        assert!(!boundary_grade.is_identity());

        // Stage B values are neutral-only placeholders in Stage A.
        expect_stage_b("soften", |p| p.soften = 1.0);
        expect_stage_b("invert", |p| p.invert = ThreeWayColorInvert::InvertMask);
        expect_stage_b("hue_start_threshold", |p| p.hue_start_threshold = 10.0);
        expect_stage_b("edge_thinning", |p| p.edge_thinning = -1.0);
        expect_stage_b("luminance_end_softness", |p| p.luminance_end_softness = 5.0);
    }

    fn expect_stage_b(label: &str, mutate: impl FnOnce(&mut ThreeWayColorParameters)) {
        let mut parameters = default_parameters();
        mutate(&mut parameters);
        match ThreeWayColorGrade::new(parameters, WS) {
            Err(ThreeWayColorError::StageBUnsupported { parameter }) => {
                assert!(
                    parameter.contains(label) || parameter.contains("Stage B"),
                    "Stage B diagnostic for {label}: {parameter}"
                );
            }
            other => panic!("expected StageBUnsupported for {label}, got {other:?}"),
        }
    }

    #[test]
    fn negative_zero_is_canonicalised_in_parameters_hash_and_fingerprint() {
        let mut parameters = default_parameters();
        parameters.black_balance[0] = -0.0;
        parameters.master_hue_angle = -0.0;
        parameters.master_balance_angle = -0.0;
        parameters.input_black_level = -0.0;
        parameters.input_black_picker[0] = -0.0;
        parameters.input_white_picker[2] = 1.0;
        parameters.output_black_level = -0.0;
        parameters.shadow_hue_angle = -0.0;
        parameters.midtone_balance_angle = -0.0;
        parameters.highlight_balance_magnitude = 0.0;
        let grade = ThreeWayColorGrade::new(parameters, WS).expect("negative zero compiles");
        let stored = grade.parameters();
        assert_eq!(stored.black_balance[0].to_bits(), 0.0_f32.to_bits());
        assert_eq!(stored.master_hue_angle.to_bits(), 0.0_f32.to_bits());
        assert_eq!(stored.master_balance_angle.to_bits(), 0.0_f32.to_bits());
        assert_eq!(stored.input_black_picker[0].to_bits(), 0.0_f32.to_bits());
        assert_eq!(stored.output_black_level.to_bits(), 0.0_f32.to_bits());
        let default = grade_with(|_| {});
        assert_eq!(hash_bytes(&grade), hash_bytes(&default));
        assert_eq!(grade.semantic_fingerprint(), default.semantic_fingerprint());
        assert!(grade.is_identity());
    }

    #[test]
    fn hash_state_and_fingerprint_cover_all_35_controls_working_space_and_inert_fields() {
        let base = grade_with(|_| {});
        let base_hash = hash_bytes(&base);
        let base_fingerprint = base.semantic_fingerprint();
        assert_ne!(base_fingerprint, [0_u8; 32]);
        assert_eq!(base.semantic_fingerprint(), base_fingerprint);

        let mutations: [ControlMutation; 35] = [
            ("black_balance", |p| p.black_balance = [0.1, 0.05, 0.02]),
            ("gray_balance", |p| p.gray_balance = [0.3, 0.35, 0.4]),
            ("white_balance", |p| p.white_balance = [0.95, 0.9, 0.85]),
            ("shadow_threshold", |p| p.shadow_threshold = 80.0),
            ("shadow_softness", |p| p.shadow_softness = 20.0),
            ("highlight_threshold", |p| p.highlight_threshold = 180.0),
            ("highlight_softness", |p| p.highlight_softness = 20.0),
            ("master_hue_angle", |p| p.master_hue_angle = 30.0),
            ("master_balance_magnitude", |p| {
                p.master_balance_magnitude = 25.0
            }),
            ("master_balance_gain", |p| p.master_balance_gain = 60.0),
            ("master_balance_angle", |p| p.master_balance_angle = 90.0),
            ("master_saturation", |p| p.master_saturation = 120.0),
            ("input_black_level", |p| p.input_black_level = 10.0),
            ("input_black_picker", |p| {
                p.input_black_picker = [0.05, 0.02, 0.01]
            }),
            ("input_gray_level", |p| p.input_gray_level = 1.5),
            ("input_gray_picker", |p| {
                p.input_gray_picker = [0.4, 0.45, 0.47]
            }),
            ("input_white_level", |p| p.input_white_level = 230.0),
            ("input_white_picker", |p| {
                p.input_white_picker = [0.95, 0.9, 0.85]
            }),
            ("output_black_level", |p| p.output_black_level = 10.0),
            ("output_white_level", |p| p.output_white_level = 240.0),
            ("shadow_hue_angle", |p| p.shadow_hue_angle = 30.0),
            ("shadow_balance_magnitude", |p| {
                p.shadow_balance_magnitude = 25.0
            }),
            ("shadow_balance_gain", |p| p.shadow_balance_gain = 60.0),
            ("shadow_balance_angle", |p| p.shadow_balance_angle = 90.0),
            ("shadow_saturation", |p| p.shadow_saturation = 120.0),
            ("midtone_hue_angle", |p| p.midtone_hue_angle = 30.0),
            ("midtone_balance_magnitude", |p| {
                p.midtone_balance_magnitude = 25.0
            }),
            ("midtone_balance_gain", |p| p.midtone_balance_gain = 60.0),
            ("midtone_balance_angle", |p| p.midtone_balance_angle = 90.0),
            ("midtone_saturation", |p| p.midtone_saturation = 120.0),
            ("highlight_hue_angle", |p| p.highlight_hue_angle = 30.0),
            ("highlight_balance_magnitude", |p| {
                p.highlight_balance_magnitude = 25.0
            }),
            ("highlight_balance_gain", |p| {
                p.highlight_balance_gain = 60.0
            }),
            ("highlight_balance_angle", |p| {
                p.highlight_balance_angle = 90.0
            }),
            ("highlight_saturation", |p| p.highlight_saturation = 120.0),
        ];
        assert_eq!(
            mutations.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            THREE_WAY_COLOR_STAGE_A_PARAMETER_IDS
        );
        let mut observed = vec![base_fingerprint];
        for (name, mutate) in mutations {
            let grade = grade_with(mutate);
            assert_ne!(
                hash_bytes(&grade),
                base_hash,
                "{name} must change hash_state bits"
            );
            let fingerprint = grade.semantic_fingerprint();
            assert_ne!(
                fingerprint, base_fingerprint,
                "{name} must change fingerprint"
            );
            assert!(
                !observed.contains(&fingerprint),
                "{name} fingerprint must be distinct"
            );
            observed.push(fingerprint);
        }

        // Working-space luminance coefficients are part of the hash/fingerprint.
        let same_grade_other_space = ThreeWayColorGrade::new(
            ThreeWayColorParameters::default(),
            WorkingColorSpace::LinearRec2020,
        )
        .expect("other working space");
        assert_ne!(hash_bytes(&same_grade_other_space), base_hash);
        assert_ne!(
            same_grade_other_space.semantic_fingerprint(),
            base_fingerprint
        );
        assert_eq!(
            same_grade_other_space.luminance_coefficients(),
            WorkingColorSpace::LinearRec2020.luminance_coefficients()
        );

        // Thresholds alone are inert for identity/output yet still hashed.
        let thresholds_only = grade_with(|p| {
            p.shadow_threshold = 80.0;
            p.shadow_softness = 20.0;
            p.highlight_threshold = 180.0;
            p.highlight_softness = 20.0;
        });
        assert!(thresholds_only.is_identity());
        assert_ne!(hash_bytes(&thresholds_only), base_hash);
        assert_eq!(
            thresholds_only.apply_pixel([0.2, 0.4, 0.8, 1.0]),
            [0.2, 0.4, 0.8, 1.0]
        );

        // A non-default balance gain/angle at magnitude zero is not elided
        // (is_identity is false) and is hashed, even though the block is
        // visually inert for ordinary finite pixels.
        for grade in [
            grade_with(|p| p.master_balance_gain = 60.0),
            grade_with(|p| p.master_balance_angle = 90.0),
        ] {
            assert!(!grade.is_identity());
            assert_ne!(hash_bytes(&grade), base_hash);
        }
        // Stage B neutral defaults are constant and non-neutral values cannot
        // reach a grade at all (validation rejects them above).
    }

    fn defaults_weights(grade: &ThreeWayColorGrade, y: f32) -> (f32, f32, f32) {
        grade.tone_weights(y)
    }
}
