//! COL-01 Lumetri Color Stage A+B (`builtin.lumetri_color`): clean-room CPU
//! Float32 Basic Correction + HDR + Creative kernel.
//!
//! This is a new built-in effect, not a third dialect of
//! `builtin.basic_correction`, `builtin.color_wheel`, `builtin.white_balance`,
//! `builtin.vignette` or any other existing builtin. Those definitions keep
//! their own schemas, ops, pixels and hash tags unchanged. This module owns the
//! new `builtin.lumetri_color` key and the new `EffectRenderOp::LumetriColor`
//! operation (hash/shape tag `204`, next free `205`).
//!
//! # Workbook scope (Stage A+B)
//!
//! The workbook lists 50 rows for Adobe's Lumetri Color panel. This stage
//! implements **20 of those 50 rows** in exact workbook order: the thirteen
//! Stage A Basic Correction rows under `基本校正` (Basic Correction) followed
//! by the seven Stage B Creative rows under `创意` (Creative):
//!
//! | # | key | type | default | hard range | step | unit |
//! |---:|---|---|---:|---|---:|---|
//! | 1 | `high_dynamic_range` | Bool | `false` | — | — | — |
//! | 3 | `basic_hdr_white` | Float | `100` | `100..=1000` | `1` | Nits |
//! | 5 | `white_balance` | Color | `192/255,192/255,192/255,a=1` | RGB/A `0..=1` | — | — |
//! | 6 | `temperature` | Float | `0` | `-300..=300` | `0.1` | — |
//! | 7 | `tint` | Float | `0` | `-300..=300` | `0.1` | — |
//! | 8 | `basic_saturation` | Float | `100` | `0..=300` | `0.1` | Percent |
//! | 9 | `exposure` | Float | `0` | `-7..=7` | `0.01` | Stops |
//! | 10 | `contrast` | Float | `0` | `-150..=150` | `0.1` | — |
//! | 11 | `highlights` | Float | `0` | `-150..=150` | `0.1` | — |
//! | 12 | `shadows` | Float | `0` | `-150..=150` | `0.1` | — |
//! | 13 | `whites` | Float | `0` | `-150..=150` | `0.1` | — |
//! | 14 | `blacks` | Float | `0` | `-150..=150` | `0.1` | — |
//! | 15 | `hdr_specular` | Float | `0` | `-150..=150` | `0.1` | — |
//! | 16 | `look` | Enum | `none` | 8 clean-room profiles | — | — |
//! | 18 | `look_intensity` | Float | `100` | `0..=200` | `0.1` | Percent |
//! | 19 | `faded_film` | Float | `0` | `0..=150` | `0.1` | — |
//! | 20 | `creative_sharpen` | Float | `0` | `-100..=100` | `0.1` | — |
//! | 21 | `vibrance` | Float | `0` | `-100..=100` | `0.1` | — |
//! | 22 | `creative_saturation` | Float | `100` | `0..=300` | `0.1` | Percent |
//! | 23 | `tint_balance` | Float | `0` | `-150..=150` | `0.1` | — |
//!
//! The Bool and the Enum are non-animatable; all seventeen Floats and the
//! single Color row are animatable. The workbook has no Brightness row: row 10
//! is the single `contrast` control, with "Light" only a group caption. The
//! Look menu is the Mondrian clean-room eight-profile set (`none`, `warm_film`,
//! `cool_film`, `faded_matte`, `high_contrast`, `bleach_bypass`, `monochrome`,
//! `teal_orange`), not the host's 1..69 Adobe Look directory.
//!
//! The other workbook rows are deliberately **not** represented by schema,
//! placeholder or inert keys. Stage C (HSL Secondary + Vignette, 16 rows)
//! remains a future stage; the 14 excluded rows (Input LUT, Auto Tone
//! intensity, Look colour space, HDR Range, five curve selectors, Face
//! Detection, Wheels HDR White, SpeedGrade custom layer, Legacy Tone And
//! Saturation, Auto Color Active) stay excluded and never enter this effect's
//! schema. The honest ceiling is therefore **36/50** once all three stages
//! land; Stage A+B delivers **20/50 effective controls**. It is a P1 partial
//! implementation and does not claim 50/50.
//!
//! # Clean-room contract
//!
//! Adobe does not publish Lumetri's algebra. Every formula below is a Mondrian
//! product contract (`[I]`), not an Adobe/Premiere/After Effects/Resolve
//! pixel-parity claim. HDR here is a simplified scalar luminance domain on
//! working-space RGB; it is not PQ/HLG, display management, camera log decode
//! or host HDR mode equivalence. The eight Look profiles are original Mondrian
//! constants, not Adobe stock Looks or LUTs. There is no LUT, curve, colour
//! wheel, qualifier, vignette, temporal read or frame analysis in this stage.
//!
//! ## Shared rules
//!
//! - Input/output pixels are straight-alpha RGBA f32 in the linear working
//!   space; alpha is never written. A pixel is eligible iff `alpha > 0` and all
//!   four channels are finite. Every other pixel is returned bit-for-bit
//!   unchanged. If any intermediate stage result is non-finite, the original
//!   input pixel is returned bit-for-bit (no half-processed value is
//!   published). Outputs are never implicitly clamped, so extended and
//!   negative values pass through according to the formulas.
//! - `L = working_color_space.luminance_coefficients()` and `Y = dot(x, L)`.
//!   `L` participates in the grade hash. `smoothstep` has the same semantics as
//!   `hsl_space::smoothstep`; `exp2(v)` is `2.0_f32.powf(v)`.
//! - Negative zero is canonicalised to `+0.0` for every Float and Color
//!   channel before validation, hashing and comparison. Authored values are
//!   never clamped, defaulted or back-filled: missing, extra, duplicate,
//!   wrong-type, non-finite or out-of-range state fails closed naming the
//!   parameter.
//! - Stage B spatial sharpen uses the in-bounds 3x3 window (no repeat edge) in
//!   fixed row-major order and only aggregates eligible neighbours (centre
//!   included). A neighbour whose earlier intermediate is non-finite
//!   contributes its original RGB (the bit-exact fallback it would publish);
//!   if the centre's earlier intermediate is non-finite the centre returns its
//!   original. No non-finite intermediate ever enters a mean.
//!
//! ## Pipeline (fixed order)
//!
//! 1. **White balance reference**: with `G0 = 192/255`, if any reference RGB
//!    channel differs from `G0`, each channel is multiplied by
//!    `clamp(G0 / max(c, 1/255), 0.25, 4.0)`. The stored Color alpha is
//!    validated but ignored by pixels and hash. Default `G0` is exact identity.
//! 2. **Temperature / tint**: for `u = temperature/300`, `v = tint/300`,
//!    `r *= exp2(0.5u + 0.25v)`, `g *= exp2(-0.5v)`,
//!    `b *= exp2(-0.5u + 0.25v)`. Positive temperature is warm, positive tint
//!    is magenta.
//! 3. **Exposure**: `x *= exp2(exposure)` (stops).
//! 4. **Basic tone (HDR core)**: let `Y = dot(x, L)`. If `Y <= 0`, skip tone.
//!    Otherwise `z = high_dynamic_range ? Y*100/basic_hdr_white : clamp(Y,0,1)`,
//!    `t = z/(z+0.18)`, and
//!    `delta = (contrast/150)*(2t-1)`
//!    `+ (shadows/150)*(1-smoothstep(0,0.5,t))`
//!    `+ (highlights/150)*smoothstep(0.5,1,t)`
//!    `+ (blacks/150)*(1-smoothstep(0,0.25,t))`
//!    `+ (whites/150)*smoothstep(0.75,1,t)`.
//!    In HDR mode only, `delta += (hdr_specular/150)*smoothstep(1,2,z)`.
//!    Multiply every RGB channel by `exp2(delta)`, preserving ratios/hue.
//!    HDR off ignores `basic_hdr_white` and `hdr_specular`; turning HDR on with
//!    white `100` and specular `0` with neutral tone controls is still the
//!    identity. `hdr_specular` is inert while HDR is off.
//! 5. **Basic saturation**: when `basic_saturation != 100`,
//!    `Y = dot(x, L); x = Y + (x-Y)*(basic_saturation/100)`. A saturation of
//!    `0` produces working-space luminance gray; `100` is exact skip; `300` is
//!    a 3x chroma scale.
//! 6. **Look** (Stage B): when `look != none` and `look_intensity != 0`, grade
//!    a copy through the selected clean-room profile's authored constants in
//!    this order: temperature/tint gains, exposure, SDR contrast tone gain
//!    (`t = Y/(Y+0.18)` when `Y > 0`), faded film, vibrance + saturation, tint
//!    balance. Mix `x = x + k*(graded - x)` with `k = look_intensity/100`
//!    (`0` identity, `100` full, `200` linear two-times extrapolation, never
//!    clamped). `look == none` or `k == 0` is an exact skip. See the profile
//!    table in [`LumetriColorLook::profile`].
//! 7. **Faded film**: when `faded_film != 0`, `f = faded_film/150`,
//!    `a = 0.40f`, `b = 0.12f`; `x = x*(1-a) + b`; then `Y = dot(x,L)` and
//!    `x = Y + (x-Y)*(1 - 0.25f)`. At `150`, black lifts to `0.12` and white
//!    is compressed to `0.72`; default `0` is an exact skip.
//! 8. **Creative sharpen** (spatial): when `creative_sharpen != 0`,
//!    `k = creative_sharpen/100`; `mean` is the equal-weight mean of the
//!    in-bounds eligible 3x3 window values after step 7, and
//!    `x = x + k*(x - mean)`. Positive values sharpen, negative values soften;
//!    radius is fixed at 1 px. A 1x1 frame has `mean == x` (identity).
//! 9. **Vibrance + creative saturation**: when `vibrance != 0` or
//!    `creative_saturation != 100`, with
//!    `hsv_sat(x) = ((max-min)/max(max,1e-6)).clamp(0,1)`,
//!    `w = (1-hsv_sat(x))^2`, `mult = (1 + (vibrance/100)*w) *
//!    (creative_saturation/100)`, `Y = dot(x,L)` and
//!    `x = Y + (x-Y)*mult`. Defaults are an exact skip; saturation `0` makes
//!    working-space luminance gray, `100` is neutral and `300` is 3x chroma.
//! 10. **Tint balance**: when `tint_balance != 0`, `u = tint_balance/150`,
//!     `r *= exp2(0.25u)`, `b *= exp2(0.25u)`, `g *= exp2(-0.5u)`. Positive is
//!     magenta, negative is green; default `0` is an exact skip.
//!
//! `is_identity()` is true exactly when all effective controls are neutral:
//! default reference RGB (`G0`) with temperature/tint `0`, exposure `0`,
//! basic saturation `100`, all five tone controls `0`, and either HDR off or
//! `hdr_specular == 0`; and Stage B is neutral when `(look == none ||
//! look_intensity == 0)`, `faded_film == 0`, `creative_sharpen == 0`,
//! `vibrance == 0`, `creative_saturation == 100` and `tint_balance == 0`. The
//! HDR switch and `basic_hdr_white` alone (with neutral tone controls and
//! specular `0`), `look none` with any intensity, and a non-none `look` with
//! intensity `0` are inert, so changing them alone neither emits an operation
//! nor changes pixels.
//!
//! # Operation properties
//!
//! CPU Float32 only, deterministic, stateless, `CURRENT_FRAME`, FullFrame,
//! `GeneralDag`, hash/shape tag `204`, cost `12`, reserved upper bound of two
//! RGBA-f32 scratch frames. The Stage A and Stage B point-only paths allocate
//! no scratch; the Stage B spatial sharpen path allocates one RGBA-f32
//! equivalent (four f32 planes: pre-sharpen RGB plus a 0/1/-1 eligibility and
//! success flag), within the declared two-frame ceiling. There is no GPU point
//! kind, WGSL kernel or separate spatial pass: GPU lowering reaches the typed
//! `UnsupportedOperation { op: "lumetri_color" }` refusal and RGBA8 execution
//! fails with `requires_float32`.

use std::collections::HashSet;
use std::fmt;
use std::hash::{Hash, Hasher};

use mondrian_core::{PropertyValue, TimelineTime, WorkingColorSpace};
use sha2::{Digest, Sha256};

use crate::{EffectNode, EffectType};

/// The thirteen Stage A workbook controls in schema, workbook and hash order.
pub const LUMETRI_COLOR_STAGE_A_PARAMETER_IDS: [&str; 13] = [
    "high_dynamic_range",
    "basic_hdr_white",
    "white_balance",
    "temperature",
    "tint",
    "basic_saturation",
    "exposure",
    "contrast",
    "highlights",
    "shadows",
    "whites",
    "blacks",
    "hdr_specular",
];

/// The seven Stage B Creative workbook controls in schema, workbook and hash
/// order.
pub const LUMETRI_COLOR_STAGE_B_PARAMETER_IDS: [&str; 7] = [
    "look",
    "look_intensity",
    "faded_film",
    "creative_sharpen",
    "vibrance",
    "creative_saturation",
    "tint_balance",
];

/// The sixteen future Stage C HSL Secondary + Vignette controls in workbook
/// order. They are intentionally **not** part of the current schema, reader or
/// hash; the constant documents the honest remaining stage and its order.
pub const LUMETRI_COLOR_STAGE_C_PARAMETER_IDS: [&str; 16] = [
    "hsl_set_color",
    "hsl_add_color",
    "hsl_remove_color",
    "hsl_show_mask",
    "hsl_invert_mask",
    "hsl_denoise",
    "hsl_blur",
    "hsl_correction_temperature",
    "hsl_correction_tint",
    "hsl_correction_contrast",
    "hsl_correction_sharpen",
    "hsl_correction_saturation",
    "vignette_amount",
    "vignette_midpoint",
    "vignette_roundness",
    "vignette_feather",
];

/// The currently implemented parameter set: Stage A followed by Stage B.
pub const LUMETRI_COLOR_PARAMETER_IDS: [&str; 20] = [
    "high_dynamic_range",
    "basic_hdr_white",
    "white_balance",
    "temperature",
    "tint",
    "basic_saturation",
    "exposure",
    "contrast",
    "highlights",
    "shadows",
    "whites",
    "blacks",
    "hdr_specular",
    "look",
    "look_intensity",
    "faded_film",
    "creative_sharpen",
    "vibrance",
    "creative_saturation",
    "tint_balance",
];

/// The Stage A parameter group literal.
pub const LUMETRI_COLOR_GROUP_BASIC: &str = "基本校正";
/// The Stage B parameter group literal.
pub const LUMETRI_COLOR_GROUP_CREATIVE: &str = "创意";

/// The eight clean-room Look option keys in menu and hash order.
pub const LUMETRI_COLOR_LOOK_KEYS: [&str; 8] = [
    "none",
    "warm_film",
    "cool_film",
    "faded_matte",
    "high_contrast",
    "bleach_bypass",
    "monochrome",
    "teal_orange",
];

/// `192/255`: the default reference gray and the white-balance neutral sample.
pub const LUMETRI_COLOR_DEFAULT_GRAY: f32 = 192.0 / 255.0;
/// The tone-contrast pivot (`18%` scene gray).
pub const LUMETRI_COLOR_PIVOT: f32 = 0.18;
/// Default HDR white point in nits (workbook row 3).
pub const LUMETRI_COLOR_DEFAULT_HDR_WHITE: f32 = 100.0;
/// Inclusive lower bound of the HDR white point.
pub const LUMETRI_COLOR_MIN_HDR_WHITE: f32 = 100.0;
/// Inclusive upper bound of the HDR white point.
pub const LUMETRI_COLOR_MAX_HDR_WHITE: f32 = 1000.0;
/// Inclusive lower bound of temperature and tint.
pub const LUMETRI_COLOR_MIN_TEMPERATURE: f32 = -300.0;
/// Inclusive upper bound of temperature and tint.
pub const LUMETRI_COLOR_MAX_TEMPERATURE: f32 = 300.0;
/// Workbook default basic saturation (`100` = neutral).
pub const LUMETRI_COLOR_DEFAULT_SATURATION: f32 = 100.0;
/// Inclusive lower bound of basic saturation.
pub const LUMETRI_COLOR_MIN_SATURATION: f32 = 0.0;
/// Inclusive upper bound of basic saturation.
pub const LUMETRI_COLOR_MAX_SATURATION: f32 = 300.0;
/// Inclusive lower bound of exposure (stops).
pub const LUMETRI_COLOR_MIN_EXPOSURE: f32 = -7.0;
/// Inclusive upper bound of exposure (stops).
pub const LUMETRI_COLOR_MAX_EXPOSURE: f32 = 7.0;
/// Inclusive lower bound of contrast, highlights, shadows, whites, blacks and
/// HDR specular.
pub const LUMETRI_COLOR_MIN_TONE: f32 = -150.0;
/// Inclusive upper bound of contrast, highlights, shadows, whites, blacks and
/// HDR specular.
pub const LUMETRI_COLOR_MAX_TONE: f32 = 150.0;
/// Workbook default Look intensity (`100` = full look).
pub const LUMETRI_COLOR_DEFAULT_LOOK_INTENSITY: f32 = 100.0;
/// Inclusive lower bound of Look intensity.
pub const LUMETRI_COLOR_MIN_LOOK_INTENSITY: f32 = 0.0;
/// Inclusive upper bound of Look intensity.
pub const LUMETRI_COLOR_MAX_LOOK_INTENSITY: f32 = 200.0;
/// Inclusive lower bound of faded film.
pub const LUMETRI_COLOR_MIN_FADED_FILM: f32 = 0.0;
/// Inclusive upper bound of faded film.
pub const LUMETRI_COLOR_MAX_FADED_FILM: f32 = 150.0;
/// Inclusive lower bound of creative sharpen.
pub const LUMETRI_COLOR_MIN_CREATIVE_SHARPEN: f32 = -100.0;
/// Inclusive upper bound of creative sharpen.
pub const LUMETRI_COLOR_MAX_CREATIVE_SHARPEN: f32 = 100.0;
/// Inclusive lower bound of vibrance.
pub const LUMETRI_COLOR_MIN_VIBRANCE: f32 = -100.0;
/// Inclusive upper bound of vibrance.
pub const LUMETRI_COLOR_MAX_VIBRANCE: f32 = 100.0;
/// Workbook default creative saturation (`100` = neutral).
pub const LUMETRI_COLOR_DEFAULT_CREATIVE_SATURATION: f32 = 100.0;
/// Inclusive lower bound of creative saturation.
pub const LUMETRI_COLOR_MIN_CREATIVE_SATURATION: f32 = 0.0;
/// Inclusive upper bound of creative saturation.
pub const LUMETRI_COLOR_MAX_CREATIVE_SATURATION: f32 = 300.0;
/// Inclusive lower bound of tint balance.
pub const LUMETRI_COLOR_MIN_TINT_BALANCE: f32 = -150.0;
/// Inclusive upper bound of tint balance.
pub const LUMETRI_COLOR_MAX_TINT_BALANCE: f32 = 150.0;

/// Fixed incremental scalar cost of the multi-stage grade.
pub const LUMETRI_COLOR_ESTIMATED_COST: u32 = 12;
/// Reserved upper bound of frame-sized scratch owned by the operation. The
/// point-only paths allocate none; the Stage B spatial sharpen path allocates
/// one RGBA-f32 equivalent, within this two-frame ceiling.
pub const LUMETRI_COLOR_MAX_SCRATCH_FRAMES: usize = 2;

/// Semantic fingerprint domain separator.
pub const LUMETRI_COLOR_FINGERPRINT_DOMAIN: &[u8] = b"mondrian.lumetri-color.v1";

/// One clean-room Look menu profile. Every field is a Mondrian-authored
/// constant applied through the disclosed Stage B primitives; these are not
/// Adobe stock Looks, LUTs, 3D LUTs or Resolve creative presets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LumetriColorLookProfile {
    /// Exposure stops inside the look grade.
    pub exposure: f32,
    /// Relative temperature inside the look grade.
    pub temperature: f32,
    /// Relative tint inside the look grade.
    pub tint: f32,
    /// SDR contrast amount inside the look grade.
    pub contrast: f32,
    /// Vibrance inside the look grade.
    pub vibrance: f32,
    /// Saturation percent inside the look grade.
    pub saturation: f32,
    /// Faded-film amount inside the look grade.
    pub faded_film: f32,
    /// Tint balance inside the look grade.
    pub tint_balance: f32,
}

/// The eight clean-room Look profiles in menu, hash and enum-index order.
///
/// These constants are the disclosed Mondrian contract `[I]` from the COL-01
/// design table. They are deliberately not Adobe's 1..69 Look directory.
pub const LUMETRI_COLOR_LOOK_PROFILES: [LumetriColorLookProfile; 8] = [
    LumetriColorLookProfile {
        exposure: 0.0,
        temperature: 0.0,
        tint: 0.0,
        contrast: 0.0,
        vibrance: 0.0,
        saturation: 100.0,
        faded_film: 0.0,
        tint_balance: 0.0,
    },
    LumetriColorLookProfile {
        exposure: 0.10,
        temperature: 30.0,
        tint: 6.0,
        contrast: 15.0,
        vibrance: 8.0,
        saturation: 106.0,
        faded_film: 10.0,
        tint_balance: 6.0,
    },
    LumetriColorLookProfile {
        exposure: 0.05,
        temperature: -30.0,
        tint: -4.0,
        contrast: 10.0,
        vibrance: 0.0,
        saturation: 96.0,
        faded_film: 8.0,
        tint_balance: -6.0,
    },
    LumetriColorLookProfile {
        exposure: -0.05,
        temperature: 8.0,
        tint: 0.0,
        contrast: -22.0,
        vibrance: -8.0,
        saturation: 84.0,
        faded_film: 45.0,
        tint_balance: 0.0,
    },
    LumetriColorLookProfile {
        exposure: 0.0,
        temperature: 0.0,
        tint: 0.0,
        contrast: 45.0,
        vibrance: 6.0,
        saturation: 108.0,
        faded_film: 0.0,
        tint_balance: 0.0,
    },
    LumetriColorLookProfile {
        exposure: 0.05,
        temperature: -4.0,
        tint: 0.0,
        contrast: 32.0,
        vibrance: -5.0,
        saturation: 38.0,
        faded_film: 6.0,
        tint_balance: 0.0,
    },
    LumetriColorLookProfile {
        exposure: 0.0,
        temperature: 0.0,
        tint: 0.0,
        contrast: 15.0,
        vibrance: 0.0,
        saturation: 0.0,
        faded_film: 10.0,
        tint_balance: 0.0,
    },
    LumetriColorLookProfile {
        exposure: 0.0,
        temperature: 10.0,
        tint: -6.0,
        contrast: 12.0,
        vibrance: 12.0,
        saturation: 108.0,
        faded_film: 6.0,
        tint_balance: -5.0,
    },
];

/// The eight clean-room Look menu options in key, menu and hash order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LumetriColorLook {
    /// No look profile (`none`).
    #[default]
    None,
    /// Warm film look (`warm_film`).
    WarmFilm,
    /// Cool film look (`cool_film`).
    CoolFilm,
    /// Faded matte look (`faded_matte`).
    FadedMatte,
    /// High contrast look (`high_contrast`).
    HighContrast,
    /// Bleach bypass look (`bleach_bypass`).
    BleachBypass,
    /// Monochrome look (`monochrome`).
    Monochrome,
    /// Teal and orange look (`teal_orange`).
    TealOrange,
}

impl LumetriColorLook {
    /// The authored enum key, identical to the FTL option suffix.
    #[must_use]
    pub const fn key(self) -> &'static str {
        LUMETRI_COLOR_LOOK_KEYS[self.index() as usize]
    }

    /// Stable 0..=7 enum index used in the hash stream.
    #[must_use]
    pub const fn index(self) -> u8 {
        match self {
            Self::None => 0,
            Self::WarmFilm => 1,
            Self::CoolFilm => 2,
            Self::FadedMatte => 3,
            Self::HighContrast => 4,
            Self::BleachBypass => 5,
            Self::Monochrome => 6,
            Self::TealOrange => 7,
        }
    }

    /// Parses one authored option key; any other string is unknown.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "none" => Some(Self::None),
            "warm_film" => Some(Self::WarmFilm),
            "cool_film" => Some(Self::CoolFilm),
            "faded_matte" => Some(Self::FadedMatte),
            "high_contrast" => Some(Self::HighContrast),
            "bleach_bypass" => Some(Self::BleachBypass),
            "monochrome" => Some(Self::Monochrome),
            "teal_orange" => Some(Self::TealOrange),
            _ => None,
        }
    }

    /// The disclosed profile constants for this option.
    #[must_use]
    pub const fn profile(self) -> LumetriColorLookProfile {
        LUMETRI_COLOR_LOOK_PROFILES[self.index() as usize]
    }
}

/// Lower clamp of every white-balance reference channel (`1/255`).
const MIN_WHITE_BALANCE_SAMPLE: f32 = 1.0 / 255.0;
/// Lower clamp of the white-balance reference gain.
const MIN_WHITE_BALANCE_GAIN: f32 = 0.25;
/// Upper clamp of the white-balance reference gain.
const MAX_WHITE_BALANCE_GAIN: f32 = 4.0;
/// Cooperative checkpoint granularity of the scalar full-frame pass.
const CHECKPOINT_PIXELS: usize = 4_096;

fn canonical_zero(value: f32) -> f32 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

fn exp2(value: f32) -> f32 {
    2.0_f32.powf(value)
}

fn dot(rgb: [f32; 3], luminance: [f32; 3]) -> f32 {
    rgb[0] * luminance[0] + rgb[1] * luminance[1] + rgb[2] * luminance[2]
}

fn all_finite(rgb: [f32; 3]) -> bool {
    rgb.iter().all(|channel| channel.is_finite())
}

fn pixel_is_eligible(pixel: &[f32; 4]) -> bool {
    pixel.iter().all(|channel| channel.is_finite()) && pixel[3] > 0.0
}

/// Faded-film primitive shared by the direct Stage B control and every Look
/// profile. `fade == 0` is an exact skip. Returns `None` on overflow.
fn faded_film_value(rgb: [f32; 3], fade: f32, luminance: [f32; 3]) -> Option<[f32; 3]> {
    if fade == 0.0 {
        return Some(rgb);
    }
    let f = fade / 150.0;
    let a = 0.40 * f;
    let b = 0.12 * f;
    let lift = [
        rgb[0] * (1.0 - a) + b,
        rgb[1] * (1.0 - a) + b,
        rgb[2] * (1.0 - a) + b,
    ];
    if !all_finite(lift) {
        return None;
    }
    let y = dot(lift, luminance);
    if !y.is_finite() {
        return None;
    }
    let scale = 1.0 - 0.25 * f;
    let out = [
        y + (lift[0] - y) * scale,
        y + (lift[1] - y) * scale,
        y + (lift[2] - y) * scale,
    ];
    all_finite(out).then_some(out)
}

/// Vibrance + saturation primitive shared by the direct Stage B controls and
/// every Look profile. `vibrance == 0 && saturation == 100` is an exact skip.
fn vibrance_saturation_value(
    rgb: [f32; 3],
    vibrance: f32,
    saturation: f32,
    luminance: [f32; 3],
) -> Option<[f32; 3]> {
    if vibrance == 0.0 && saturation == 100.0 {
        return Some(rgb);
    }
    let maximum = rgb[0].max(rgb[1]).max(rgb[2]);
    let minimum = rgb[0].min(rgb[1]).min(rgb[2]);
    let hsv_saturation = ((maximum - minimum) / maximum.max(1.0e-6)).clamp(0.0, 1.0);
    let muted = 1.0 - hsv_saturation;
    let weight = muted * muted;
    let mult = (1.0 + (vibrance / 100.0) * weight) * (saturation / 100.0);
    if !mult.is_finite() {
        return None;
    }
    let y = dot(rgb, luminance);
    if !y.is_finite() {
        return None;
    }
    let out = [
        y + (rgb[0] - y) * mult,
        y + (rgb[1] - y) * mult,
        y + (rgb[2] - y) * mult,
    ];
    all_finite(out).then_some(out)
}

/// Green/magenta tint-balance primitive. `tint == 0` is an exact skip.
fn tint_balance_value(rgb: [f32; 3], tint: f32) -> Option<[f32; 3]> {
    if tint == 0.0 {
        return Some(rgb);
    }
    let u = tint / 150.0;
    let red_gain = exp2(0.25 * u);
    let green_gain = exp2(-0.5 * u);
    let blue_gain = exp2(0.25 * u);
    let out = [rgb[0] * red_gain, rgb[1] * green_gain, rgb[2] * blue_gain];
    all_finite(out).then_some(out)
}

/// One clean-room Look grade (`look_graded`) over the disclosed primitives in
/// fixed order: temperature/tint gains -> exposure -> SDR contrast tone gain ->
/// faded film -> vibrance + saturation -> tint balance. This helper does not
/// include the `look_intensity` mix; the caller performs that.
fn look_graded_value(
    rgb: [f32; 3],
    profile: LumetriColorLookProfile,
    luminance: [f32; 3],
) -> Option<[f32; 3]> {
    let mut x = rgb;
    if profile.temperature != 0.0 || profile.tint != 0.0 {
        let u = profile.temperature / 300.0;
        let v = profile.tint / 300.0;
        let red_gain = exp2(0.5 * u + 0.25 * v);
        let green_gain = exp2(-0.5 * v);
        let blue_gain = exp2(-0.5 * u + 0.25 * v);
        x = [x[0] * red_gain, x[1] * green_gain, x[2] * blue_gain];
        if !all_finite(x) {
            return None;
        }
    }
    if profile.exposure != 0.0 {
        let scale = exp2(profile.exposure);
        x = [x[0] * scale, x[1] * scale, x[2] * scale];
        if !all_finite(x) {
            return None;
        }
    }
    if profile.contrast != 0.0 {
        let y = dot(x, luminance);
        if !y.is_finite() {
            return None;
        }
        if y > 0.0 {
            let t = y / (y + LUMETRI_COLOR_PIVOT);
            if !t.is_finite() {
                return None;
            }
            let delta = (profile.contrast / 150.0) * (2.0 * t - 1.0);
            if !delta.is_finite() {
                return None;
            }
            let gain = exp2(delta);
            if !gain.is_finite() {
                return None;
            }
            x = [x[0] * gain, x[1] * gain, x[2] * gain];
            if !all_finite(x) {
                return None;
            }
        }
    }
    x = faded_film_value(x, profile.faded_film, luminance)?;
    x = vibrance_saturation_value(x, profile.vibrance, profile.saturation, luminance)?;
    tint_balance_value(x, profile.tint_balance)
}

/// Author/compile-time failure of a Lumetri Color Stage A+B grade.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LumetriColorError {
    /// Lumetri Color controls were requested for a different effect type.
    #[error("Lumetri Color controls may only be evaluated on builtin.lumetri_color")]
    WrongEffectType,
    /// The stored bag is not exactly the 13-key Stage A prefix or the complete
    /// 20-key Stage A+B prefix (missing, extra, stale or duplicate keys).
    #[error("invalid Lumetri Color bag: {reason}")]
    InvalidBag {
        /// Human-readable structural diagnostic naming the affected keys.
        reason: String,
    },
    /// The bag is missing a canonical Stage A key.
    #[error("Lumetri Color bag is missing parameter `{parameter}`")]
    MissingParameter {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The parameter carries a value type other than its declared type.
    #[error("Lumetri Color parameter `{parameter}` has an unsupported value type")]
    WrongType {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The parameter is NaN or infinite.
    #[error("Lumetri Color parameter `{parameter}` must be finite")]
    NonFinite {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The validated parameter left its inclusive hard range.
    #[error("Lumetri Color parameter `{parameter}` is outside its declared range")]
    OutOfRange {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The `look` enum carried a key outside the clean-room eight-option menu.
    #[error("Lumetri Color parameter `{parameter}` has invalid option `{value}`")]
    InvalidOption {
        /// Parameter identifier.
        parameter: &'static str,
        /// The rejected stored enum key.
        value: String,
    },
}

/// The two accepted stored bag prefixes for the current Stage A+B schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LumetriColorDialect {
    /// Exactly the thirteen Stage A keys; the Stage B tail is neutral and must
    /// not be written back to the stored bag.
    StageA,
    /// The complete twenty-key Stage A+B bag.
    StageB,
}

/// Failure to execute the Lumetri Color CPU kernel. `E` is the caller's
/// cooperative checkpoint error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LumetriColorExecutionError<E> {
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

impl<E: fmt::Display> fmt::Display for LumetriColorExecutionError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Checkpoint(error) => {
                write!(formatter, "Lumetri Color checkpoint failed: {error}")
            }
            Self::ExtentOverflow => formatter.write_str("Lumetri Color extent overflow"),
            Self::FrameTooSmall { expected, actual } => write!(
                formatter,
                "Lumetri Color frame holds {actual} pixels, expected {expected}"
            ),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for LumetriColorExecutionError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Checkpoint(error) => Some(error),
            Self::ExtentOverflow | Self::FrameTooSmall { .. } => None,
        }
    }
}

/// Canonical twenty-control Stage A+B parameter set in workbook order.
///
/// `white_balance` stores its Color RGBA channels; RGB is the reference neutral
/// sample, while the stored alpha is validated but ignored by pixels and hash.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LumetriColorParameters {
    /// Workbook row 1: HDR switch (`false` = SDR).
    pub high_dynamic_range: bool,
    /// Workbook row 3: HDR white point in nits, `100..=1000`.
    pub basic_hdr_white: f32,
    /// Workbook row 5: Color reference neutral sample, RGB/A `0..=1`.
    pub white_balance: [f32; 4],
    /// Workbook row 6: relative temperature `-300..=300`.
    pub temperature: f32,
    /// Workbook row 7: relative tint `-300..=300`.
    pub tint: f32,
    /// Workbook row 8: basic saturation `0..=300` percent.
    pub basic_saturation: f32,
    /// Workbook row 9: exposure in stops `-7..=7`.
    pub exposure: f32,
    /// Workbook row 10: the single Light/Contrast control `-150..=150`.
    pub contrast: f32,
    /// Workbook row 11: highlights `-150..=150`.
    pub highlights: f32,
    /// Workbook row 12: shadows `-150..=150`.
    pub shadows: f32,
    /// Workbook row 13: whites `-150..=150`.
    pub whites: f32,
    /// Workbook row 14: blacks `-150..=150`.
    pub blacks: f32,
    /// Workbook row 15: HDR specular `-150..=150`.
    pub hdr_specular: f32,
    /// Workbook row 16: clean-room Look menu (`none` default, eight profiles).
    pub look: LumetriColorLook,
    /// Workbook row 18: Look intensity `0..=200` percent.
    pub look_intensity: f32,
    /// Workbook row 19: faded film `0..=150`.
    pub faded_film: f32,
    /// Workbook row 20: creative sharpen `-100..=100` (3x3 unsharp).
    pub creative_sharpen: f32,
    /// Workbook row 21: vibrance `-100..=100`.
    pub vibrance: f32,
    /// Workbook row 22: creative saturation `0..=300` percent.
    pub creative_saturation: f32,
    /// Workbook row 23: tint balance `-150..=150`.
    pub tint_balance: f32,
}

impl LumetriColorParameters {
    /// The documented workbook defaults. The fresh bag is the exact identity.
    #[must_use]
    pub const fn documented_defaults() -> Self {
        Self {
            high_dynamic_range: false,
            basic_hdr_white: LUMETRI_COLOR_DEFAULT_HDR_WHITE,
            white_balance: [
                LUMETRI_COLOR_DEFAULT_GRAY,
                LUMETRI_COLOR_DEFAULT_GRAY,
                LUMETRI_COLOR_DEFAULT_GRAY,
                1.0,
            ],
            temperature: 0.0,
            tint: 0.0,
            basic_saturation: LUMETRI_COLOR_DEFAULT_SATURATION,
            exposure: 0.0,
            contrast: 0.0,
            highlights: 0.0,
            shadows: 0.0,
            whites: 0.0,
            blacks: 0.0,
            hdr_specular: 0.0,
            look: LumetriColorLook::None,
            look_intensity: LUMETRI_COLOR_DEFAULT_LOOK_INTENSITY,
            faded_film: 0.0,
            creative_sharpen: 0.0,
            vibrance: 0.0,
            creative_saturation: LUMETRI_COLOR_DEFAULT_CREATIVE_SATURATION,
            tint_balance: 0.0,
        }
    }
}

impl Default for LumetriColorParameters {
    fn default() -> Self {
        Self::documented_defaults()
    }
}

fn check_float(
    parameter: &'static str,
    value: f32,
    minimum: f32,
    maximum: f32,
) -> Result<(), LumetriColorError> {
    if !value.is_finite() {
        return Err(LumetriColorError::NonFinite { parameter });
    }
    if !(minimum..=maximum).contains(&value) {
        return Err(LumetriColorError::OutOfRange { parameter });
    }
    Ok(())
}

fn validate_parameters(parameters: &LumetriColorParameters) -> Result<(), LumetriColorError> {
    check_float(
        "basic_hdr_white",
        parameters.basic_hdr_white,
        LUMETRI_COLOR_MIN_HDR_WHITE,
        LUMETRI_COLOR_MAX_HDR_WHITE,
    )?;
    if parameters.white_balance.iter().any(|channel| !channel.is_finite()) {
        return Err(LumetriColorError::NonFinite { parameter: "white_balance" });
    }
    if parameters.white_balance.iter().any(|channel| !(0.0..=1.0).contains(channel)) {
        return Err(LumetriColorError::OutOfRange { parameter: "white_balance" });
    }
    check_float(
        "temperature",
        parameters.temperature,
        LUMETRI_COLOR_MIN_TEMPERATURE,
        LUMETRI_COLOR_MAX_TEMPERATURE,
    )?;
    check_float(
        "tint",
        parameters.tint,
        LUMETRI_COLOR_MIN_TEMPERATURE,
        LUMETRI_COLOR_MAX_TEMPERATURE,
    )?;
    check_float(
        "basic_saturation",
        parameters.basic_saturation,
        LUMETRI_COLOR_MIN_SATURATION,
        LUMETRI_COLOR_MAX_SATURATION,
    )?;
    check_float(
        "exposure",
        parameters.exposure,
        LUMETRI_COLOR_MIN_EXPOSURE,
        LUMETRI_COLOR_MAX_EXPOSURE,
    )?;
    for (parameter, value) in [
        ("contrast", parameters.contrast),
        ("highlights", parameters.highlights),
        ("shadows", parameters.shadows),
        ("whites", parameters.whites),
        ("blacks", parameters.blacks),
        ("hdr_specular", parameters.hdr_specular),
    ] {
        check_float(
            parameter,
            value,
            LUMETRI_COLOR_MIN_TONE,
            LUMETRI_COLOR_MAX_TONE,
        )?;
    }
    check_float(
        "look_intensity",
        parameters.look_intensity,
        LUMETRI_COLOR_MIN_LOOK_INTENSITY,
        LUMETRI_COLOR_MAX_LOOK_INTENSITY,
    )?;
    check_float(
        "faded_film",
        parameters.faded_film,
        LUMETRI_COLOR_MIN_FADED_FILM,
        LUMETRI_COLOR_MAX_FADED_FILM,
    )?;
    check_float(
        "creative_sharpen",
        parameters.creative_sharpen,
        LUMETRI_COLOR_MIN_CREATIVE_SHARPEN,
        LUMETRI_COLOR_MAX_CREATIVE_SHARPEN,
    )?;
    check_float(
        "vibrance",
        parameters.vibrance,
        LUMETRI_COLOR_MIN_VIBRANCE,
        LUMETRI_COLOR_MAX_VIBRANCE,
    )?;
    check_float(
        "creative_saturation",
        parameters.creative_saturation,
        LUMETRI_COLOR_MIN_CREATIVE_SATURATION,
        LUMETRI_COLOR_MAX_CREATIVE_SATURATION,
    )?;
    check_float(
        "tint_balance",
        parameters.tint_balance,
        LUMETRI_COLOR_MIN_TINT_BALANCE,
        LUMETRI_COLOR_MAX_TINT_BALANCE,
    )?;
    Ok(())
}

fn canonicalize(parameters: &mut LumetriColorParameters) {
    parameters.basic_hdr_white = canonical_zero(parameters.basic_hdr_white);
    for channel in &mut parameters.white_balance {
        *channel = canonical_zero(*channel);
    }
    parameters.temperature = canonical_zero(parameters.temperature);
    parameters.tint = canonical_zero(parameters.tint);
    parameters.basic_saturation = canonical_zero(parameters.basic_saturation);
    parameters.exposure = canonical_zero(parameters.exposure);
    parameters.contrast = canonical_zero(parameters.contrast);
    parameters.highlights = canonical_zero(parameters.highlights);
    parameters.shadows = canonical_zero(parameters.shadows);
    parameters.whites = canonical_zero(parameters.whites);
    parameters.blacks = canonical_zero(parameters.blacks);
    parameters.hdr_specular = canonical_zero(parameters.hdr_specular);
    parameters.look_intensity = canonical_zero(parameters.look_intensity);
    parameters.faded_film = canonical_zero(parameters.faded_film);
    parameters.creative_sharpen = canonical_zero(parameters.creative_sharpen);
    parameters.vibrance = canonical_zero(parameters.vibrance);
    parameters.creative_saturation = canonical_zero(parameters.creative_saturation);
    parameters.tint_balance = canonical_zero(parameters.tint_balance);
}

/// A validated, canonical Lumetri Color Stage A+B grade.
///
/// Holds the twenty canonical controls, the working colour space and its
/// precomputed luminance coefficients. It has no temporal state, frame
/// analysis or derived pixel buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LumetriColorGrade {
    parameters: LumetriColorParameters,
    working_color_space: WorkingColorSpace,
    luminance: [f32; 3],
}

impl LumetriColorGrade {
    /// Validates all twenty controls in schema order, canonicalises negative
    /// zero and compiles the working-space luminance coefficients.
    ///
    /// Every control is validated even when the grade is otherwise the
    /// identity (for example `hdr_specular` while HDR is off,
    /// `basic_hdr_white` while HDR is off, or `look_intensity` while
    /// `look == none`). Nothing is clamped or defaulted.
    ///
    /// # Errors
    ///
    /// Returns [`LumetriColorError::NonFinite`] or
    /// [`LumetriColorError::OutOfRange`] naming the first failing parameter in
    /// schema order.
    pub fn new(
        parameters: LumetriColorParameters,
        working_color_space: WorkingColorSpace,
    ) -> Result<Self, LumetriColorError> {
        let mut parameters = parameters;
        canonicalize(&mut parameters);
        validate_parameters(&parameters)?;
        Ok(Self {
            parameters,
            working_color_space,
            luminance: working_color_space.luminance_coefficients(),
        })
    }

    /// The canonical validated parameters.
    #[must_use]
    pub const fn parameters(&self) -> &LumetriColorParameters {
        &self.parameters
    }

    /// The working colour space used to derive luminance coefficients.
    #[must_use]
    pub const fn working_color_space(&self) -> WorkingColorSpace {
        self.working_color_space
    }

    /// The working-space luminance coefficients participating in the hash.
    #[must_use]
    pub const fn luminance_coefficients(&self) -> [f32; 3] {
        self.luminance
    }

    /// Fixed incremental cost estimate (`12`).
    #[must_use]
    pub const fn estimated_cost(&self) -> u32 {
        LUMETRI_COLOR_ESTIMATED_COST
    }

    /// Whether the grade is the documented Stage A+B identity.
    ///
    /// The HDR switch and `basic_hdr_white` are inert while all tone controls
    /// and `hdr_specular` are neutral; `white_balance` alpha is ignored; all
    /// other controls must be at their exact documented defaults. Stage B is
    /// inert when `look == none` or `look_intensity == 0`, with faded film,
    /// creative sharpen, vibrance and tint balance at zero and creative
    /// saturation at 100.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        let p = &self.parameters;
        p.white_balance[0] == LUMETRI_COLOR_DEFAULT_GRAY
            && p.white_balance[1] == LUMETRI_COLOR_DEFAULT_GRAY
            && p.white_balance[2] == LUMETRI_COLOR_DEFAULT_GRAY
            && p.temperature == 0.0
            && p.tint == 0.0
            && p.basic_saturation == LUMETRI_COLOR_DEFAULT_SATURATION
            && p.exposure == 0.0
            && p.contrast == 0.0
            && p.highlights == 0.0
            && p.shadows == 0.0
            && p.whites == 0.0
            && p.blacks == 0.0
            && (!p.high_dynamic_range || p.hdr_specular == 0.0)
            && (p.look == LumetriColorLook::None || p.look_intensity == 0.0)
            && p.faded_film == 0.0
            && p.creative_sharpen == 0.0
            && p.vibrance == 0.0
            && p.creative_saturation == LUMETRI_COLOR_DEFAULT_CREATIVE_SATURATION
            && p.tint_balance == 0.0
    }

    /// Whether the stage B spatial sharpen path runs for this grade: the 3x3
    /// eligible-neighbour pass allocates one RGBA-f32 scratch equivalent only
    /// when `creative_sharpen != 0`; point-only grades allocate none.
    #[must_use]
    pub fn uses_spatial_sharpen(&self) -> bool {
        self.parameters.creative_sharpen != 0.0
    }

    /// Hashes every canonical Stage A+B control in schema order, then the three
    /// working-space luminance coefficients.
    ///
    /// The Bool is one byte `0/1`; the Look enum is one byte `0..=7`; every
    /// Float is its four-byte bit pattern; the Color contributes exactly its
    /// RGB channel bits (alpha is excluded); the luminance coefficients follow
    /// as three `f32` bit patterns. The outer render-op hash writes tag `204`
    /// before this stream. Derived values are not hashed.
    pub fn hash_state(&self, state: &mut impl Hasher) {
        let p = &self.parameters;
        u8::from(p.high_dynamic_range).hash(state);
        p.basic_hdr_white.to_bits().hash(state);
        for channel in [p.white_balance[0], p.white_balance[1], p.white_balance[2]] {
            canonical_zero(channel).to_bits().hash(state);
        }
        for value in [
            p.temperature,
            p.tint,
            p.basic_saturation,
            p.exposure,
            p.contrast,
            p.highlights,
            p.shadows,
            p.whites,
            p.blacks,
            p.hdr_specular,
        ] {
            canonical_zero(value).to_bits().hash(state);
        }
        p.look.index().hash(state);
        for value in [
            p.look_intensity,
            p.faded_film,
            p.creative_sharpen,
            p.vibrance,
            p.creative_saturation,
            p.tint_balance,
        ] {
            canonical_zero(value).to_bits().hash(state);
        }
        for coefficient in self.luminance {
            canonical_zero(coefficient).to_bits().hash(state);
        }
    }

    /// Optional SHA-256 semantic fingerprint over the domain separator, the
    /// canonical controls and the working-space coefficients. This is a
    /// diagnostics convenience; the render-op hash is authoritative.
    #[must_use]
    pub fn semantic_fingerprint(&self) -> [u8; 32] {
        let p = &self.parameters;
        let mut hasher = Sha256::new();
        hasher.update(LUMETRI_COLOR_FINGERPRINT_DOMAIN);
        hasher.update([u8::from(p.high_dynamic_range)]);
        hasher.update(p.basic_hdr_white.to_bits().to_le_bytes());
        for channel in [p.white_balance[0], p.white_balance[1], p.white_balance[2]] {
            hasher.update(canonical_zero(channel).to_bits().to_le_bytes());
        }
        for value in [
            p.temperature,
            p.tint,
            p.basic_saturation,
            p.exposure,
            p.contrast,
            p.highlights,
            p.shadows,
            p.whites,
            p.blacks,
            p.hdr_specular,
        ] {
            hasher.update(canonical_zero(value).to_bits().to_le_bytes());
        }
        hasher.update([p.look.index()]);
        for value in [
            p.look_intensity,
            p.faded_film,
            p.creative_sharpen,
            p.vibrance,
            p.creative_saturation,
            p.tint_balance,
        ] {
            hasher.update(canonical_zero(value).to_bits().to_le_bytes());
        }
        for coefficient in self.luminance {
            hasher.update(canonical_zero(coefficient).to_bits().to_le_bytes());
        }
        let digest = hasher.finalize();
        let mut fingerprint = [0_u8; 32];
        fingerprint.copy_from_slice(&digest);
        fingerprint
    }

    fn white_balance_is_default(&self) -> bool {
        let p = &self.parameters;
        p.white_balance[0] == LUMETRI_COLOR_DEFAULT_GRAY
            && p.white_balance[1] == LUMETRI_COLOR_DEFAULT_GRAY
            && p.white_balance[2] == LUMETRI_COLOR_DEFAULT_GRAY
    }

    fn tone_is_active(&self) -> bool {
        let p = &self.parameters;
        p.contrast != 0.0
            || p.highlights != 0.0
            || p.shadows != 0.0
            || p.whites != 0.0
            || p.blacks != 0.0
            || (p.high_dynamic_range && p.hdr_specular != 0.0)
    }

    fn apply_white_balance(&self, rgb: [f32; 3]) -> [f32; 3] {
        let reference = [
            self.parameters.white_balance[0],
            self.parameters.white_balance[1],
            self.parameters.white_balance[2],
        ];
        let mut out = [0.0_f32; 3];
        for ((out_channel, value), sample) in out.iter_mut().zip(rgb).zip(reference) {
            let sample = sample.max(MIN_WHITE_BALANCE_SAMPLE);
            let gain = (LUMETRI_COLOR_DEFAULT_GRAY / sample)
                .clamp(MIN_WHITE_BALANCE_GAIN, MAX_WHITE_BALANCE_GAIN);
            *out_channel = value * gain;
        }
        out
    }

    fn apply_temperature_tint(&self, rgb: [f32; 3]) -> [f32; 3] {
        let p = &self.parameters;
        let u = p.temperature / 300.0;
        let v = p.tint / 300.0;
        let red_gain = exp2(0.5 * u + 0.25 * v);
        let green_gain = exp2(-0.5 * v);
        let blue_gain = exp2(-0.5 * u + 0.25 * v);
        [rgb[0] * red_gain, rgb[1] * green_gain, rgb[2] * blue_gain]
    }

    /// Returns `None` when a tone intermediate is non-finite so the caller
    /// restores the original pixel bit-for-bit.
    fn apply_basic_tone(&self, rgb: [f32; 3]) -> Option<[f32; 3]> {
        let p = &self.parameters;
        let y = dot(rgb, self.luminance);
        if !y.is_finite() {
            return None;
        }
        if y <= 0.0 {
            return Some(rgb);
        }
        let z = if p.high_dynamic_range {
            y * 100.0 / p.basic_hdr_white
        } else {
            y.clamp(0.0, 1.0)
        };
        if !z.is_finite() {
            return None;
        }
        let t = z / (z + LUMETRI_COLOR_PIVOT);
        if !t.is_finite() {
            return None;
        }
        let shadows_weight = 1.0 - crate::hsl_space::smoothstep(0.0, 0.5, t);
        let highlights_weight = crate::hsl_space::smoothstep(0.5, 1.0, t);
        let blacks_weight = 1.0 - crate::hsl_space::smoothstep(0.0, 0.25, t);
        let whites_weight = crate::hsl_space::smoothstep(0.75, 1.0, t);
        let mut delta = (p.contrast / 150.0) * (2.0 * t - 1.0);
        delta += (p.shadows / 150.0) * shadows_weight
            + (p.highlights / 150.0) * highlights_weight
            + (p.blacks / 150.0) * blacks_weight
            + (p.whites / 150.0) * whites_weight;
        if p.high_dynamic_range {
            delta += (p.hdr_specular / 150.0) * crate::hsl_space::smoothstep(1.0, 2.0, z);
        }
        if !delta.is_finite() {
            return None;
        }
        let gain = exp2(delta);
        if !gain.is_finite() {
            return None;
        }
        let out = [rgb[0] * gain, rgb[1] * gain, rgb[2] * gain];
        all_finite(out).then_some(out)
    }

    fn apply_basic_saturation(&self, rgb: [f32; 3]) -> Option<[f32; 3]> {
        let y = dot(rgb, self.luminance);
        if !y.is_finite() {
            return None;
        }
        let scale = self.parameters.basic_saturation / 100.0;
        let out = [
            y + (rgb[0] - y) * scale,
            y + (rgb[1] - y) * scale,
            y + (rgb[2] - y) * scale,
        ];
        all_finite(out).then_some(out)
    }

    /// Stage A point pipeline: reference white balance -> temperature/tint ->
    /// exposure -> basic tone/HDR -> basic saturation. Returns `None` when any
    /// intermediate is non-finite.
    fn apply_basic_pipeline(&self, rgb: [f32; 3]) -> Option<[f32; 3]> {
        let p = &self.parameters;
        let mut x = rgb;

        if !self.white_balance_is_default() {
            x = self.apply_white_balance(x);
            if !all_finite(x) {
                return None;
            }
        }
        if p.temperature != 0.0 || p.tint != 0.0 {
            x = self.apply_temperature_tint(x);
            if !all_finite(x) {
                return None;
            }
        }
        if p.exposure != 0.0 {
            let scale = exp2(p.exposure);
            x = [x[0] * scale, x[1] * scale, x[2] * scale];
            if !all_finite(x) {
                return None;
            }
        }
        if self.tone_is_active() {
            let tone = self.apply_basic_tone(x)?;
            x = tone;
            if !all_finite(x) {
                return None;
            }
        }
        if p.basic_saturation != LUMETRI_COLOR_DEFAULT_SATURATION {
            let saturated = self.apply_basic_saturation(x)?;
            x = saturated;
            if !all_finite(x) {
                return None;
            }
        }
        Some(x)
    }

    /// Stage A plus the look mix and faded film: everything the spatial
    /// creative-sharpen stage needs from its pixel and its neighbours.
    fn apply_before_sharpen(&self, rgb: [f32; 3]) -> Option<[f32; 3]> {
        let p = &self.parameters;
        let mut x = self.apply_basic_pipeline(rgb)?;
        if p.look != LumetriColorLook::None && p.look_intensity != 0.0 {
            let graded = look_graded_value(x, p.look.profile(), self.luminance)?;
            let k = p.look_intensity / 100.0;
            x = [
                x[0] + k * (graded[0] - x[0]),
                x[1] + k * (graded[1] - x[1]),
                x[2] + k * (graded[2] - x[2]),
            ];
            if !all_finite(x) {
                return None;
            }
        }
        faded_film_value(x, p.faded_film, self.luminance)
    }

    /// Creative sharpen against a supplied 3x3 eligible-neighbour mean, then
    /// vibrance + creative saturation and tint balance. Returns `None` when any
    /// intermediate is non-finite (the caller restores the original pixel).
    fn apply_after_sharpen(&self, pre: [f32; 3], mean: [f32; 3]) -> Option<[f32; 3]> {
        let p = &self.parameters;
        let mut x = pre;
        if p.creative_sharpen != 0.0 {
            let k = p.creative_sharpen / 100.0;
            x = [
                pre[0] + k * (pre[0] - mean[0]),
                pre[1] + k * (pre[1] - mean[1]),
                pre[2] + k * (pre[2] - mean[2]),
            ];
            if !all_finite(x) {
                return None;
            }
        }
        x = vibrance_saturation_value(x, p.vibrance, p.creative_saturation, self.luminance)?;
        tint_balance_value(x, p.tint_balance)
    }

    /// Applies this grade to one working-space RGB triple, treating it as a
    /// 1x1 frame.
    ///
    /// The identity, every non-finite triple and every triple whose stage
    /// intermediate overflows returns the input bits unchanged. A 1x1 frame has
    /// no neighbours, so `creative_sharpen` has `mean == x` and is the
    /// identity on this entry point; use [`Self::apply_frame`],
    /// [`lumetri_color_frame_f32`] or the controlled helper for the real 3x3
    /// spatial pass. Alpha is not part of this entry point; see
    /// [`Self::apply_pixel`] for the straight-alpha eligibility gate.
    #[must_use]
    pub fn apply_rgb(&self, rgb: [f32; 3]) -> [f32; 3] {
        if self.is_identity() || !all_finite(rgb) {
            return rgb;
        }
        let Some(pre) = self.apply_before_sharpen(rgb) else {
            return rgb;
        };
        match self.apply_after_sharpen(pre, pre) {
            Some(out) if all_finite(out) => out,
            _ => rgb,
        }
    }

    /// Applies this grade to one straight-alpha RGBA pixel as a 1x1 frame.
    ///
    /// A pixel participates iff `alpha > 0` and all four channels are finite;
    /// every other pixel is returned bit-for-bit unchanged. Alpha is never
    /// written and no implicit clamp is applied. As with [`Self::apply_rgb`],
    /// the 3x3 creative sharpen has no neighbours on a 1x1 frame and is the
    /// identity there; multi-pixel frames run the real spatial pass through
    /// [`Self::apply_frame`], [`lumetri_color_frame_f32`] or the controlled
    /// helper.
    #[must_use]
    pub fn apply_pixel(&self, pixel: [f32; 4]) -> [f32; 4] {
        if !pixel_is_eligible(&pixel) {
            return pixel;
        }
        let rgb = self.apply_rgb([pixel[0], pixel[1], pixel[2]]);
        if !all_finite(rgb) {
            return pixel;
        }
        [rgb[0], rgb[1], rgb[2], pixel[3]]
    }

    /// Applies the grade in place to a dense straight RGBA slice interpreted as
    /// a single row (`width = pixels.len()`, `height = 1`). For a 2D frame use
    /// [`lumetri_color_frame_f32`] or the controlled helper.
    pub fn apply_frame(&self, pixels: &mut [[f32; 4]]) {
        let width = pixels.len();
        apply_lumetri_color_rgba_f32_controlled(pixels, width, 1, self, &mut || {
            Ok::<(), std::convert::Infallible>(())
        })
        .expect("the infallible Lumetri Color checkpoint cannot fail");
    }
}

impl Default for LumetriColorGrade {
    /// The documented Stage A+B defaults compiled for the default working space.
    fn default() -> Self {
        Self::new(
            LumetriColorParameters::default(),
            WorkingColorSpace::LinearRec709,
        )
        .expect("the documented Lumetri Color Stage A+B defaults are in range")
    }
}

/// Definition-stable identity of one builtin Lumetri Color parameter.
fn lumetri_color_parameter_id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::LumetriColor
        .parameter_id(parameter)
        .expect("builtin Lumetri Color parameter identity")
}

/// Classifies the stored bag of a Lumetri Color node as the exact 13-key Stage
/// A prefix, the complete 20-key Stage A+B bag, or a fail-closed diagnostic.
///
/// The classification is definition-stable and placement-independent. A 13-key
/// Stage A bag is accepted as-is with its Stage B tail neutral; it is never
/// rewritten or back-filled. Any 14..=19-key partial bag, mixed/stale/extra
/// key, duplicate identity or missing Stage A key is rejected; the diagnostic
/// lists all missing keys (so partial bags name the missing Stage B keys), any
/// unexpected keys and any Stage B controls present.
///
/// # Errors
///
/// Returns a human-readable diagnostic for non-`builtin.lumetri_color` effects
/// and for every non-canonical bag; prepared/graph validation maps it to
/// `InvalidAuthorState`.
pub fn lumetri_color_dialect(effect: &EffectNode) -> Result<LumetriColorDialect, String> {
    if effect.effect_type != EffectType::LumetriColor {
        return Err(format!(
            "effect `{}` is not a builtin.lumetri_color instance",
            effect.effect_type.key()
        ));
    }
    let stored = effect
        .properties
        .iter()
        .map(|(_, property)| property.descriptor.parameter_id())
        .collect::<Vec<&mondrian_core::ParameterId>>();
    let mut unique = HashSet::with_capacity(stored.len());
    for parameter_id in &stored {
        if !unique.insert(*parameter_id) {
            return Err(format!(
                "duplicate builtin.lumetri_color parameter identity `{}`",
                parameter_id.as_str()
            ));
        }
    }
    let stage_a_ids = LUMETRI_COLOR_STAGE_A_PARAMETER_IDS.map(lumetri_color_parameter_id);
    let stage_b_ids = LUMETRI_COLOR_STAGE_B_PARAMETER_IDS.map(lumetri_color_parameter_id);
    let missing_a = stage_a_ids
        .iter()
        .filter(|id| !stored.iter().any(|stored_id| stored_id.as_str() == id.as_str()))
        .map(|id| id.as_str().to_owned())
        .collect::<Vec<_>>();
    let missing_b = stage_b_ids
        .iter()
        .filter(|id| !stored.iter().any(|stored_id| stored_id.as_str() == id.as_str()))
        .map(|id| id.as_str().to_owned())
        .collect::<Vec<_>>();
    let mut present_b = stored
        .iter()
        .filter(|stored_id| stage_b_ids.iter().any(|id| id.as_str() == stored_id.as_str()))
        .map(|id| id.as_str().to_owned())
        .collect::<Vec<_>>();
    let mut unexpected = stored
        .iter()
        .filter(|stored_id| {
            !stage_a_ids.iter().any(|stage_a| stage_a.as_str() == stored_id.as_str())
                && !stage_b_ids.iter().any(|stage_b| stage_b.as_str() == stored_id.as_str())
        })
        .map(|id| id.as_str().to_owned())
        .collect::<Vec<_>>();
    let mut missing = missing_a.iter().chain(missing_b.iter()).cloned().collect::<Vec<_>>();
    missing.sort_unstable();
    unexpected.sort_unstable();
    present_b.sort_unstable();
    let has_all_a = missing_a.is_empty();
    let complete_bag_a = has_all_a
        && stored
            .iter()
            .all(|id| stage_a_ids.iter().any(|stage_a| stage_a.as_str() == id.as_str()));
    let complete_bag_b = has_all_a && missing_b.is_empty() && unexpected.is_empty();
    if complete_bag_b {
        return Ok(LumetriColorDialect::StageB);
    }
    if complete_bag_a {
        return Ok(LumetriColorDialect::StageA);
    }
    Err(format!(
        "Lumetri Color bag must carry exactly the 13 Stage-A controls or the complete 20-key Stage-A+B bag; missing: {missing:?}; unexpected: {unexpected:?}{}",
        if present_b.is_empty() {
            String::new()
        } else {
            format!("; Stage-B controls present: {present_b:?}")
        }
    ))
}

/// Evaluates a Lumetri Color node at `time` and validates all accepted controls
/// for `working_color_space`.
///
/// A 13-key Stage A bag reads its thirteen controls and leaves the seven Stage
/// B fields at their documented neutral defaults. A complete 20-key Stage A+B
/// bag also reads the Look menu, intensity, faded film, creative sharpen,
/// vibrance, creative saturation and tint balance. Every stored control is read
/// at the exact authored time and validated in schema order: missing, extra,
/// duplicate, wrong-type, non-finite, out-of-range and unknown Look keys fail
/// closed with the parameter named. No value is defaulted into the bag,
/// clamped or migrated from another effect.
///
/// # Errors
///
/// Returns [`LumetriColorError::WrongEffectType`] for another effect,
/// [`LumetriColorError::InvalidBag`] for a non-canonical stored key set,
/// [`LumetriColorError::InvalidOption`] for an unknown Look key and the
/// parameter-named reader/validation error for any malformed value.
pub fn lumetri_color_grade_from_node(
    effect: &EffectNode,
    time: TimelineTime,
    working_color_space: WorkingColorSpace,
) -> Result<LumetriColorGrade, LumetriColorError> {
    if effect.effect_type != EffectType::LumetriColor {
        return Err(LumetriColorError::WrongEffectType);
    }
    let dialect =
        lumetri_color_dialect(effect).map_err(|reason| LumetriColorError::InvalidBag { reason })?;
    let value = |parameter: &'static str| -> Result<PropertyValue, LumetriColorError> {
        effect
            .evaluate_parameter(&lumetri_color_parameter_id(parameter), time)
            .ok_or(LumetriColorError::MissingParameter { parameter })
    };
    let boolean = |parameter: &'static str| -> Result<bool, LumetriColorError> {
        match value(parameter)? {
            PropertyValue::Bool(value) => Ok(value),
            _ => Err(LumetriColorError::WrongType { parameter }),
        }
    };
    let number = |parameter: &'static str| -> Result<f32, LumetriColorError> {
        match value(parameter)? {
            PropertyValue::Float(value) => Ok(value),
            _ => Err(LumetriColorError::WrongType { parameter }),
        }
    };
    // Read every control in exact schema order so a bag with several failures
    // always names the first failing parameter of the workbook order.
    let high_dynamic_range = boolean("high_dynamic_range")?;
    let basic_hdr_white = number("basic_hdr_white")?;
    let white_balance = match value("white_balance")? {
        PropertyValue::Color(color) => [color.r, color.g, color.b, color.a],
        _ => return Err(LumetriColorError::WrongType { parameter: "white_balance" }),
    };
    let temperature = number("temperature")?;
    let tint = number("tint")?;
    let basic_saturation = number("basic_saturation")?;
    let exposure = number("exposure")?;
    let contrast = number("contrast")?;
    let highlights = number("highlights")?;
    let shadows = number("shadows")?;
    let whites = number("whites")?;
    let blacks = number("blacks")?;
    let hdr_specular = number("hdr_specular")?;
    let mut parameters = LumetriColorParameters {
        high_dynamic_range,
        basic_hdr_white,
        white_balance,
        temperature,
        tint,
        basic_saturation,
        exposure,
        contrast,
        highlights,
        shadows,
        whites,
        blacks,
        hdr_specular,
        ..LumetriColorParameters::documented_defaults()
    };
    if dialect == LumetriColorDialect::StageB {
        parameters.look = match value("look")? {
            PropertyValue::Enum(key) => LumetriColorLook::from_key(&key)
                .ok_or(LumetriColorError::InvalidOption { parameter: "look", value: key })?,
            _ => return Err(LumetriColorError::WrongType { parameter: "look" }),
        };
        parameters.look_intensity = number("look_intensity")?;
        parameters.faded_film = number("faded_film")?;
        parameters.creative_sharpen = number("creative_sharpen")?;
        parameters.vibrance = number("vibrance")?;
        parameters.creative_saturation = number("creative_saturation")?;
        parameters.tint_balance = number("tint_balance")?;
    }
    LumetriColorGrade::new(parameters, working_color_space)
}

/// Keeps Lumetri Color authoring errors parameter-named when the generic
/// property-schema gate rejects an out-of-range, non-finite, wrong-type or
/// invalid-option value first. Valid Stage A or Stage A+B bags return `None`
/// and keep the generic schema message.
pub(crate) fn authored_validation_reason(effect: &EffectNode) -> Option<String> {
    if effect.effect_type != EffectType::LumetriColor {
        return None;
    }
    lumetri_color_grade_from_node(effect, TimelineTime::ZERO, WorkingColorSpace::LinearRec709)
        .err()
        .map(|error| error.to_string())
}

/// Applies one validated Lumetri Color grade in place to a full frame of
/// straight working-space RGBA Float32 pixels.
///
/// This is an independent reference entry; the production CPU path uses the
/// same controlled helper. Point-only grades run the scalar per-pixel pipeline;
/// a non-zero `creative_sharpen` runs the 3x3 eligible-neighbour unsharp pass
/// with one RGBA-f32-equivalent scratch buffer. The helper returns `true` when
/// the dimensions are non-zero and match the pixel buffer exactly (including
/// for the exact identity, which writes nothing); zero dimensions, a
/// width/height overflow or a buffer-length mismatch return `false` without
/// writing anything.
pub fn lumetri_color_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &LumetriColorGrade,
) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let Some(pixel_count) = width.checked_mul(height) else {
        return false;
    };
    if pixels.len() != pixel_count {
        return false;
    }
    apply_lumetri_color_rgba_f32_controlled(pixels, width, height, grade, &mut || {
        Ok::<(), std::convert::Infallible>(())
    })
    .is_ok()
}

/// Applies one validated Lumetri Color grade in place to a straight RGBA f32
/// frame with cooperative cancellation checkpoints.
///
/// The checkpoint cadence is fixed and deterministic:
///
/// - point-only grades (including every Stage A-only grade, every Stage B
///   point-only grade and any grade with `creative_sharpen == 0`): polled at
///   entry, once before each 4096-pixel output chunk and once at the end; the
///   kernel allocates no scratch.
/// - grades with a non-zero `creative_sharpen`: polled at entry, once before
///   each 4096-pixel chunk of the pre-sharpen scratch-fill pass, once before
///   each 4096-pixel chunk of the output pass and once at the end. That path
///   allocates one RGBA-f32-equivalent scratch vector (pre-sharpen RGB plus a
///   0/1/-1 ineligible/success/failure flag), within the declared two-frame
///   ceiling.
///
/// `width * height` must fit in `usize`, and `pixels` must hold at least
/// `width * height` pixels; extras beyond that count are not read or written.
/// On a checkpoint failure the caller's buffer may already contain a processed
/// prefix; callers own the private working buffer and must not publish it.
///
/// # Errors
///
/// Returns [`LumetriColorExecutionError`] for checkpoint cancellation, extent
/// overflow or an undersized pixel slice.
pub fn apply_lumetri_color_rgba_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &LumetriColorGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), LumetriColorExecutionError<E>> {
    checkpoint().map_err(LumetriColorExecutionError::Checkpoint)?;
    let Some(pixel_count) = width.checked_mul(height) else {
        return Err(LumetriColorExecutionError::ExtentOverflow);
    };
    if pixel_count == 0 {
        return Ok(());
    }
    if pixels.len() < pixel_count {
        return Err(LumetriColorExecutionError::FrameTooSmall {
            expected: pixel_count,
            actual: pixels.len(),
        });
    }
    let frame = &mut pixels[..pixel_count];
    if !grade.uses_spatial_sharpen() {
        for chunk in frame.chunks_mut(CHECKPOINT_PIXELS) {
            checkpoint().map_err(LumetriColorExecutionError::Checkpoint)?;
            for pixel in chunk {
                *pixel = grade.apply_pixel(*pixel);
            }
        }
        checkpoint().map_err(LumetriColorExecutionError::Checkpoint)?;
        return Ok(());
    }

    // Stage B spatial path. Pass 1 evaluates every eligible pixel up to (but
    // not including) creative sharpen into row-major scratch. The fourth
    // channel is a flag: 0 = ineligible (hidden RGB never enters a mean),
    // 1 = eligible with a finite pre-sharpen intermediate, -1 = eligible whose
    // earlier intermediate was non-finite (its original RGB contributes, and
    // the pixel itself stays original).
    let mut scratch = vec![[0.0_f32; 4]; pixel_count];
    for (chunk_index, chunk) in frame.chunks(CHECKPOINT_PIXELS).enumerate() {
        checkpoint().map_err(LumetriColorExecutionError::Checkpoint)?;
        let start = chunk_index * CHECKPOINT_PIXELS;
        for (offset, pixel) in chunk.iter().enumerate() {
            let index = start + offset;
            let x0 = [pixel[0], pixel[1], pixel[2]];
            if !pixel_is_eligible(pixel) {
                scratch[index] = [0.0, 0.0, 0.0, 0.0];
                continue;
            }
            match grade.apply_before_sharpen(x0) {
                Some(pre) if all_finite(pre) => {
                    scratch[index] = [pre[0], pre[1], pre[2], 1.0];
                }
                _ => scratch[index] = [x0[0], x0[1], x0[2], -1.0],
            }
        }
    }

    // Pass 2: in-bounds 3x3 equal-weight eligible mean in fixed row-major
    // order, then sharpen + vibrance/saturation + tint balance. A pixel whose
    // earlier intermediate, mean or later intermediate is non-finite keeps its
    // original bits.
    for (chunk_index, chunk) in frame.chunks_mut(CHECKPOINT_PIXELS).enumerate() {
        checkpoint().map_err(LumetriColorExecutionError::Checkpoint)?;
        let start = chunk_index * CHECKPOINT_PIXELS;
        for (offset, pixel) in chunk.iter_mut().enumerate() {
            let index = start + offset;
            let center = scratch[index];
            if center[3] != 1.0 {
                continue;
            }
            let row = index / width;
            let column = index % width;
            let first_row = row.saturating_sub(1);
            let last_row = (row + 1).min(height - 1);
            let first_column = column.saturating_sub(1);
            let last_column = (column + 1).min(width - 1);
            let mut sum = [0.0_f32; 3];
            let mut count = 0_u32;
            for neighbour_row in first_row..=last_row {
                for neighbour_column in first_column..=last_column {
                    let neighbour = scratch[neighbour_row * width + neighbour_column];
                    if neighbour[3] == 0.0 {
                        continue;
                    }
                    sum[0] += neighbour[0];
                    sum[1] += neighbour[1];
                    sum[2] += neighbour[2];
                    count += 1;
                }
            }
            if count == 0 {
                continue;
            }
            let mean = [
                sum[0] / count as f32,
                sum[1] / count as f32,
                sum[2] / count as f32,
            ];
            let pre = [center[0], center[1], center[2]];
            match grade.apply_after_sharpen(pre, mean) {
                Some(out) if all_finite(out) => {
                    let alpha = pixel[3];
                    *pixel = [out[0], out[1], out[2], alpha];
                }
                _ => {
                    // Keep the original pixel bits; pass 1 did not modify frame.
                }
            }
        }
    }
    checkpoint().map_err(LumetriColorExecutionError::Checkpoint)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EffectNodeExt, EffectRenderOp};

    const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;
    type ParameterMutation = fn(&mut LumetriColorParameters);

    fn bits3(rgb: [f32; 3]) -> [u32; 3] {
        [rgb[0].to_bits(), rgb[1].to_bits(), rgb[2].to_bits()]
    }

    fn bits4(pixel: [f32; 4]) -> [u32; 4] {
        pixel.map(f32::to_bits)
    }

    fn grade(mutate: impl FnOnce(&mut LumetriColorParameters)) -> LumetriColorGrade {
        LumetriColorGrade::new(parameters_with(mutate), WS).expect("valid test grade")
    }

    fn parameters_with(mutate: impl FnOnce(&mut LumetriColorParameters)) -> LumetriColorParameters {
        let mut parameters = LumetriColorParameters::default();
        mutate(&mut parameters);
        parameters
    }

    fn active_parameters() -> LumetriColorParameters {
        LumetriColorParameters {
            high_dynamic_range: true,
            basic_hdr_white: 200.0,
            white_balance: [0.9, 0.85, 0.75, 1.0],
            temperature: 35.0,
            tint: -20.0,
            basic_saturation: 130.0,
            exposure: 0.35,
            contrast: 25.0,
            highlights: 20.0,
            shadows: -10.0,
            whites: 15.0,
            blacks: -12.0,
            hdr_specular: 40.0,
            look: LumetriColorLook::WarmFilm,
            look_intensity: 120.0,
            faded_film: 20.0,
            creative_sharpen: 40.0,
            vibrance: 25.0,
            creative_saturation: 120.0,
            tint_balance: 15.0,
        }
    }

    #[test]
    fn documented_defaults_are_exact_and_the_default_grade_is_the_identity() {
        let defaults = LumetriColorParameters::documented_defaults();
        assert_eq!(defaults, LumetriColorParameters::default());
        assert!(!defaults.high_dynamic_range);
        assert_eq!(defaults.basic_hdr_white, 100.0);
        assert_eq!(
            defaults.white_balance,
            [
                LUMETRI_COLOR_DEFAULT_GRAY,
                LUMETRI_COLOR_DEFAULT_GRAY,
                LUMETRI_COLOR_DEFAULT_GRAY,
                1.0
            ]
        );
        assert_eq!(defaults.temperature, 0.0);
        assert_eq!(defaults.tint, 0.0);
        assert_eq!(defaults.basic_saturation, 100.0);
        assert_eq!(defaults.exposure, 0.0);
        assert_eq!(defaults.contrast, 0.0);
        assert_eq!(defaults.highlights, 0.0);
        assert_eq!(defaults.shadows, 0.0);
        assert_eq!(defaults.whites, 0.0);
        assert_eq!(defaults.blacks, 0.0);
        assert_eq!(defaults.hdr_specular, 0.0);
        assert_eq!(defaults.look, LumetriColorLook::None);
        assert_eq!(defaults.look_intensity, 100.0);
        assert_eq!(defaults.faded_film, 0.0);
        assert_eq!(defaults.creative_sharpen, 0.0);
        assert_eq!(defaults.vibrance, 0.0);
        assert_eq!(defaults.creative_saturation, 100.0);
        assert_eq!(defaults.tint_balance, 0.0);
        let default_grade = LumetriColorGrade::default();
        assert_eq!(default_grade.parameters(), &defaults);
        assert_eq!(default_grade.working_color_space(), WS);
        assert_eq!(
            default_grade.luminance_coefficients(),
            WS.luminance_coefficients()
        );
        assert_eq!(default_grade.estimated_cost(), 12);
        assert!(default_grade.is_identity());
        assert_eq!(LUMETRI_COLOR_ESTIMATED_COST, 12);
        assert_eq!(LUMETRI_COLOR_MAX_SCRATCH_FRAMES, 2);
        assert_eq!(LUMETRI_COLOR_STAGE_A_PARAMETER_IDS.len(), 13);
        assert_eq!(LUMETRI_COLOR_STAGE_B_PARAMETER_IDS.len(), 7);
        assert_eq!(LUMETRI_COLOR_STAGE_C_PARAMETER_IDS.len(), 16);
        assert_eq!(LUMETRI_COLOR_PARAMETER_IDS.len(), 20);
        assert_eq!(
            &LUMETRI_COLOR_PARAMETER_IDS[..13],
            &LUMETRI_COLOR_STAGE_A_PARAMETER_IDS
        );
        assert_eq!(
            &LUMETRI_COLOR_PARAMETER_IDS[13..],
            &LUMETRI_COLOR_STAGE_B_PARAMETER_IDS
        );
        assert_eq!(LUMETRI_COLOR_DEFAULT_GRAY, 192.0 / 255.0);
        assert_eq!(LUMETRI_COLOR_PIVOT, 0.18);
        assert!(!default_grade.uses_spatial_sharpen());
    }

    #[test]
    fn identity_truth_table_ignores_only_documented_inert_bits() {
        let inert: [fn(&mut LumetriColorParameters); 10] = [
            |p| p.high_dynamic_range = true,
            |p| p.basic_hdr_white = 1000.0,
            |p| {
                p.high_dynamic_range = true;
                p.basic_hdr_white = 500.0;
            },
            |p| p.hdr_specular = 150.0,
            |p| p.white_balance[3] = 0.25,
            |p| p.high_dynamic_range = true,
            |p| {
                p.basic_hdr_white = 100.0;
                p.hdr_specular = 0.0;
            },
            |p| {
                p.look = LumetriColorLook::TealOrange;
                p.look_intensity = 0.0;
            },
            |p| p.look_intensity = 200.0,
            |p| {
                p.look = LumetriColorLook::Monochrome;
                p.look_intensity = -0.0;
            },
        ];
        for mutate in inert {
            let grade = grade(mutate);
            assert!(grade.is_identity(), "inert bit must stay identity");
        }
        let active: [fn(&mut LumetriColorParameters); 20] = [
            |p| p.white_balance[0] = 0.9,
            |p| p.temperature = 0.1,
            |p| p.tint = -0.1,
            |p| p.basic_saturation = 99.9,
            |p| p.exposure = 0.01,
            |p| p.contrast = 0.1,
            |p| p.highlights = 0.1,
            |p| p.shadows = -0.1,
            |p| p.whites = 0.1,
            |p| p.blacks = -0.1,
            |p| {
                p.high_dynamic_range = true;
                p.hdr_specular = 0.1;
            },
            |p| {
                p.high_dynamic_range = true;
                p.contrast = 0.1;
            },
            |p| p.look = LumetriColorLook::WarmFilm,
            |p| {
                p.look = LumetriColorLook::TealOrange;
                p.look_intensity = 50.0;
            },
            |p| p.faded_film = 0.1,
            |p| p.creative_sharpen = 0.1,
            |p| p.vibrance = 0.1,
            |p| p.creative_saturation = 99.9,
            |p| p.tint_balance = 0.1,
            |p| {
                p.look = LumetriColorLook::Monochrome;
                p.look_intensity = 10.0;
            },
        ];
        for mutate in active {
            assert!(
                !grade(mutate).is_identity(),
                "active bit must not be elided"
            );
        }
        // A non-zero HDR white only matters with HDR on and non-neutral tone.
        let white_with_tone = parameters_with(|p| {
            p.high_dynamic_range = true;
            p.basic_hdr_white = 200.0;
            p.contrast = 10.0;
        });
        assert!(!LumetriColorGrade::new(white_with_tone, WS).unwrap().is_identity());
        // A look chosen with zero intensity is inert; the same non-none look
        // with the default intensity is not; and a non-default intensity with
        // look none is inert.
        assert!(!grade(|p| p.look = LumetriColorLook::WarmFilm).is_identity());
        assert!(grade(|p| {
            p.look = LumetriColorLook::WarmFilm;
            p.look_intensity = 0.0;
        })
        .is_identity());
        assert!(grade(|p| p.look_intensity = 200.0).is_identity());
    }

    #[test]
    fn new_validates_in_schema_order_without_clamping_or_defaulting() {
        let mut p = parameters_with(|p| {
            p.basic_hdr_white = f32::NAN;
            p.white_balance = [f32::NAN; 4];
        });
        assert_eq!(
            LumetriColorGrade::new(p, WS),
            Err(LumetriColorError::NonFinite { parameter: "basic_hdr_white" })
        );
        p.basic_hdr_white = 100.0;
        assert_eq!(
            LumetriColorGrade::new(p, WS),
            Err(LumetriColorError::NonFinite { parameter: "white_balance" })
        );
        p.white_balance = [0.5; 4];
        p.temperature = f32::INFINITY;
        p.contrast = f32::NAN;
        assert_eq!(
            LumetriColorGrade::new(p, WS),
            Err(LumetriColorError::NonFinite { parameter: "temperature" })
        );
        p.temperature = 0.0;
        assert_eq!(
            LumetriColorGrade::new(p, WS),
            Err(LumetriColorError::NonFinite { parameter: "contrast" })
        );
        p.contrast = -150.001;
        assert_eq!(
            LumetriColorGrade::new(p, WS),
            Err(LumetriColorError::OutOfRange { parameter: "contrast" })
        );
        p.contrast = 0.0;
        p.white_balance = [1.1, 0.5, 0.5, 1.0];
        assert_eq!(
            LumetriColorGrade::new(p, WS),
            Err(LumetriColorError::OutOfRange { parameter: "white_balance" })
        );

        let endpoint = parameters_with(|endpoint| {
            endpoint.high_dynamic_range = true;
            endpoint.basic_hdr_white = LUMETRI_COLOR_MAX_HDR_WHITE;
            endpoint.white_balance = [1.0, 0.0, 1.0, 0.0];
            endpoint.temperature = LUMETRI_COLOR_MAX_TEMPERATURE;
            endpoint.tint = LUMETRI_COLOR_MIN_TEMPERATURE;
            endpoint.basic_saturation = LUMETRI_COLOR_MIN_SATURATION;
            endpoint.exposure = LUMETRI_COLOR_MAX_EXPOSURE;
            endpoint.contrast = LUMETRI_COLOR_MAX_TONE;
            endpoint.highlights = LUMETRI_COLOR_MIN_TONE;
            endpoint.shadows = LUMETRI_COLOR_MAX_TONE;
            endpoint.whites = LUMETRI_COLOR_MIN_TONE;
            endpoint.blacks = LUMETRI_COLOR_MAX_TONE;
            endpoint.hdr_specular = LUMETRI_COLOR_MIN_TONE;
        });
        assert!(
            LumetriColorGrade::new(endpoint, WS).is_ok(),
            "all inclusive endpoints must validate"
        );
        assert_eq!(endpoint.basic_hdr_white, 1000.0);
        assert_eq!(endpoint.exposure, 7.0);

        // Stage B validation follows the same schema-order, fail-closed
        // contract: non-finite before range within each control, in schema
        // order across controls, with inclusive endpoints accepted.
        let stage_b_nonfinite: [(&'static str, ParameterMutation); 6] = [
            ("look_intensity", |p| p.look_intensity = f32::NAN),
            ("faded_film", |p| p.faded_film = f32::INFINITY),
            ("creative_sharpen", |p| {
                p.creative_sharpen = f32::NEG_INFINITY
            }),
            ("vibrance", |p| p.vibrance = f32::NAN),
            ("creative_saturation", |p| {
                p.creative_saturation = f32::INFINITY
            }),
            ("tint_balance", |p| p.tint_balance = f32::NAN),
        ];
        for (parameter, mutate) in stage_b_nonfinite {
            assert_eq!(
                LumetriColorGrade::new(parameters_with(mutate), WS),
                Err(LumetriColorError::NonFinite { parameter })
            );
        }
        let stage_b_out_of_range: [(&'static str, ParameterMutation); 12] = [
            ("look_intensity", |p| p.look_intensity = -0.1),
            ("look_intensity", |p| p.look_intensity = 200.1),
            ("faded_film", |p| p.faded_film = -0.1),
            ("faded_film", |p| p.faded_film = 150.1),
            ("creative_sharpen", |p| p.creative_sharpen = -100.1),
            ("creative_sharpen", |p| p.creative_sharpen = 100.1),
            ("vibrance", |p| p.vibrance = -100.1),
            ("vibrance", |p| p.vibrance = 100.1),
            ("creative_saturation", |p| p.creative_saturation = -0.1),
            ("creative_saturation", |p| p.creative_saturation = 300.1),
            ("tint_balance", |p| p.tint_balance = -150.1),
            ("tint_balance", |p| p.tint_balance = 150.1),
        ];
        for (parameter, mutate) in stage_b_out_of_range {
            assert_eq!(
                LumetriColorGrade::new(parameters_with(mutate), WS),
                Err(LumetriColorError::OutOfRange { parameter })
            );
        }
        // A later Stage A error wins over any Stage B error; within Stage B,
        // earlier controls win over later ones.
        let stage_a_first = parameters_with(|p| {
            p.look_intensity = f32::NAN;
            p.contrast = 150.1;
        });
        assert_eq!(
            LumetriColorGrade::new(stage_a_first, WS),
            Err(LumetriColorError::OutOfRange { parameter: "contrast" })
        );
        let stage_b_order = parameters_with(|p| {
            p.look_intensity = f32::NAN;
            p.faded_film = f32::NAN;
        });
        assert_eq!(
            LumetriColorGrade::new(stage_b_order, WS),
            Err(LumetriColorError::NonFinite { parameter: "look_intensity" })
        );
        let stage_b_order_late = parameters_with(|p| {
            p.creative_sharpen = f32::INFINITY;
            p.creative_saturation = -1.0;
        });
        assert_eq!(
            LumetriColorGrade::new(stage_b_order_late, WS),
            Err(LumetriColorError::NonFinite { parameter: "creative_sharpen" })
        );
        let stage_b_endpoint = parameters_with(|endpoint| {
            endpoint.look = LumetriColorLook::TealOrange;
            endpoint.look_intensity = LUMETRI_COLOR_MAX_LOOK_INTENSITY;
            endpoint.faded_film = LUMETRI_COLOR_MAX_FADED_FILM;
            endpoint.creative_sharpen = LUMETRI_COLOR_MIN_CREATIVE_SHARPEN;
            endpoint.vibrance = LUMETRI_COLOR_MIN_VIBRANCE;
            endpoint.creative_saturation = LUMETRI_COLOR_MAX_CREATIVE_SATURATION;
            endpoint.tint_balance = LUMETRI_COLOR_MIN_TINT_BALANCE;
        });
        let endpoint_grade = LumetriColorGrade::new(stage_b_endpoint, WS)
            .expect("all Stage B inclusive endpoints must validate");
        assert_eq!(endpoint_grade.parameters().look_intensity, 200.0);
        assert_eq!(endpoint_grade.parameters().faded_film, 150.0);
        assert_eq!(endpoint_grade.parameters().creative_sharpen, -100.0);
        assert_eq!(endpoint_grade.parameters().vibrance, -100.0);
        assert_eq!(endpoint_grade.parameters().creative_saturation, 300.0);
        assert_eq!(endpoint_grade.parameters().tint_balance, -150.0);
    }

    #[test]
    fn pixel_eligibility_nonfinite_inputs_and_intermediate_overflow_return_input_bits() {
        let default_grade = LumetriColorGrade::default();
        for pixel in [
            [0.8_f32, 0.2, 0.1, 0.0],
            [f32::NAN, 0.2, 0.3, 1.0],
            [0.2, f32::INFINITY, 0.3, 1.0],
            [0.2, 0.3, f32::NEG_INFINITY, 1.0],
            [0.8, 0.2, 0.1, f32::NAN],
            [0.8, 0.2, 0.1, -0.25],
            [2.0, -0.25, 0.5, 1.0],
        ] {
            assert_eq!(
                bits4(default_grade.apply_pixel(pixel)),
                bits4(pixel),
                "the default identity must preserve every input bit"
            );
        }
        for rgb in [
            [2.0_f32, -0.25, 0.5],
            [f32::NAN, 0.2, 0.3],
            [0.0, -0.0, 0.5],
        ] {
            assert_eq!(bits3(default_grade.apply_rgb(rgb)), bits3(rgb));
        }

        let active = LumetriColorGrade::new(active_parameters(), WS).expect("active grade");
        let ineligible = [
            [0.8_f32, 0.2, 0.1, 0.0],
            [0.8, 0.2, 0.1, -0.25],
            [0.8, 0.2, 0.1, f32::NAN],
            [f32::NAN, 0.2, 0.3, 1.0],
            [0.2, f32::INFINITY, 0.3, 1.0],
            [0.2, 0.3, f32::NEG_INFINITY, 1.0],
        ];
        for pixel in ineligible {
            assert_eq!(
                bits4(active.apply_pixel(pixel)),
                bits4(pixel),
                "an ineligible pixel must be returned bit-for-bit"
            );
        }
        let tiny = [0.8_f32, 0.2, 0.1, 0.000_001];
        let tiny_out = active.apply_pixel(tiny);
        assert_eq!(tiny_out[3].to_bits(), tiny[3].to_bits());
        assert_ne!(
            bits3([tiny_out[0], tiny_out[1], tiny_out[2]]),
            bits3([0.8, 0.2, 0.1])
        );
        let extended = [2.0_f32, -0.1, 0.5, 1.0];
        let expected = active.apply_rgb([2.0, -0.1, 0.5]);
        assert_eq!(
            bits4(active.apply_pixel(extended)),
            [
                expected[0].to_bits(),
                expected[1].to_bits(),
                expected[2].to_bits(),
                1.0_f32.to_bits()
            ],
            "finite extended/negative RGB is processed without clamping; alpha preserved"
        );
        // Non-finite RGB through apply_rgb is returned bit-for-bit.
        for rgb in [
            [f32::NAN, 0.2, 0.3],
            [0.2, f32::INFINITY, 0.3],
            [0.2, 0.3, f32::NEG_INFINITY],
        ] {
            assert_eq!(bits3(active.apply_rgb(rgb)), bits3(rgb));
        }

        // Exposure +7 on a finite huge sample overflows to infinity and must
        // restore the complete original RGB instead of publishing infinities.
        let hot = grade(|p| p.exposure = 7.0);
        let huge = [3.0e38_f32, 2.0e38, 1.0e38];
        assert_eq!(
            bits3(hot.apply_rgb(huge)),
            bits3(huge),
            "exposure overflow restores original"
        );
        assert!(huge.iter().all(|value| value.is_finite()));
        // HDR Y*100 overflows for a finite huge sample; the tone stage returns
        // the original bits rather than a partially processed value.
        let hdr = grade(|p| {
            p.high_dynamic_range = true;
            p.basic_hdr_white = 200.0;
            p.contrast = 10.0;
        });
        assert_eq!(
            bits3(hdr.apply_rgb(huge)),
            bits3(huge),
            "tone overflow restores original"
        );
        assert_eq!(
            bits4(hdr.apply_pixel([huge[0], huge[1], huge[2], 0.5])),
            [
                huge[0].to_bits(),
                huge[1].to_bits(),
                huge[2].to_bits(),
                0.5_f32.to_bits()
            ]
        );
    }

    #[test]
    fn frame_helper_and_controlled_kernel_validate_extents_poll_checkpoints_and_match() {
        let active = LumetriColorGrade::new(active_parameters(), WS).expect("active grade");
        let point_only = grade(|p| p.creative_sharpen = 0.0);
        assert!(active.uses_spatial_sharpen());
        assert!(!point_only.uses_spatial_sharpen());
        let pixels = vec![
            [0.8_f32, 0.2, 0.1, 1.0],
            [0.2, 0.4, 0.6, 0.0],
            [2.0, -0.1, 0.5, 0.25],
            [0.3, 0.1, 0.9, 0.5],
        ];
        // A point-only grade (including every Stage A-only grade) still equals
        // the per-pixel entry on a multi-pixel frame and allocates no scratch.
        let mut point_frame = pixels.clone();
        assert!(lumetri_color_frame_f32(&mut point_frame, 2, 2, &point_only));
        for (source, actual) in pixels.iter().zip(point_frame.iter()) {
            assert_eq!(bits4(*actual), bits4(point_only.apply_pixel(*source)));
        }
        // The spatial sharpen grade equals the controlled kernel and preserves
        // every alpha bit. It does not equal the 1x1 per-pixel entry because
        // its neighbours matter.
        let mut frame = pixels.clone();
        assert!(lumetri_color_frame_f32(&mut frame, 2, 2, &active));
        let mut controlled_frame = pixels.clone();
        apply_lumetri_color_rgba_f32_controlled(&mut controlled_frame, 2, 2, &active, &mut || {
            Ok::<(), std::convert::Infallible>(())
        })
        .expect("spatial controlled run");
        assert_eq!(frame, controlled_frame);
        for (source, actual) in pixels.iter().zip(frame.iter()) {
            assert_eq!(actual[3].to_bits(), source[3].to_bits());
        }
        assert_ne!(
            bits4(frame[0]),
            bits4(active.apply_pixel(pixels[0])),
            "the 3x3 pass must use a multi-pixel neighbourhood on an eligible corner"
        );
        let mut untouched = pixels.clone();
        let before = untouched.clone();
        assert!(!lumetri_color_frame_f32(&mut untouched, 0, 2, &active));
        assert!(!lumetri_color_frame_f32(&mut untouched, 2, 0, &active));
        assert!(!lumetri_color_frame_f32(&mut untouched, 3, 2, &active));
        assert!(!lumetri_color_frame_f32(
            &mut untouched,
            usize::MAX,
            2,
            &active
        ));
        assert_eq!(untouched, before);

        // apply_frame is the one-row convenience wrapper: for a point-only
        // grade it matches the 2x2 pixelwise result; for the spatial grade it
        // runs the real 1-row 3x3 window (four columns, no vertical neighbours).
        let mut row = pixels.clone();
        point_only.apply_frame(&mut row);
        assert_eq!(row, point_frame);
        let mut spatial_row = pixels.clone();
        active.apply_frame(&mut spatial_row);
        let mut spatial_row_expected = pixels.clone();
        apply_lumetri_color_rgba_f32_controlled(
            &mut spatial_row_expected,
            4,
            1,
            &active,
            &mut || Ok::<(), std::convert::Infallible>(()),
        )
        .expect("1-row spatial controlled run");
        assert_eq!(spatial_row, spatial_row_expected);

        let mut small = vec![[0.1_f32, 0.2, 0.3, 1.0]; 3];
        let mut infallible = || Ok::<(), std::convert::Infallible>(());
        assert_eq!(
            apply_lumetri_color_rgba_f32_controlled(&mut small, 2, 2, &active, &mut infallible),
            Err(LumetriColorExecutionError::FrameTooSmall { expected: 4, actual: 3 })
        );
        assert_eq!(
            apply_lumetri_color_rgba_f32_controlled(
                &mut small,
                usize::MAX,
                2,
                &active,
                &mut infallible
            ),
            Err(LumetriColorExecutionError::ExtentOverflow)
        );
        let mut zero = Vec::new();
        assert!(
            apply_lumetri_color_rgba_f32_controlled(&mut zero, 0, 3, &active, &mut infallible)
                .is_ok()
        );

        // Entry checkpoint cancellation.
        let mut cancel_entry = pixels.clone();
        let before = cancel_entry.clone();
        let mut calls = 0usize;
        let result =
            apply_lumetri_color_rgba_f32_controlled(&mut cancel_entry, 2, 2, &active, &mut || {
                calls += 1;
                Err("entry cancel")
            });
        assert_eq!(
            result,
            Err(LumetriColorExecutionError::Checkpoint("entry cancel"))
        );
        assert_eq!(calls, 1);
        assert_eq!(
            cancel_entry, before,
            "entry cancellation must happen before any write"
        );

        // A chunk-boundary cancellation in the spatial path's scratch-fill
        // pass: entry + first point chunk + cancelled second point chunk.
        let large = vec![[0.8_f32, 0.2, 0.1, 1.0]; 5_000];
        let mut cancelled = large.clone();
        let mut calls = 0usize;
        let result =
            apply_lumetri_color_rgba_f32_controlled(&mut cancelled, 100, 50, &active, &mut || {
                calls += 1;
                if calls >= 3 {
                    Err("chunk cancel")
                } else {
                    Ok(())
                }
            });
        assert_eq!(
            result,
            Err(LumetriColorExecutionError::Checkpoint("chunk cancel"))
        );
        assert_eq!(calls, 3);
        // A non-cancelled spatial run polls entry + two point chunks + two
        // output chunks + final = six times and equals the frame helper.
        let mut controlled = large.clone();
        let mut calls = 0usize;
        apply_lumetri_color_rgba_f32_controlled(&mut controlled, 100, 50, &active, &mut || {
            calls += 1;
            Ok::<(), &'static str>(())
        })
        .expect("non-cancelled run");
        assert_eq!(
            calls, 6,
            "spatial: entry + 2 scratch chunks + 2 output chunks + final"
        );
        let mut helper = large.clone();
        assert!(lumetri_color_frame_f32(&mut helper, 100, 50, &active));
        assert_eq!(controlled, helper);
        // The point-only path keeps the Stage A cadence (four polls) and has no
        // second spatial pass.
        let mut point_controlled = large.clone();
        let mut point_calls = 0usize;
        apply_lumetri_color_rgba_f32_controlled(
            &mut point_controlled,
            100,
            50,
            &point_only,
            &mut || {
                point_calls += 1;
                Ok::<(), &'static str>(())
            },
        )
        .expect("point-only controlled run");
        assert_eq!(
            point_calls, 4,
            "point-only: entry + two 4096 chunks + final"
        );
        let mut point_helper = large.clone();
        assert!(lumetri_color_frame_f32(
            &mut point_helper,
            100,
            50,
            &point_only
        ));
        assert_eq!(point_controlled, point_helper);
    }

    #[test]
    fn hash_state_and_fingerprint_cover_controls_and_working_space_but_not_color_alpha() {
        #[derive(Default)]
        struct Recording {
            bytes: Vec<u8>,
        }
        impl Hasher for Recording {
            fn finish(&self) -> u64 {
                0
            }
            fn write(&mut self, bytes: &[u8]) {
                self.bytes.extend_from_slice(bytes);
            }
        }
        fn state_bytes(grade: &LumetriColorGrade) -> Vec<u8> {
            let mut hasher = Recording::default();
            grade.hash_state(&mut hasher);
            hasher.bytes
        }

        let base_parameters = active_parameters();
        let base = LumetriColorGrade::new(base_parameters, WS).expect("base");
        let bytes = state_bytes(&base);
        assert_eq!(
            bytes.len(),
            94,
            "bool + look byte + 20 f32 words + 3 luminance words; no tag"
        );
        assert_eq!(
            bytes[0], 1,
            "Bool is one byte 1; the op writes tag 204 before this stream"
        );
        assert_eq!(
            bytes[57], 1,
            "Look WarmFilm is enum index 1 after the thirteen Stage A controls; the op writes tag 204 before this stream"
        );
        let mut op_hasher = Recording::default();
        EffectRenderOp::LumetriColor { grade: base }.hash_signature(&mut op_hasher);
        assert_eq!(op_hasher.bytes[0], 204);
        assert_eq!(&op_hasher.bytes[1..], bytes.as_slice());

        // Stored Color alpha is ignored by the hash streams and fingerprint.
        let mut alpha_parameters = base_parameters;
        alpha_parameters.white_balance[3] = 0.25;
        let alpha = LumetriColorGrade::new(alpha_parameters, WS).expect("alpha grade");
        assert_ne!(alpha, base);
        assert_eq!(state_bytes(&alpha), bytes);
        assert_eq!(alpha.semantic_fingerprint(), base.semantic_fingerprint());

        // Working-space luminance changes both streams.
        let other_space = LumetriColorGrade::new(base_parameters, WorkingColorSpace::LinearRec2020)
            .expect("other space");
        assert_ne!(state_bytes(&other_space), bytes);
        assert_ne!(
            other_space.semantic_fingerprint(),
            base.semantic_fingerprint()
        );

        // Changing any one of the twenty controls changes the hash state and
        // the fingerprint (white_balance is exercised through RGB, alpha is not).
        let variants: [fn(&mut LumetriColorParameters); 22] = [
            |p| p.high_dynamic_range = false,
            |p| p.basic_hdr_white = 350.0,
            |p| p.white_balance[0] = 0.8,
            |p| p.white_balance[1] = 0.75,
            |p| p.white_balance[2] = 0.65,
            |p| p.temperature = 10.0,
            |p| p.tint = 10.0,
            |p| p.basic_saturation = 150.0,
            |p| p.exposure = 0.7,
            |p| p.contrast = 40.0,
            |p| p.highlights = 30.0,
            |p| p.shadows = 10.0,
            |p| p.whites = 25.0,
            |p| p.blacks = 0.0,
            |p| p.hdr_specular = 70.0,
            |p| p.look = LumetriColorLook::TealOrange,
            |p| p.look_intensity = 50.0,
            |p| p.faded_film = 30.0,
            |p| p.creative_sharpen = 60.0,
            |p| p.vibrance = 10.0,
            |p| p.creative_saturation = 90.0,
            |p| p.tint_balance = 30.0,
        ];
        for mutate in variants {
            let mut parameters = base_parameters;
            mutate(&mut parameters);
            let variant = LumetriColorGrade::new(parameters, WS).expect("variant");
            assert_ne!(
                state_bytes(&variant),
                bytes,
                "control change must alter hash_state"
            );
            assert_ne!(
                variant.semantic_fingerprint(),
                base.semantic_fingerprint(),
                "control change must alter the fingerprint"
            );
        }
        // Every one of the eight Look option keys yields a distinct hash stream
        // and fingerprint against the others (not just against the base).
        let mut look_streams = Vec::new();
        let mut look_fingerprints = Vec::new();
        for look in [
            LumetriColorLook::None,
            LumetriColorLook::WarmFilm,
            LumetriColorLook::CoolFilm,
            LumetriColorLook::FadedMatte,
            LumetriColorLook::HighContrast,
            LumetriColorLook::BleachBypass,
            LumetriColorLook::Monochrome,
            LumetriColorLook::TealOrange,
        ] {
            let mut parameters = base_parameters;
            parameters.look = look;
            let look_grade = LumetriColorGrade::new(parameters, WS).expect("valid look");
            let stream = state_bytes(&look_grade);
            let fingerprint = look_grade.semantic_fingerprint();
            assert!(
                !look_streams.contains(&stream),
                "look {} must have a distinct hash stream",
                look.key()
            );
            assert!(
                !look_fingerprints.contains(&fingerprint),
                "look {} must have a distinct fingerprint",
                look.key()
            );
            look_streams.push(stream);
            look_fingerprints.push(fingerprint);
        }
        assert_eq!(look_streams.len(), 8);
        assert_eq!(base.semantic_fingerprint().len(), 32);
        assert_eq!(base.semantic_fingerprint(), base.semantic_fingerprint());

        // Negative zero canonicalises to the same hash stream.
        let positive = parameters_with(|p| {
            p.white_balance = [0.0; 4];
            p.temperature = 0.0;
            p.look_intensity = 0.0;
            p.creative_saturation = 0.0;
        });
        let mut negative = positive;
        negative.white_balance = [-0.0; 4];
        negative.temperature = -0.0;
        negative.look_intensity = -0.0;
        negative.faded_film = -0.0;
        negative.creative_sharpen = -0.0;
        negative.vibrance = -0.0;
        negative.creative_saturation = -0.0;
        negative.tint_balance = -0.0;
        assert!(negative.look_intensity.is_sign_negative());
        assert!(negative.tint_balance.is_sign_negative());
        let positive_grade = LumetriColorGrade::new(positive, WS).expect("positive zero");
        let negative_grade = LumetriColorGrade::new(negative, WS).expect("negative zero");
        assert_eq!(positive_grade, negative_grade);
        assert_eq!(state_bytes(&positive_grade), state_bytes(&negative_grade));
        assert_eq!(
            positive_grade.semantic_fingerprint(),
            negative_grade.semantic_fingerprint()
        );
        for value in [
            positive_grade.parameters().look_intensity,
            positive_grade.parameters().faded_film,
            positive_grade.parameters().creative_sharpen,
            positive_grade.parameters().vibrance,
            positive_grade.parameters().creative_saturation,
            positive_grade.parameters().tint_balance,
        ] {
            assert_eq!(value.to_bits(), 0.0_f32.to_bits());
        }
    }

    #[test]
    fn frame_reference_reports_bad_dimensions_and_authorship_reason_is_parameter_named() {
        // Frame helper zero-dimension rejection is covered above; this test
        // pins the authored_validation_reason bridge used by the prepared gate.
        let node = EffectNode::with_defaults(EffectType::LumetriColor);
        assert_eq!(
            authored_validation_reason(&node),
            None,
            "a valid fresh bag has no override reason"
        );
        // An empty bag fails on the first schema-order parameter.
        let empty = EffectNode::new(EffectType::LumetriColor);
        let reason = authored_validation_reason(&empty).expect("missing parameter reason");
        assert!(
            reason.contains("high_dynamic_range"),
            "reason should name high_dynamic_range: {reason}"
        );
        // A different effect type yields no override.
        assert_eq!(
            authored_validation_reason(&EffectNode::with_defaults(EffectType::BasicCorrection)),
            None
        );
    }

    #[test]
    fn look_profile_table_pins_eight_clean_room_profiles_and_enum_keys() {
        let expected = [
            ("none", 0.0, 0.0, 0.0, 0.0, 0.0, 100.0, 0.0, 0.0),
            ("warm_film", 0.10, 30.0, 6.0, 15.0, 8.0, 106.0, 10.0, 6.0),
            ("cool_film", 0.05, -30.0, -4.0, 10.0, 0.0, 96.0, 8.0, -6.0),
            ("faded_matte", -0.05, 8.0, 0.0, -22.0, -8.0, 84.0, 45.0, 0.0),
            ("high_contrast", 0.0, 0.0, 0.0, 45.0, 6.0, 108.0, 0.0, 0.0),
            ("bleach_bypass", 0.05, -4.0, 0.0, 32.0, -5.0, 38.0, 6.0, 0.0),
            ("monochrome", 0.0, 0.0, 0.0, 15.0, 0.0, 0.0, 10.0, 0.0),
            ("teal_orange", 0.0, 10.0, -6.0, 12.0, 12.0, 108.0, 6.0, -5.0),
        ];
        assert_eq!(LUMETRI_COLOR_LOOK_KEYS.len(), 8);
        for (
            index,
            (key, exposure, temperature, tint, contrast, vibrance, saturation, faded, balance),
        ) in expected.into_iter().enumerate()
        {
            let look = LumetriColorLook::from_key(key).expect("known look key");
            assert_eq!(look.key(), key);
            assert_eq!(look.index() as usize, index);
            assert_eq!(LUMETRI_COLOR_LOOK_KEYS[index], key);
            assert_eq!(
                LumetriColorLook::from_key(LUMETRI_COLOR_LOOK_KEYS[index]),
                Some(look)
            );
            let profile = look.profile();
            assert_eq!(profile, LUMETRI_COLOR_LOOK_PROFILES[index], "{key}");
            assert_eq!(profile.exposure, exposure, "{key} exposure");
            assert_eq!(profile.temperature, temperature, "{key} temperature");
            assert_eq!(profile.tint, tint, "{key} tint");
            assert_eq!(profile.contrast, contrast, "{key} contrast");
            assert_eq!(profile.vibrance, vibrance, "{key} vibrance");
            assert_eq!(profile.saturation, saturation, "{key} saturation");
            assert_eq!(profile.faded_film, faded, "{key} faded film");
            assert_eq!(profile.tint_balance, balance, "{key} tint balance");
        }
        for unknown in ["", "none ", "WarmFilm", "adobe_noir", "SL", "fuji"] {
            assert_eq!(
                LumetriColorLook::from_key(unknown),
                None,
                "unknown look key {unknown:?} must fail closed"
            );
        }
        assert_eq!(LumetriColorLook::default(), LumetriColorLook::None);
        assert!(LumetriColorLook::None.profile().saturation == 100.0);
        assert!(LumetriColorLook::None.profile().exposure == 0.0);
        assert!(LumetriColorLook::None.profile().faded_film == 0.0);
    }

    #[test]
    fn stage_b_spatial_sharpen_uses_eligible_in_bounds_window_and_restores_overflow() {
        let sharpen_positive = grade(|p| p.creative_sharpen = 50.0);
        let sharpen_negative = grade(|p| p.creative_sharpen = -50.0);
        assert!(sharpen_positive.uses_spatial_sharpen());
        assert!(!grade(|p| p.creative_sharpen = 0.0).uses_spatial_sharpen());

        // 3x1 bright centre: equal-weight in-bounds window; positive sharpens
        // (centre 0.8 -> 1.0, edges 0.2 -> 0.05), negative softens (centre 0.6).
        let source = vec![
            [0.2_f32, 0.2, 0.2, 1.0],
            [0.8, 0.8, 0.8, 1.0],
            [0.2, 0.2, 0.2, 1.0],
        ];
        let mut positive = source.clone();
        assert!(lumetri_color_frame_f32(
            &mut positive,
            3,
            1,
            &sharpen_positive
        ));
        let centre_mean = (0.2_f32 + 0.8 + 0.2) / 3.0;
        assert!((positive[1][0] - (0.8_f32 + 0.5 * (0.8 - centre_mean))).abs() <= 1.0e-6);
        let edge_mean = (0.2_f32 + 0.8) / 2.0;
        assert!((positive[0][0] - (0.2_f32 + 0.5 * (0.2 - edge_mean))).abs() <= 1.0e-6);
        assert_eq!(positive[0][0], positive[2][0]);
        assert!(
            positive[1][0] > 0.8,
            "positive sharpen raises the bright centre"
        );
        let mut negative = source.clone();
        assert!(lumetri_color_frame_f32(
            &mut negative,
            3,
            1,
            &sharpen_negative
        ));
        assert!(
            negative[1][0] < 0.8,
            "negative sharpen lowers the bright centre"
        );
        for pixel in &negative {
            assert_eq!(pixel[3].to_bits(), 1.0_f32.to_bits());
        }

        // Neighbour eligibility: an ineligible bright right neighbour is not
        // included in the mean; an isolated eligible centre falls back to its
        // own value (mean == x), so sharpen is the identity there.
        let mixed = vec![
            [0.8_f32, 0.8, 0.8, 1.0],
            [0.4, 0.4, 0.4, 1.0],
            [0.8, 0.8, 0.8, 0.0],
        ];
        let mut eligible = mixed.clone();
        assert!(lumetri_color_frame_f32(
            &mut eligible,
            3,
            1,
            &sharpen_positive
        ));
        // Centre mean = (0.8 + 0.4)/2, not (0.8 + 0.4 + 0.8)/3.
        let expected = 0.4_f32 + 0.5 * (0.4 - (0.4_f32 + 0.8) / 2.0);
        assert!((eligible[1][0] - expected).abs() <= 1.0e-6);
        assert_eq!(bits4(eligible[2]), bits4(mixed[2]), "ineligible pixel bits");
        assert!(
            (eligible[1][0] - (0.4_f32 + 0.5 * (0.4 - (0.4_f32 + 0.8 + 0.8) / 3.0))).abs() > 1.0e-3,
            "including the hidden neighbour would give a different mean"
        );
        let isolated = vec![
            [0.8_f32, 0.2, 0.1, 0.0],
            [0.4, 0.4, 0.4, 1.0],
            [0.8, 0.2, 0.1, f32::NAN],
        ];
        let mut isolated_out = isolated.clone();
        assert!(lumetri_color_frame_f32(
            &mut isolated_out,
            3,
            1,
            &sharpen_positive
        ));
        assert_eq!(bits4(isolated_out[1]), bits4(isolated[1]));
        assert_eq!(bits4(isolated_out[0]), bits4(isolated[0]));
        assert_eq!(bits4(isolated_out[2]), bits4(isolated[2]));

        // A finite huge neighbour whose earlier look-extrapolation overflows
        // contributes its original RGB (not an infinity/NaN) to the mean; the
        // failed centre stays bit-exact original and other pixels stay finite.
        let overflow_grade = grade(|p| {
            p.look = LumetriColorLook::WarmFilm;
            p.look_intensity = 200.0;
            p.creative_sharpen = 50.0;
        });
        let huge = [3.0e38_f32, 2.0e38, 1.0e38];
        let frame = vec![
            [huge[0], huge[1], huge[2], 1.0],
            [0.4, 0.4, 0.4, 1.0],
            [0.3, 0.3, 0.3, 1.0],
        ];
        let mut overflow_out = frame.clone();
        assert!(lumetri_color_frame_f32(
            &mut overflow_out,
            3,
            1,
            &overflow_grade
        ));
        assert_eq!(bits4(overflow_out[0]), bits4(frame[0]));
        assert!(overflow_out[1].iter().all(|value| value.is_finite()));
        assert!(overflow_out[2].iter().all(|value| value.is_finite()));
        assert!(
            overflow_out[1][0] < 0.0,
            "the huge fallback neighbour must pull the sharpened centre negative: {:?}",
            overflow_out[1]
        );
    }
}
