//! COL-01 Integrated Color (`builtin.integrated_color`).
//!
//! Independent sections run in order from Basic Correction (including a
//! frozen input cube and optional measured levels) to Creative, Curves,
//! HDR Wheels, HSL Secondary and Vignette. The two middle sections reuse the
//! existing sampled curve and HDR grading operators on CPU and GPU.
//!
//! | # | key | type | default | hard range | step | unit |
//! |---:|---|---|---:|---|---:|---|
//! | 2 | `input_lut` | Resource | unbound | cube | — | — |
//! | 4 | `auto_balance_strength` | Float | 50 | 0..=100 | 0.1 | % |
//! | 50 | `auto_balance` | Bool | false | per-frame levels | — | — |
//! | — | `face_detection` | Bool | false | face-priority auto levels | — | — |
//! | — | `face_model` | Enum | yunet_2023 | offline model | — | — |
//! | — | `input_lut_space` | Enum | scene_linear | — | — | — |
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
//! | 24 | `hdr_range` above white | Float | `100` | `100..=10000` | `1` | Nits |
//! | 31 | `wheels_hdr_white` | Float | `100` | `100..=1000` | `1` | Nits |
//! | — | four wheel colours | Color | white | RGB/A `0..=1` | — | — |
//! | — | four wheel exposures | Float | `0` | `-4..=4` | `0.01` | Stops |
//! | 32 | `hsl_set_color` | Color | `0,0,0,a=1` | RGB/A `0..=1` | — | — |
//! | 33 | `hsl_add_color` | Color | `0,0,0,a=1` | RGB/A `0..=1` | — | — |
//! | 34 | `hsl_remove_color` | Color | `0,0,0,a=1` | RGB/A `0..=1` | — | — |
//! | 35 | `hsl_show_mask` | Bool | `false` | — | — | — |
//! | 36 | `hsl_invert_mask` | Bool | `false` | — | — | — |
//! | 37 | `hsl_denoise` | Float | `0` | `0..=100` | `0.1` | — |
//! | 38 | `hsl_blur` | Float | `0` | `0..=1000` | `0.1` | — |
//! | 39 | `hsl_correction_temperature` | Float | `0` | `-300..=300` | `0.1` | — |
//! | 40 | `hsl_correction_tint` | Float | `0` | `-300..=300` | `0.1` | — |
//! | 41 | `hsl_correction_contrast` | Float | `0` | `-150..=150` | `0.1` | — |
//! | 42 | `hsl_correction_sharpen` | Float | `0` | `-100..=100` | `0.1` | — |
//! | 43 | `hsl_correction_saturation` | Float | `100` | `0..=300` | `0.1` | Percent |
//! | 44 | `vignette_amount` | Float | `0` | `-5..=5` | `0.01` | — |
//! | 45 | `vignette_midpoint` | Float | `50` | `0..=100` | `0.1` | — |
//! | 46 | `vignette_roundness` | Float | `0` | `-100..=100` | `0.1` | — |
//! | 47 | `vignette_feather` | Float | `50` | `0..=100` | `0.1` | — |
//!
//! Switches, menus, curve editors and the input resource are static. The 35 Floats
//! and the eight Color rows are animatable. The workbook has no Brightness row:
//! row 10 is the single `contrast` control, with "Light" only a group caption.
//! The Look menu is the Mondrian clean-room eight-profile set (`none`,
//! `warm_film`, `cool_film`, `faded_matte`, `high_contrast`, `bleach_bypass`,
//! `monochrome`, `teal_orange`).
//!
//! Neutral curves and wheels keep both processing halves in the same grade.
//! Active curves precede the wheels in a single fusible point stage.
//! The input LUT runs before basic correction in its own processing space.
//! Face metering runs on the normalized image only when Auto Levels has
//! nonzero strength. It shares the frame histogram with ordinary metering.
//!
//! # Clean-room contract
//!
//! HDR operates on scalar luminance in working RGB. Transfer functions,
//! camera log decoding and display management belong to the color pipeline.
//! The eight Look profiles use Mondrian-authored constants. HSL Secondary
//! uses fixed key tolerances, median/box refinement and a correction map.
//! The vignette uses the explicit coordinate formula below.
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
//! - Stage C refines only eligible neighbours in in-bounds windows. A pixel
//!   whose Stage A/B intermediate is non-finite keeps its original bits; for
//!   the Stage C spatial passes it contributes its original RGB as the
//!   fallback value it would publish (the same rule as Stage B). Ineligible
//!   pixels (zero/non-positive/non-finite alpha or non-finite RGB) never enter
//!   a median, box blur or local-sharpen mean.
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
//!    table in [`IntegratedColorLook::profile`].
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
//! 11. **HSL key mask** (Stage C): the three Color rows are persistent key
//!     anchors, not host eyedropper actions. A colour is active iff
//!     `max(r,g,b) > 0`; all three defaults are inactive and select the whole
//!     frame (`m_raw = 1`). Pixel features come from the Stage A+B `pre` RGB
//!     clamped to `[0,1]`, converted to standard HSL `(h,s,l)`. For an active
//!     anchor `c` the similarity is brightness-only when the anchor is neutral
//!     (`s_c <= 1e-4`), zero when a chromatic anchor meets a neutral pixel, and
//!     otherwise the product of wrapped hue, saturation and lightness
//!     smoothstep windows (`0.04..0.10` turns hue, `0.12..0.30` for s and l).
//!     `set` gives the base, `add` takes the maximum, and an active `remove`
//!     multiplies the base (or `1 - K(remove)` when no set/add anchor is
//!     active); no active anchor yields `m_raw = 1`.
//! 12. **Mask refine**: `hsl_denoise` blends the pixel's `m_raw` with the
//!     median of its in-bounds eligible 3x3 window (`raw + (d/100)*(median -
//!     raw)`, exact skip at `0`). `hsl_blur` is a separable horizontal then
//!     vertical box mean of the mask (not a picture blur) with radius
//!     `ceil(hsl_blur/20)` clamped to `1..=50` px, weighted only by eligible
//!     neighbours and falling back to the centre when the window has none;
//!     the result is clamped to `[0,1]`. `hsl_invert_mask` then maps
//!     `m_eff = 1 - m2`; otherwise `m_eff = m2`. `hsl_show_mask` writes
//!     `[m_eff,m_eff,m_eff,x0.a]` for eligible pixels that reached Stage C and
//!     terminates, skipping local correction and vignette.
//! 13. **HSL correction**: the five correction controls are the Stage A
//!     temperature/tint gains, contrast gain (`t = Y/(Y+0.18)` when `Y > 0`),
//!     fixed-radius 3x3 eligible-neighbour sharpen and final saturation,
//!     evaluated on `pre` and the `pre`-derived mask (never the corrected
//!     pixel). The result is mixed as `pre + m_eff*(c - pre)`; `m_eff == 0`
//!     publishes `pre` exactly and `m_eff == 1` publishes `c` exactly. All
//!     five controls default to neutral and skip the local map.
//! 14. **Vignette** (last, after correction; exact skip at `amount == 0`):
//!     `u = ((px+0.5)/width)*2-1`, `v = ((py+0.5)/height)*2-1`,
//!     `r_c = sqrt(u^2+v^2)/sqrt(2)`, `r_r = max(|u|,|v|)`, `q = roundness/100`,
//!     `d = 0.5*((1-q)*r_r + (1+q)*r_c)`, `r0 = midpoint/100`,
//!     `wf = 0.5*(feather/100)`, `t = feather==0 ? (d>=r0?1:0) :
//!     smoothstep(r0-wf, r0+wf, d)` and
//!     `mult = (1-t) + t*exp2(0.5*amount)`; every RGB channel is multiplied
//!     (no clamp, alpha unchanged). Midpoint/roundness/feather alone are inert
//!     while amount is zero.
//!
//! `is_identity()` is true exactly when all effective controls are neutral:
//! default reference RGB (`G0`) with temperature/tint `0`, exposure `0`,
//! basic saturation `100`, all five tone controls `0`, and either HDR off or
//! `hdr_specular == 0`; and Stage B is neutral when `(look == none ||
//! look_intensity == 0)`, `faded_film == 0`, `creative_sharpen == 0`,
//! `vibrance == 0`, `creative_saturation == 100` and `tint_balance == 0`; and
//! Stage C is neutral when `!hsl_show_mask`, the five correction controls are
//! neutral (temperature/tint/contrast/sharpen `0`, saturation `100`) and
//! `vignette_amount == 0`. The HDR switch and `basic_hdr_white` alone (with
//! neutral tone controls and specular `0`), `look none` with any intensity, a
//! non-none `look` with intensity `0`, the three HSL anchor colours, refine
//! controls, invert mask, and midpoint/roundness/feather while their stages
//! are inert are therefore ignored by `is_identity()`, so changing them alone
//! neither emits an operation nor changes pixels.
//!
//! # Operation properties
//!
//! CPU and GPU Float32, deterministic, stateless, `CURRENT_FRAME`, FullFrame,
//! `GeneralDag`, hash/shape tag `204`, cost `12`, reserved upper bound of two
//! RGBA-f32 scratch frames. Point-only grades allocate no scratch. The spatial
//! path (`creative_sharpen`, effective HSL refine, or local sharpen) peaks at
//! eight f32 planes = two RGBA-f32 frame equivalents: Stage B's before-sharpen
//! scratch plus the `pre` scratch, then `pre` plus the mask raw/denoise/blur
//! work planes, then `pre`, the final mask and the local-correction q planes.
//! The device executes one spatial stage with a grade-specific pass plan.
//! RGBA8 execution still fails with `requires_float32`.

mod device;
pub use device::{ColorGradeControls, ColorGradePlan};
pub(crate) mod wheels;
pub use wheels::is_hdr_wheel_color;

use std::fmt;
use std::hash::{Hash, Hasher};

use mondrian_core::{PropertyValue, TimelineTime, WorkingColorSpace};
use sha2::{Digest, Sha256};

use crate::{EffectNode, EffectType};

/// The thirteen Stage A workbook controls in schema, workbook and hash order.
pub const INTEGRATED_COLOR_STAGE_A_PARAMETER_IDS: [&str; 13] = [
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
pub const INTEGRATED_COLOR_STAGE_B_PARAMETER_IDS: [&str; 7] = [
    "look",
    "look_intensity",
    "faded_film",
    "creative_sharpen",
    "vibrance",
    "creative_saturation",
    "tint_balance",
];

/// The sixteen Stage C HSL Secondary + Vignette controls in schema, workbook
/// and hash order.
pub const INTEGRATED_COLOR_STAGE_C_PARAMETER_IDS: [&str; 16] = [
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

/// All authoring controls in Inspector and processing order.
pub const INTEGRATED_COLOR_PARAMETER_IDS: [&str; 63] = [
    "basic_enabled",
    "input_lut",
    "input_lut_space",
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
    "auto_balance",
    "auto_balance_strength",
    "face_detection",
    "face_model",
    "creative_enabled",
    "look",
    "look_intensity",
    "faded_film",
    "creative_sharpen",
    "vibrance",
    "creative_saturation",
    "tint_balance",
    "curves_enabled",
    "hue_vs_saturation",
    "hue_vs_hue",
    "hue_vs_luma",
    "luma_vs_saturation",
    "saturation_vs_saturation",
    "wheels_enabled",
    "wheels_hdr_white",
    "hdr_range",
    "shadow_wheel",
    "shadow_exposure",
    "midtone_wheel",
    "midtone_exposure",
    "highlight_wheel",
    "highlight_exposure",
    "specular_wheel",
    "specular_exposure",
    "hsl_enabled",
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
    "vignette_enabled",
    "vignette_amount",
    "vignette_midpoint",
    "vignette_roundness",
    "vignette_feather",
];

/// The Stage A parameter group literal.
pub const INTEGRATED_COLOR_GROUP_BASIC: &str = "基本校正";
/// The Stage B parameter group literal.
pub const INTEGRATED_COLOR_GROUP_CREATIVE: &str = "创意";
/// Independent scene-linear HDR zone controls.
pub const INTEGRATED_COLOR_GROUP_WHEELS: &str = "HDR 色轮";
/// The Stage C HSL Secondary parameter group literal.
pub const INTEGRATED_COLOR_GROUP_HSL: &str = "HSL 辅助";
/// The Stage C Vignette parameter group literal.
pub const INTEGRATED_COLOR_GROUP_VIGNETTE: &str = "晕影";

/// The eight clean-room Look option keys in menu and hash order.
pub const INTEGRATED_COLOR_LOOK_KEYS: [&str; 8] = [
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
pub const INTEGRATED_COLOR_DEFAULT_GRAY: f32 = 192.0 / 255.0;
/// The tone-contrast pivot (`18%` scene gray).
pub const INTEGRATED_COLOR_PIVOT: f32 = 0.18;
/// Default HDR white point in nits (workbook row 3).
pub const INTEGRATED_COLOR_DEFAULT_HDR_WHITE: f32 = 100.0;
/// Inclusive lower bound of the HDR white point.
pub const INTEGRATED_COLOR_MIN_HDR_WHITE: f32 = 100.0;
/// Inclusive upper bound of the HDR white point.
pub const INTEGRATED_COLOR_MAX_HDR_WHITE: f32 = 1000.0;
/// Inclusive lower bound of temperature and tint.
pub const INTEGRATED_COLOR_MIN_TEMPERATURE: f32 = -300.0;
/// Inclusive upper bound of temperature and tint.
pub const INTEGRATED_COLOR_MAX_TEMPERATURE: f32 = 300.0;
/// Workbook default basic saturation (`100` = neutral).
pub const INTEGRATED_COLOR_DEFAULT_SATURATION: f32 = 100.0;
/// Inclusive lower bound of basic saturation.
pub const INTEGRATED_COLOR_MIN_SATURATION: f32 = 0.0;
/// Inclusive upper bound of basic saturation.
pub const INTEGRATED_COLOR_MAX_SATURATION: f32 = 300.0;
/// Inclusive lower bound of exposure (stops).
pub const INTEGRATED_COLOR_MIN_EXPOSURE: f32 = -7.0;
/// Inclusive upper bound of exposure (stops).
pub const INTEGRATED_COLOR_MAX_EXPOSURE: f32 = 7.0;
/// Inclusive lower bound of contrast, highlights, shadows, whites, blacks and
/// HDR specular.
pub const INTEGRATED_COLOR_MIN_TONE: f32 = -150.0;
/// Inclusive upper bound of contrast, highlights, shadows, whites, blacks and
/// HDR specular.
pub const INTEGRATED_COLOR_MAX_TONE: f32 = 150.0;
/// Workbook default Look intensity (`100` = full look).
pub const INTEGRATED_COLOR_DEFAULT_LOOK_INTENSITY: f32 = 100.0;
/// Inclusive lower bound of Look intensity.
pub const INTEGRATED_COLOR_MIN_LOOK_INTENSITY: f32 = 0.0;
/// Inclusive upper bound of Look intensity.
pub const INTEGRATED_COLOR_MAX_LOOK_INTENSITY: f32 = 200.0;
/// Inclusive lower bound of faded film.
pub const INTEGRATED_COLOR_MIN_FADED_FILM: f32 = 0.0;
/// Inclusive upper bound of faded film.
pub const INTEGRATED_COLOR_MAX_FADED_FILM: f32 = 150.0;
/// Inclusive lower bound of creative sharpen.
pub const INTEGRATED_COLOR_MIN_CREATIVE_SHARPEN: f32 = -100.0;
/// Inclusive upper bound of creative sharpen.
pub const INTEGRATED_COLOR_MAX_CREATIVE_SHARPEN: f32 = 100.0;
/// Inclusive lower bound of vibrance.
pub const INTEGRATED_COLOR_MIN_VIBRANCE: f32 = -100.0;
/// Inclusive upper bound of vibrance.
pub const INTEGRATED_COLOR_MAX_VIBRANCE: f32 = 100.0;
/// Workbook default creative saturation (`100` = neutral).
pub const INTEGRATED_COLOR_DEFAULT_CREATIVE_SATURATION: f32 = 100.0;
/// Inclusive lower bound of creative saturation.
pub const INTEGRATED_COLOR_MIN_CREATIVE_SATURATION: f32 = 0.0;
/// Inclusive upper bound of creative saturation.
pub const INTEGRATED_COLOR_MAX_CREATIVE_SATURATION: f32 = 300.0;
/// Inclusive lower bound of tint balance.
pub const INTEGRATED_COLOR_MIN_TINT_BALANCE: f32 = -150.0;
/// Inclusive upper bound of tint balance.
pub const INTEGRATED_COLOR_MAX_TINT_BALANCE: f32 = 150.0;
/// Inclusive lower bound of HSL denoise.
pub const INTEGRATED_COLOR_MIN_HSL_DENOISE: f32 = 0.0;
/// Inclusive upper bound of HSL denoise.
pub const INTEGRATED_COLOR_MAX_HSL_DENOISE: f32 = 100.0;
/// Inclusive lower bound of HSL blur.
pub const INTEGRATED_COLOR_MIN_HSL_BLUR: f32 = 0.0;
/// Inclusive upper bound of HSL blur.
pub const INTEGRATED_COLOR_MAX_HSL_BLUR: f32 = 1000.0;
/// Inclusive lower bound of vignette amount.
pub const INTEGRATED_COLOR_MIN_VIGNETTE_AMOUNT: f32 = -5.0;
/// Inclusive upper bound of vignette amount.
pub const INTEGRATED_COLOR_MAX_VIGNETTE_AMOUNT: f32 = 5.0;
/// Workbook default vignette midpoint (`50`, in percent).
pub const INTEGRATED_COLOR_DEFAULT_VIGNETTE_MIDPOINT: f32 = 50.0;
/// Inclusive lower bound of vignette midpoint.
pub const INTEGRATED_COLOR_MIN_VIGNETTE_MIDPOINT: f32 = 0.0;
/// Inclusive upper bound of vignette midpoint.
pub const INTEGRATED_COLOR_MAX_VIGNETTE_MIDPOINT: f32 = 100.0;
/// Inclusive lower bound of vignette roundness.
pub const INTEGRATED_COLOR_MIN_VIGNETTE_ROUNDNESS: f32 = -100.0;
/// Inclusive upper bound of vignette roundness.
pub const INTEGRATED_COLOR_MAX_VIGNETTE_ROUNDNESS: f32 = 100.0;
/// Workbook default vignette feather (`50`, in percent).
pub const INTEGRATED_COLOR_DEFAULT_VIGNETTE_FEATHER: f32 = 50.0;
/// Inclusive lower bound of vignette feather.
pub const INTEGRATED_COLOR_MIN_VIGNETTE_FEATHER: f32 = 0.0;
/// Inclusive upper bound of vignette feather.
pub const INTEGRATED_COLOR_MAX_VIGNETTE_FEATHER: f32 = 100.0;

/// Fixed incremental scalar cost of the multi-stage grade.
pub const INTEGRATED_COLOR_ESTIMATED_COST: u32 = 12;
/// Reserved upper bound of frame-sized scratch owned by the operation. The
/// point-only paths allocate none; the spatial path peaks at eight f32 planes
/// (two RGBA-f32 equivalents), exactly this declared ceiling.
pub const INTEGRATED_COLOR_MAX_SCRATCH_FRAMES: usize = 2;

/// Semantic fingerprint domain separator.
pub const INTEGRATED_COLOR_FINGERPRINT_DOMAIN: &[u8] = b"mondrian.integrated-color.v1";

/// One Look menu profile, expressed as constants for the Stage B operations.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IntegratedColorLookProfile {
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
/// design table.
pub const INTEGRATED_COLOR_LOOK_PROFILES: [IntegratedColorLookProfile; 8] = [
    IntegratedColorLookProfile {
        exposure: 0.0,
        temperature: 0.0,
        tint: 0.0,
        contrast: 0.0,
        vibrance: 0.0,
        saturation: 100.0,
        faded_film: 0.0,
        tint_balance: 0.0,
    },
    IntegratedColorLookProfile {
        exposure: 0.10,
        temperature: 30.0,
        tint: 6.0,
        contrast: 15.0,
        vibrance: 8.0,
        saturation: 106.0,
        faded_film: 10.0,
        tint_balance: 6.0,
    },
    IntegratedColorLookProfile {
        exposure: 0.05,
        temperature: -30.0,
        tint: -4.0,
        contrast: 10.0,
        vibrance: 0.0,
        saturation: 96.0,
        faded_film: 8.0,
        tint_balance: -6.0,
    },
    IntegratedColorLookProfile {
        exposure: -0.05,
        temperature: 8.0,
        tint: 0.0,
        contrast: -22.0,
        vibrance: -8.0,
        saturation: 84.0,
        faded_film: 45.0,
        tint_balance: 0.0,
    },
    IntegratedColorLookProfile {
        exposure: 0.0,
        temperature: 0.0,
        tint: 0.0,
        contrast: 45.0,
        vibrance: 6.0,
        saturation: 108.0,
        faded_film: 0.0,
        tint_balance: 0.0,
    },
    IntegratedColorLookProfile {
        exposure: 0.05,
        temperature: -4.0,
        tint: 0.0,
        contrast: 32.0,
        vibrance: -5.0,
        saturation: 38.0,
        faded_film: 6.0,
        tint_balance: 0.0,
    },
    IntegratedColorLookProfile {
        exposure: 0.0,
        temperature: 0.0,
        tint: 0.0,
        contrast: 15.0,
        vibrance: 0.0,
        saturation: 0.0,
        faded_film: 10.0,
        tint_balance: 0.0,
    },
    IntegratedColorLookProfile {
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
pub enum IntegratedColorLook {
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

impl IntegratedColorLook {
    /// The authored enum key, identical to the FTL option suffix.
    #[must_use]
    pub const fn key(self) -> &'static str {
        INTEGRATED_COLOR_LOOK_KEYS[self.index() as usize]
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
    pub const fn profile(self) -> IntegratedColorLookProfile {
        INTEGRATED_COLOR_LOOK_PROFILES[self.index() as usize]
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

fn temperature_gains(temperature: f32, tint: f32) -> [f32; 3] {
    let u = temperature / 300.0;
    let v = tint / 300.0;
    [
        exp2(0.5 * u + 0.25 * v),
        exp2(-0.5 * v),
        exp2(-0.5 * u + 0.25 * v),
    ]
}

fn balance_gains(tint: f32) -> [f32; 3] {
    let u = tint / 150.0;
    let outer = exp2(0.25 * u);
    [outer, exp2(-0.5 * u), outer]
}

/// Green/magenta tint-balance primitive. `tint == 0` is an exact skip.
fn tint_balance_value(rgb: [f32; 3], tint: f32) -> Option<[f32; 3]> {
    if tint == 0.0 {
        return Some(rgb);
    }
    let [red_gain, green_gain, blue_gain] = balance_gains(tint);
    let out = [rgb[0] * red_gain, rgb[1] * green_gain, rgb[2] * blue_gain];
    all_finite(out).then_some(out)
}

/// One clean-room Look grade (`look_graded`) over the disclosed primitives in
/// fixed order: temperature/tint gains -> exposure -> SDR contrast tone gain ->
/// faded film -> vibrance + saturation -> tint balance. This helper does not
/// include the `look_intensity` mix; the caller performs that.
fn look_graded_value(
    rgb: [f32; 3],
    profile: IntegratedColorLookProfile,
    luminance: [f32; 3],
) -> Option<[f32; 3]> {
    let mut x = rgb;
    if profile.temperature != 0.0 || profile.tint != 0.0 {
        let [red_gain, green_gain, blue_gain] =
            temperature_gains(profile.temperature, profile.tint);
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
            let t = y / (y + INTEGRATED_COLOR_PIVOT);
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

/// Neutral-anchor / neutral-pixel saturation threshold of the HSL key contract.
const INTEGRATED_COLOR_HSL_NEUTRAL_SATURATION: f32 = 1.0e-4;
/// Active-anchor threshold: any positive RGB channel makes a Color anchor active.
const INTEGRATED_COLOR_HSL_ANCHOR_ACTIVE_EPSILON: f32 = 0.0;

/// Standard HSL `(h turns, s, l)` of an RGB triple clamped to `[0,1]`.
///
/// Neutral triples carry hue `0` and saturation `0`; chromatic triples use the
/// standard `(max-min)/(1-|2l-1|)` saturation. The function is total over
/// finite RGB because the contract clamps first.
fn hsl_triplet(rgb: [f32; 3]) -> (f32, f32, f32) {
    let clamped = [
        rgb[0].clamp(0.0, 1.0),
        rgb[1].clamp(0.0, 1.0),
        rgb[2].clamp(0.0, 1.0),
    ];
    let (high, low) = crate::hsl_space::extremes(clamped);
    let chroma = high - low;
    let lightness = 0.5 * (high + low);
    if chroma <= 0.0 {
        return (0.0, 0.0, lightness);
    }
    let hue = crate::hsl_space::hue_turns(clamped, high, chroma);
    let range = 1.0 - (2.0 * lightness - 1.0).abs();
    let saturation = if range > 0.0 { chroma / range } else { 0.0 };
    (hue, saturation, lightness)
}

/// Whether a stored Color anchor is active: `max(r,g,b) > 0`.
fn hsl_anchor_is_active(anchor: [f32; 4]) -> bool {
    anchor[0].max(anchor[1]).max(anchor[2]) > INTEGRATED_COLOR_HSL_ANCHOR_ACTIVE_EPSILON
}

/// Similarity `K(p, c)` in `[0,1]` between a clamped RGB sample and an active
/// anchor colour, per the disclosed fixed-tolerance clean-room contract.
fn hsl_key_similarity(sample: [f32; 3], anchor: [f32; 3]) -> f32 {
    let (h_p, s_p, l_p) = hsl_triplet(sample);
    let (h_c, s_c, l_c) = hsl_triplet(anchor);
    if s_c <= INTEGRATED_COLOR_HSL_NEUTRAL_SATURATION {
        return 1.0 - crate::hsl_space::smoothstep(0.12, 0.30, (l_p - l_c).abs());
    }
    if s_p <= INTEGRATED_COLOR_HSL_NEUTRAL_SATURATION {
        return 0.0;
    }
    let hue_key = 1.0
        - crate::hsl_space::smoothstep(0.04, 0.10, crate::hsl_space::hue_distance_turns(h_p, h_c));
    let saturation_key = 1.0 - crate::hsl_space::smoothstep(0.12, 0.30, (s_p - s_c).abs());
    let lightness_key = 1.0 - crate::hsl_space::smoothstep(0.12, 0.30, (l_p - l_c).abs());
    hue_key * saturation_key * lightness_key
}

/// Raw HSL key mask `m_raw` for one clamped RGB sample and the three anchors.
///
/// `set` seeds the base, `add` takes the elementwise maximum, and an active
/// `remove` multiplies by `1 - K(remove)` (or `1 - K(remove)` when only remove
/// is active). No active anchor selects the whole frame (`1`).
fn hsl_key_mask_value(parameters: &IntegratedColorParameters, rgb: [f32; 3]) -> f32 {
    let set_active = hsl_anchor_is_active(parameters.hsl_set_color);
    let add_active = hsl_anchor_is_active(parameters.hsl_add_color);
    let remove_active = hsl_anchor_is_active(parameters.hsl_remove_color);
    let mut base = 0.0_f32;
    let mut has_base = false;
    if set_active {
        base = hsl_key_similarity(
            rgb,
            [
                parameters.hsl_set_color[0],
                parameters.hsl_set_color[1],
                parameters.hsl_set_color[2],
            ],
        );
        has_base = true;
    }
    if add_active {
        let add = hsl_key_similarity(
            rgb,
            [
                parameters.hsl_add_color[0],
                parameters.hsl_add_color[1],
                parameters.hsl_add_color[2],
            ],
        );
        base = base.max(add);
        has_base = true;
    }
    if remove_active {
        let remove = hsl_key_similarity(
            rgb,
            [
                parameters.hsl_remove_color[0],
                parameters.hsl_remove_color[1],
                parameters.hsl_remove_color[2],
            ],
        );
        return if has_base {
            base * (1.0 - remove)
        } else {
            1.0 - remove
        };
    }
    if has_base {
        base
    } else {
        1.0
    }
}

/// Box-blur radius in pixels: `ceil(hsl_blur/20)` clamped to `1..=50` for any
/// positive `hsl_blur` (zero is an exact skip handled by the caller).
fn hsl_blur_radius(hsl_blur: f32) -> usize {
    let radius = (hsl_blur / 20.0).ceil();
    if !radius.is_finite() {
        return 50;
    }
    (radius as i64).clamp(1, 50) as usize
}

/// Vignette multiplier for one pixel of a `width x height` frame.
///
/// The amount-zero skip is handled by the caller. Returns `None` when any
/// intermediate overflows; the caller then restores the original pixel bits.
fn vignette_multiplier(
    parameters: &IntegratedColorParameters,
    column: usize,
    row: usize,
    width: usize,
    height: usize,
) -> Option<f32> {
    let amount = parameters.vignette_amount;
    let midpoint = parameters.vignette_midpoint;
    let roundness = parameters.vignette_roundness;
    let feather = parameters.vignette_feather;
    let u = ((column as f32 + 0.5) / width as f32) * 2.0 - 1.0;
    let v = ((row as f32 + 0.5) / height as f32) * 2.0 - 1.0;
    let radial = (u * u + v * v).sqrt() / std::f32::consts::SQRT_2;
    let rectangular = u.abs().max(v.abs());
    let q = roundness / 100.0;
    let distance = 0.5 * ((1.0 - q) * rectangular + (1.0 + q) * radial);
    let r0 = midpoint / 100.0;
    let half_width = 0.5 * (feather / 100.0);
    let weight = if feather == 0.0 {
        if distance >= r0 {
            1.0
        } else {
            0.0
        }
    } else {
        crate::hsl_space::smoothstep(r0 - half_width, r0 + half_width, distance)
    };
    let gain = exp2(0.5 * amount);
    if !gain.is_finite() || !weight.is_finite() {
        return None;
    }
    let multiplier = (1.0 - weight) + weight * gain;
    multiplier.is_finite().then_some(multiplier)
}

/// Author/compile-time failure of a Integrated Color Stage A+B+C grade.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum IntegratedColorError {
    /// Integrated Color controls were requested for a different effect type.
    #[error("Integrated Color controls may only be evaluated on builtin.integrated_color")]
    WrongEffectType,
    /// A descriptor differs from the registered integrated layout.
    #[error("invalid Integrated Color bag: {reason}")]
    InvalidBag {
        /// Human-readable structural diagnostic naming the affected keys.
        reason: String,
    },
    /// The bag is missing a canonical parameter.
    #[error("Integrated Color bag is missing parameter `{parameter}`")]
    MissingParameter {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The parameter carries a value type other than its declared type.
    #[error("Integrated Color parameter `{parameter}` has an unsupported value type")]
    WrongType {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The parameter is NaN or infinite.
    #[error("Integrated Color parameter `{parameter}` must be finite")]
    NonFinite {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The validated parameter left its inclusive hard range.
    #[error("Integrated Color parameter `{parameter}` is outside its declared range")]
    OutOfRange {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The `look` enum carried a key outside the clean-room eight-option menu.
    #[error("Integrated Color parameter `{parameter}` has invalid option `{value}`")]
    InvalidOption {
        /// Parameter identifier.
        parameter: &'static str,
        /// The rejected stored enum key.
        value: String,
    },
}

/// Failure to execute the Integrated Color CPU kernel. `E` is the caller's
/// cooperative checkpoint error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntegratedColorExecutionError<E> {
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

impl<E: fmt::Display> fmt::Display for IntegratedColorExecutionError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Checkpoint(error) => {
                write!(formatter, "Integrated Color checkpoint failed: {error}")
            }
            Self::ExtentOverflow => formatter.write_str("Integrated Color extent overflow"),
            Self::FrameTooSmall { expected, actual } => write!(
                formatter,
                "Integrated Color frame holds {actual} pixels, expected {expected}"
            ),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for IntegratedColorExecutionError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Checkpoint(error) => Some(error),
            Self::ExtentOverflow | Self::FrameTooSmall { .. } => None,
        }
    }
}

/// Canonical thirty-six-control Stage A+B+C parameter set in workbook order.
///
/// `white_balance` stores its Color RGBA channels; RGB is the reference neutral
/// sample, while the stored alpha is validated but ignored by pixels and hash.
/// The three HSL anchor Colors follow the same rule: RGB selects the key
/// anchors, alpha is validated, ignored by pixels and excluded from the hash.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IntegratedColorParameters {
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
    pub look: IntegratedColorLook,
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
    /// Workbook row 32: HSL Secondary set-colour key anchor, RGB/A `0..=1`.
    pub hsl_set_color: [f32; 4],
    /// Workbook row 33: HSL Secondary add-colour key anchor, RGB/A `0..=1`.
    pub hsl_add_color: [f32; 4],
    /// Workbook row 34: HSL Secondary remove-colour key anchor, RGB/A `0..=1`.
    pub hsl_remove_color: [f32; 4],
    /// Workbook row 35: Show Mask terminal output switch (`false` default).
    pub hsl_show_mask: bool,
    /// Workbook row 36: Invert Mask switch (`false` default).
    pub hsl_invert_mask: bool,
    /// Workbook row 37: HSL mask median-denoise blend `0..=100`.
    pub hsl_denoise: f32,
    /// Workbook row 38: HSL mask box-blur amount `0..=1000`.
    pub hsl_blur: f32,
    /// Workbook row 39: HSL correction relative temperature `-300..=300`.
    pub hsl_correction_temperature: f32,
    /// Workbook row 40: HSL correction relative tint `-300..=300`.
    pub hsl_correction_tint: f32,
    /// Workbook row 41: HSL correction contrast `-150..=150`.
    pub hsl_correction_contrast: f32,
    /// Workbook row 42: HSL correction sharpen `-100..=100`.
    pub hsl_correction_sharpen: f32,
    /// Workbook row 43: HSL correction saturation `0..=300` percent.
    pub hsl_correction_saturation: f32,
    /// Workbook row 44: vignette amount `-5..=5`.
    pub vignette_amount: f32,
    /// Workbook row 45: vignette midpoint `0..=100` (default `50`).
    pub vignette_midpoint: f32,
    /// Workbook row 46: vignette roundness `-100..=100`.
    pub vignette_roundness: f32,
    /// Workbook row 47: vignette feather `0..=100` (default `50`).
    pub vignette_feather: f32,
}

impl IntegratedColorParameters {
    /// The documented workbook defaults. The fresh bag is the exact identity.
    #[must_use]
    pub const fn documented_defaults() -> Self {
        Self {
            high_dynamic_range: false,
            basic_hdr_white: INTEGRATED_COLOR_DEFAULT_HDR_WHITE,
            white_balance: [
                INTEGRATED_COLOR_DEFAULT_GRAY,
                INTEGRATED_COLOR_DEFAULT_GRAY,
                INTEGRATED_COLOR_DEFAULT_GRAY,
                1.0,
            ],
            temperature: 0.0,
            tint: 0.0,
            basic_saturation: INTEGRATED_COLOR_DEFAULT_SATURATION,
            exposure: 0.0,
            contrast: 0.0,
            highlights: 0.0,
            shadows: 0.0,
            whites: 0.0,
            blacks: 0.0,
            hdr_specular: 0.0,
            look: IntegratedColorLook::None,
            look_intensity: INTEGRATED_COLOR_DEFAULT_LOOK_INTENSITY,
            faded_film: 0.0,
            creative_sharpen: 0.0,
            vibrance: 0.0,
            creative_saturation: INTEGRATED_COLOR_DEFAULT_CREATIVE_SATURATION,
            tint_balance: 0.0,
            hsl_set_color: [0.0, 0.0, 0.0, 1.0],
            hsl_add_color: [0.0, 0.0, 0.0, 1.0],
            hsl_remove_color: [0.0, 0.0, 0.0, 1.0],
            hsl_show_mask: false,
            hsl_invert_mask: false,
            hsl_denoise: 0.0,
            hsl_blur: 0.0,
            hsl_correction_temperature: 0.0,
            hsl_correction_tint: 0.0,
            hsl_correction_contrast: 0.0,
            hsl_correction_sharpen: 0.0,
            hsl_correction_saturation: INTEGRATED_COLOR_DEFAULT_SATURATION,
            vignette_amount: 0.0,
            vignette_midpoint: INTEGRATED_COLOR_DEFAULT_VIGNETTE_MIDPOINT,
            vignette_roundness: 0.0,
            vignette_feather: INTEGRATED_COLOR_DEFAULT_VIGNETTE_FEATHER,
        }
    }
}

impl Default for IntegratedColorParameters {
    fn default() -> Self {
        Self::documented_defaults()
    }
}

fn check_float(
    parameter: &'static str,
    value: f32,
    minimum: f32,
    maximum: f32,
) -> Result<(), IntegratedColorError> {
    if !value.is_finite() {
        return Err(IntegratedColorError::NonFinite { parameter });
    }
    if !(minimum..=maximum).contains(&value) {
        return Err(IntegratedColorError::OutOfRange { parameter });
    }
    Ok(())
}

fn check_color(parameter: &'static str, color: [f32; 4]) -> Result<(), IntegratedColorError> {
    if color.iter().any(|channel| !channel.is_finite()) {
        return Err(IntegratedColorError::NonFinite { parameter });
    }
    if color.iter().any(|channel| !(0.0..=1.0).contains(channel)) {
        return Err(IntegratedColorError::OutOfRange { parameter });
    }
    Ok(())
}

fn validate_parameters(parameters: &IntegratedColorParameters) -> Result<(), IntegratedColorError> {
    check_float(
        "basic_hdr_white",
        parameters.basic_hdr_white,
        INTEGRATED_COLOR_MIN_HDR_WHITE,
        INTEGRATED_COLOR_MAX_HDR_WHITE,
    )?;
    check_color("white_balance", parameters.white_balance)?;
    check_float(
        "temperature",
        parameters.temperature,
        INTEGRATED_COLOR_MIN_TEMPERATURE,
        INTEGRATED_COLOR_MAX_TEMPERATURE,
    )?;
    check_float(
        "tint",
        parameters.tint,
        INTEGRATED_COLOR_MIN_TEMPERATURE,
        INTEGRATED_COLOR_MAX_TEMPERATURE,
    )?;
    check_float(
        "basic_saturation",
        parameters.basic_saturation,
        INTEGRATED_COLOR_MIN_SATURATION,
        INTEGRATED_COLOR_MAX_SATURATION,
    )?;
    check_float(
        "exposure",
        parameters.exposure,
        INTEGRATED_COLOR_MIN_EXPOSURE,
        INTEGRATED_COLOR_MAX_EXPOSURE,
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
            INTEGRATED_COLOR_MIN_TONE,
            INTEGRATED_COLOR_MAX_TONE,
        )?;
    }
    check_float(
        "look_intensity",
        parameters.look_intensity,
        INTEGRATED_COLOR_MIN_LOOK_INTENSITY,
        INTEGRATED_COLOR_MAX_LOOK_INTENSITY,
    )?;
    check_float(
        "faded_film",
        parameters.faded_film,
        INTEGRATED_COLOR_MIN_FADED_FILM,
        INTEGRATED_COLOR_MAX_FADED_FILM,
    )?;
    check_float(
        "creative_sharpen",
        parameters.creative_sharpen,
        INTEGRATED_COLOR_MIN_CREATIVE_SHARPEN,
        INTEGRATED_COLOR_MAX_CREATIVE_SHARPEN,
    )?;
    check_float(
        "vibrance",
        parameters.vibrance,
        INTEGRATED_COLOR_MIN_VIBRANCE,
        INTEGRATED_COLOR_MAX_VIBRANCE,
    )?;
    check_float(
        "creative_saturation",
        parameters.creative_saturation,
        INTEGRATED_COLOR_MIN_CREATIVE_SATURATION,
        INTEGRATED_COLOR_MAX_CREATIVE_SATURATION,
    )?;
    check_float(
        "tint_balance",
        parameters.tint_balance,
        INTEGRATED_COLOR_MIN_TINT_BALANCE,
        INTEGRATED_COLOR_MAX_TINT_BALANCE,
    )?;
    check_color("hsl_set_color", parameters.hsl_set_color)?;
    check_color("hsl_add_color", parameters.hsl_add_color)?;
    check_color("hsl_remove_color", parameters.hsl_remove_color)?;
    check_float(
        "hsl_denoise",
        parameters.hsl_denoise,
        INTEGRATED_COLOR_MIN_HSL_DENOISE,
        INTEGRATED_COLOR_MAX_HSL_DENOISE,
    )?;
    check_float(
        "hsl_blur",
        parameters.hsl_blur,
        INTEGRATED_COLOR_MIN_HSL_BLUR,
        INTEGRATED_COLOR_MAX_HSL_BLUR,
    )?;
    check_float(
        "hsl_correction_temperature",
        parameters.hsl_correction_temperature,
        INTEGRATED_COLOR_MIN_TEMPERATURE,
        INTEGRATED_COLOR_MAX_TEMPERATURE,
    )?;
    check_float(
        "hsl_correction_tint",
        parameters.hsl_correction_tint,
        INTEGRATED_COLOR_MIN_TEMPERATURE,
        INTEGRATED_COLOR_MAX_TEMPERATURE,
    )?;
    check_float(
        "hsl_correction_contrast",
        parameters.hsl_correction_contrast,
        INTEGRATED_COLOR_MIN_TONE,
        INTEGRATED_COLOR_MAX_TONE,
    )?;
    check_float(
        "hsl_correction_sharpen",
        parameters.hsl_correction_sharpen,
        INTEGRATED_COLOR_MIN_CREATIVE_SHARPEN,
        INTEGRATED_COLOR_MAX_CREATIVE_SHARPEN,
    )?;
    check_float(
        "hsl_correction_saturation",
        parameters.hsl_correction_saturation,
        INTEGRATED_COLOR_MIN_SATURATION,
        INTEGRATED_COLOR_MAX_SATURATION,
    )?;
    check_float(
        "vignette_amount",
        parameters.vignette_amount,
        INTEGRATED_COLOR_MIN_VIGNETTE_AMOUNT,
        INTEGRATED_COLOR_MAX_VIGNETTE_AMOUNT,
    )?;
    check_float(
        "vignette_midpoint",
        parameters.vignette_midpoint,
        INTEGRATED_COLOR_MIN_VIGNETTE_MIDPOINT,
        INTEGRATED_COLOR_MAX_VIGNETTE_MIDPOINT,
    )?;
    check_float(
        "vignette_roundness",
        parameters.vignette_roundness,
        INTEGRATED_COLOR_MIN_VIGNETTE_ROUNDNESS,
        INTEGRATED_COLOR_MAX_VIGNETTE_ROUNDNESS,
    )?;
    check_float(
        "vignette_feather",
        parameters.vignette_feather,
        INTEGRATED_COLOR_MIN_VIGNETTE_FEATHER,
        INTEGRATED_COLOR_MAX_VIGNETTE_FEATHER,
    )?;
    Ok(())
}

fn canonicalize(parameters: &mut IntegratedColorParameters) {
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
    for color in [
        &mut parameters.hsl_set_color,
        &mut parameters.hsl_add_color,
        &mut parameters.hsl_remove_color,
    ] {
        for channel in color {
            *channel = canonical_zero(*channel);
        }
    }
    parameters.hsl_denoise = canonical_zero(parameters.hsl_denoise);
    parameters.hsl_blur = canonical_zero(parameters.hsl_blur);
    parameters.hsl_correction_temperature = canonical_zero(parameters.hsl_correction_temperature);
    parameters.hsl_correction_tint = canonical_zero(parameters.hsl_correction_tint);
    parameters.hsl_correction_contrast = canonical_zero(parameters.hsl_correction_contrast);
    parameters.hsl_correction_sharpen = canonical_zero(parameters.hsl_correction_sharpen);
    parameters.hsl_correction_saturation = canonical_zero(parameters.hsl_correction_saturation);
    parameters.vignette_amount = canonical_zero(parameters.vignette_amount);
    parameters.vignette_midpoint = canonical_zero(parameters.vignette_midpoint);
    parameters.vignette_roundness = canonical_zero(parameters.vignette_roundness);
    parameters.vignette_feather = canonical_zero(parameters.vignette_feather);
}

/// A validated, canonical Integrated Color Stage A+B+C grade.
///
/// Holds the thirty-six canonical controls, the working colour space and its
/// precomputed luminance coefficients. It has no temporal state, frame
/// analysis or derived pixel buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IntegratedColorGrade {
    parameters: IntegratedColorParameters,
    working_color_space: WorkingColorSpace,
    luminance: [f32; 3],
}

impl IntegratedColorGrade {
    /// Validates all thirty-six controls in schema order, canonicalises negative
    /// zero and compiles the working-space luminance coefficients.
    ///
    /// Every control is validated even when the grade is otherwise the
    /// identity (for example `hdr_specular` while HDR is off,
    /// `basic_hdr_white` while HDR is off, `look_intensity` while
    /// `look == none`, or the HSL anchors/refine controls while the mask is
    /// inert). Nothing is clamped or defaulted.
    ///
    /// # Errors
    ///
    /// Returns [`IntegratedColorError::NonFinite`] or
    /// [`IntegratedColorError::OutOfRange`] naming the first failing parameter in
    /// schema order.
    pub fn new(
        parameters: IntegratedColorParameters,
        working_color_space: WorkingColorSpace,
    ) -> Result<Self, IntegratedColorError> {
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
    pub const fn parameters(&self) -> &IntegratedColorParameters {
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
        INTEGRATED_COLOR_ESTIMATED_COST
    }

    /// Whether the grade is the documented Stage A+B+C identity.
    ///
    /// The HDR switch and `basic_hdr_white` are inert while all tone controls
    /// and `hdr_specular` are neutral; `white_balance` alpha is ignored; all
    /// other controls must be at their exact documented defaults. Stage B is
    /// inert when `look == none` or `look_intensity == 0`, with faded film,
    /// creative sharpen, vibrance and tint balance at zero and creative
    /// saturation at 100. Stage C is inert while `hsl_show_mask` is off, all
    /// five correction controls are neutral and `vignette_amount == 0`: the
    /// three key anchors, refine controls, invert mask and the midpoint,
    /// roundness and feather fields do not defeat elision on their own.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        let p = &self.parameters;
        p.white_balance[0] == INTEGRATED_COLOR_DEFAULT_GRAY
            && p.white_balance[1] == INTEGRATED_COLOR_DEFAULT_GRAY
            && p.white_balance[2] == INTEGRATED_COLOR_DEFAULT_GRAY
            && p.temperature == 0.0
            && p.tint == 0.0
            && p.basic_saturation == INTEGRATED_COLOR_DEFAULT_SATURATION
            && p.exposure == 0.0
            && p.contrast == 0.0
            && p.highlights == 0.0
            && p.shadows == 0.0
            && p.whites == 0.0
            && p.blacks == 0.0
            && (!p.high_dynamic_range || p.hdr_specular == 0.0)
            && (p.look == IntegratedColorLook::None || p.look_intensity == 0.0)
            && p.faded_film == 0.0
            && p.creative_sharpen == 0.0
            && p.vibrance == 0.0
            && p.creative_saturation == INTEGRATED_COLOR_DEFAULT_CREATIVE_SATURATION
            && p.tint_balance == 0.0
            && !p.hsl_show_mask
            && p.hsl_correction_temperature == 0.0
            && p.hsl_correction_tint == 0.0
            && p.hsl_correction_contrast == 0.0
            && p.hsl_correction_sharpen == 0.0
            && p.hsl_correction_saturation == INTEGRATED_COLOR_DEFAULT_SATURATION
            && p.vignette_amount == 0.0
    }

    /// Whether the Stage B creative sharpen (3x3 unsharp) runs for this grade.
    #[must_use]
    pub fn uses_spatial_sharpen(&self) -> bool {
        self.parameters.creative_sharpen != 0.0
    }

    /// Whether the kernel must run its multi-pass spatial path for this grade.
    ///
    /// True for Stage B's creative sharpen, and for effective Stage C mask
    /// refinement (`hsl_denoise` / `hsl_blur` while Show Mask or a non-neutral
    /// correction makes the mask effective) or local sharpen. Point-only
    /// grades allocate no scratch and run the scalar per-pixel pipeline.
    #[must_use]
    pub fn uses_spatial_pass(&self) -> bool {
        let p = &self.parameters;
        if self.uses_spatial_sharpen() || !self.mask_is_needed() {
            return self.uses_spatial_sharpen();
        }
        let anchors_active = self.hsl_anchors_are_active();
        if anchors_active && (p.hsl_denoise != 0.0 || p.hsl_blur > 0.0) {
            return true;
        }
        // Local sharpen is scalar when the mask is constant: with inactive
        // anchors it is active only when the constant mask is 1 (not inverted).
        !p.hsl_show_mask
            && p.hsl_correction_sharpen != 0.0
            && (anchors_active || !p.hsl_invert_mask)
    }

    /// Whether any of the five HSL correction controls is non-neutral.
    fn correction_is_active(&self) -> bool {
        let p = &self.parameters;
        p.hsl_correction_temperature != 0.0
            || p.hsl_correction_tint != 0.0
            || p.hsl_correction_contrast != 0.0
            || p.hsl_correction_sharpen != 0.0
            || p.hsl_correction_saturation != INTEGRATED_COLOR_DEFAULT_SATURATION
    }

    /// Whether Stage C's mask has an observable consumer (Show Mask or a
    /// non-neutral local correction).
    fn mask_is_needed(&self) -> bool {
        self.parameters.hsl_show_mask || self.correction_is_active()
    }

    /// Whether at least one of the three Color anchors is active
    /// (`max(r,g,b) > 0`).
    fn hsl_anchors_are_active(&self) -> bool {
        let p = &self.parameters;
        hsl_anchor_is_active(p.hsl_set_color)
            || hsl_anchor_is_active(p.hsl_add_color)
            || hsl_anchor_is_active(p.hsl_remove_color)
    }

    /// Hashes every canonical Stage A+B+C control in schema order, then the
    /// three working-space luminance coefficients.
    ///
    /// The Bools are one byte each (`0/1`); the Look enum is one byte `0..=7`;
    /// every Float is its four-byte bit pattern; every Color contributes exactly
    /// its RGB channel bits (alpha is excluded); the luminance coefficients
    /// follow as three `f32` bit patterns. The outer render-op hash writes tag
    /// `204` before this stream. Derived values are not hashed.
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
        for color in [p.hsl_set_color, p.hsl_add_color, p.hsl_remove_color] {
            for channel in [color[0], color[1], color[2]] {
                canonical_zero(channel).to_bits().hash(state);
            }
        }
        u8::from(p.hsl_show_mask).hash(state);
        u8::from(p.hsl_invert_mask).hash(state);
        for value in [
            p.hsl_denoise,
            p.hsl_blur,
            p.hsl_correction_temperature,
            p.hsl_correction_tint,
            p.hsl_correction_contrast,
            p.hsl_correction_sharpen,
            p.hsl_correction_saturation,
            p.vignette_amount,
            p.vignette_midpoint,
            p.vignette_roundness,
            p.vignette_feather,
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
        hasher.update(INTEGRATED_COLOR_FINGERPRINT_DOMAIN);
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
        for color in [p.hsl_set_color, p.hsl_add_color, p.hsl_remove_color] {
            for channel in [color[0], color[1], color[2]] {
                hasher.update(canonical_zero(channel).to_bits().to_le_bytes());
            }
        }
        hasher.update([u8::from(p.hsl_show_mask)]);
        hasher.update([u8::from(p.hsl_invert_mask)]);
        for value in [
            p.hsl_denoise,
            p.hsl_blur,
            p.hsl_correction_temperature,
            p.hsl_correction_tint,
            p.hsl_correction_contrast,
            p.hsl_correction_sharpen,
            p.hsl_correction_saturation,
            p.vignette_amount,
            p.vignette_midpoint,
            p.vignette_roundness,
            p.vignette_feather,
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
        p.white_balance[0] == INTEGRATED_COLOR_DEFAULT_GRAY
            && p.white_balance[1] == INTEGRATED_COLOR_DEFAULT_GRAY
            && p.white_balance[2] == INTEGRATED_COLOR_DEFAULT_GRAY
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
            let gain = (INTEGRATED_COLOR_DEFAULT_GRAY / sample)
                .clamp(MIN_WHITE_BALANCE_GAIN, MAX_WHITE_BALANCE_GAIN);
            *out_channel = value * gain;
        }
        out
    }

    fn apply_temperature_tint(&self, rgb: [f32; 3]) -> [f32; 3] {
        let p = &self.parameters;
        let [red_gain, green_gain, blue_gain] = temperature_gains(p.temperature, p.tint);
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
        let t = z / (z + INTEGRATED_COLOR_PIVOT);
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
        if p.basic_saturation != INTEGRATED_COLOR_DEFAULT_SATURATION {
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
        if p.look != IntegratedColorLook::None && p.look_intensity != 0.0 {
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

    /// Stage C local correction map up to (but excluding) sharpen: the shared
    /// temperature/tint gains followed by the contrast tone gain (`Y > 0` only).
    fn correction_pre_sharpen(&self, rgb: [f32; 3]) -> Option<[f32; 3]> {
        let p = &self.parameters;
        let mut q = rgb;
        if p.hsl_correction_temperature != 0.0 || p.hsl_correction_tint != 0.0 {
            let [red_gain, green_gain, blue_gain] =
                temperature_gains(p.hsl_correction_temperature, p.hsl_correction_tint);
            q = [q[0] * red_gain, q[1] * green_gain, q[2] * blue_gain];
            if !all_finite(q) {
                return None;
            }
        }
        if p.hsl_correction_contrast != 0.0 {
            let y = dot(q, self.luminance);
            if !y.is_finite() {
                return None;
            }
            if y > 0.0 {
                let t = y / (y + INTEGRATED_COLOR_PIVOT);
                if !t.is_finite() {
                    return None;
                }
                let delta = (p.hsl_correction_contrast / 150.0) * (2.0 * t - 1.0);
                if !delta.is_finite() {
                    return None;
                }
                let gain = exp2(delta);
                if !gain.is_finite() {
                    return None;
                }
                q = [q[0] * gain, q[1] * gain, q[2] * gain];
                if !all_finite(q) {
                    return None;
                }
            }
        }
        Some(q)
    }

    /// Stage C local correction map after `correction_pre_sharpen`: the fixed
    /// radius 3x3 unsharp against `mean` when sharpen is non-zero, then
    /// saturation. `mean == q` (the 1x1 / point-only case) leaves sharpen as the
    /// identity. Returns `None` on any non-finite intermediate.
    fn correction_after_sharpen(&self, q: [f32; 3], mean: [f32; 3]) -> Option<[f32; 3]> {
        let p = &self.parameters;
        let mut c = q;
        if p.hsl_correction_sharpen != 0.0 {
            let k = p.hsl_correction_sharpen / 100.0;
            c = [
                q[0] + k * (q[0] - mean[0]),
                q[1] + k * (q[1] - mean[1]),
                q[2] + k * (q[2] - mean[2]),
            ];
            if !all_finite(c) {
                return None;
            }
        }
        if p.hsl_correction_saturation != INTEGRATED_COLOR_DEFAULT_SATURATION {
            let y = dot(c, self.luminance);
            if !y.is_finite() {
                return None;
            }
            let scale = p.hsl_correction_saturation / 100.0;
            c = [
                y + (c[0] - y) * scale,
                y + (c[1] - y) * scale,
                y + (c[2] - y) * scale,
            ];
            if !all_finite(c) {
                return None;
            }
        }
        Some(c)
    }

    /// Full scalar Stage C local correction for a pixel without spatial
    /// aggregation (`creative_sharpen`-style 1x1 mean = q).
    fn correction_value(&self, pre: [f32; 3]) -> Option<[f32; 3]> {
        let q = self.correction_pre_sharpen(pre)?;
        self.correction_after_sharpen(q, q)
    }

    /// Vignette multiplier applied to one RGB triple at `(column, row)`.
    /// `vignette_amount == 0` is an exact skip; `None` means a non-finite
    /// intermediate and the caller restores the original pixel bits.
    fn apply_vignette(
        &self,
        rgb: [f32; 3],
        column: usize,
        row: usize,
        width: usize,
        height: usize,
    ) -> Option<[f32; 3]> {
        let p = &self.parameters;
        if p.vignette_amount == 0.0 {
            return Some(rgb);
        }
        let multiplier = vignette_multiplier(p, column, row, width, height)?;
        let out = [
            rgb[0] * multiplier,
            rgb[1] * multiplier,
            rgb[2] * multiplier,
        ];
        all_finite(out).then_some(out)
    }

    /// Effective mask after clamping to `[0,1]` and the optional inversion.
    fn effective_mask(&self, raw: f32) -> f32 {
        let clamped = raw.clamp(0.0, 1.0);
        if self.parameters.hsl_invert_mask {
            1.0 - clamped
        } else {
            clamped
        }
    }

    /// Applies Stage C to one `pre` RGB triple with no Stage C spatial
    /// aggregation (the scalar point-only path, where refine is zero and the
    /// local sharpen mean equals `q`). Returns `None` when any intermediate is
    /// non-finite.
    fn apply_stage_c_scalar(
        &self,
        pre: [f32; 3],
        column: usize,
        row: usize,
        width: usize,
        height: usize,
    ) -> Option<[f32; 3]> {
        let p = &self.parameters;
        if p.hsl_show_mask {
            let raw = hsl_key_mask_value(p, pre);
            let mask = self.effective_mask(raw);
            return Some([mask, mask, mask]);
        }
        let mut x = pre;
        if self.correction_is_active() {
            let mask = if self.mask_is_needed() {
                self.effective_mask(hsl_key_mask_value(p, pre))
            } else {
                1.0
            };
            if mask != 0.0 {
                let corrected = self.correction_value(pre)?;
                x = if mask == 1.0 {
                    corrected
                } else {
                    let mixed = [
                        pre[0] + mask * (corrected[0] - pre[0]),
                        pre[1] + mask * (corrected[1] - pre[1]),
                        pre[2] + mask * (corrected[2] - pre[2]),
                    ];
                    if !all_finite(mixed) {
                        return None;
                    }
                    mixed
                };
            }
        }
        self.apply_vignette(x, column, row, width, height)
    }

    /// Applies Stage B and scalar Stage C to one RGB triple at an explicit
    /// pixel coordinate. `None` means the caller restores the original bits.
    fn apply_rgb_at(
        &self,
        rgb: [f32; 3],
        column: usize,
        row: usize,
        width: usize,
        height: usize,
    ) -> Option<[f32; 3]> {
        if self.is_identity() {
            return Some(rgb);
        }
        let pre = self.apply_before_sharpen(rgb).and_then(|value| {
            // A 1x1 window has mean == pre, so creative sharpen is the identity
            // on this scalar entry; the spatial pass uses the real 3x3 mean.
            self.apply_after_sharpen(value, value)
        })?;
        let x = self.apply_stage_c_scalar(pre, column, row, width, height)?;
        all_finite(x).then_some(x)
    }

    /// Applies this grade to one working-space RGB triple, treating it as a
    /// 1x1 frame.
    ///
    /// The identity, every non-finite triple and every triple whose stage
    /// intermediate overflows returns the input bits unchanged. A 1x1 frame has
    /// no neighbours, so creative sharpen and HSL local sharpen have `mean ==
    /// q` and are the identity on this entry point; use [`Self::apply_frame`],
    /// [`integrated_color_frame_f32`] or the controlled helper for the real 3x3
    /// spatial passes. Alpha is not part of this entry point; see
    /// [`Self::apply_pixel`] for the straight-alpha eligibility gate.
    #[must_use]
    pub fn apply_rgb(&self, rgb: [f32; 3]) -> [f32; 3] {
        if !all_finite(rgb) {
            return rgb;
        }
        match self.apply_rgb_at(rgb, 0, 0, 1, 1) {
            Some(out) if all_finite(out) => out,
            _ => rgb,
        }
    }

    /// Applies this grade to one straight-alpha RGBA pixel as a 1x1 frame.
    ///
    /// A pixel participates iff `alpha > 0` and all four channels are finite;
    /// every other pixel is returned bit-for-bit unchanged. Alpha is never
    /// written and no implicit clamp is applied. As with [`Self::apply_rgb`],
    /// the 3x3 spatial passes have no neighbours on a 1x1 frame and are the
    /// identity there; multi-pixel frames run the real spatial passes through
    /// [`Self::apply_frame`], [`integrated_color_frame_f32`] or the controlled
    /// helper.
    #[must_use]
    pub fn apply_pixel(&self, pixel: [f32; 4]) -> [f32; 4] {
        if !pixel_is_eligible(&pixel) {
            return pixel;
        }
        let rgb = [pixel[0], pixel[1], pixel[2]];
        match self.apply_rgb_at(rgb, 0, 0, 1, 1) {
            Some(out) if all_finite(out) => [out[0], out[1], out[2], pixel[3]],
            _ => pixel,
        }
    }

    /// Applies the grade in place to a dense straight RGBA slice interpreted as
    /// a single row (`width = pixels.len()`, `height = 1`). For a 2D frame use
    /// [`integrated_color_frame_f32`] or the controlled helper.
    pub fn apply_frame(&self, pixels: &mut [[f32; 4]]) {
        let width = pixels.len();
        apply_integrated_color_rgba_f32_controlled(pixels, width, 1, self, &mut || {
            Ok::<(), std::convert::Infallible>(())
        })
        .expect("the infallible Integrated Color checkpoint cannot fail");
    }
}

impl Default for IntegratedColorGrade {
    /// The documented Stage A+B+C defaults compiled for the default working space.
    fn default() -> Self {
        Self::new(
            IntegratedColorParameters::default(),
            WorkingColorSpace::LinearRec709,
        )
        .expect("the documented Integrated Color Stage A+B+C defaults are in range")
    }
}

/// Definition-stable identity of one builtin Integrated Color parameter.
fn integrated_color_parameter_id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::IntegratedColor
        .parameter_id(parameter)
        .expect("builtin Integrated Color parameter identity")
}

/// Scalar sections and the optional palette, prior to table allocation.
#[derive(Debug, PartialEq)]
pub(crate) struct IntegratedSnapshot {
    pub(crate) base: IntegratedColorGrade,
    wheels: Option<wheels::Wheels>,
}

/// Evaluates an Integrated Color node at `time` and validates all accepted controls
/// for `working_color_space`.
///
/// All authoring controls are required, including currently inactive controls.
///
/// # Errors
///
/// Returns [`IntegratedColorError::WrongEffectType`] for another effect,
/// [`IntegratedColorError::InvalidBag`] for a non-canonical stored key set,
/// [`IntegratedColorError::InvalidOption`] for an unknown Look key and the
/// parameter-named reader/validation error for any malformed value.
pub(crate) fn integrated_color_grade_from_node(
    effect: &EffectNode,
    time: TimelineTime,
    working_color_space: WorkingColorSpace,
) -> Result<IntegratedSnapshot, IntegratedColorError> {
    if effect.effect_type != EffectType::IntegratedColor {
        return Err(IntegratedColorError::WrongEffectType);
    }
    let definition = crate::effect::effect_definition(&effect.effect_type)
        .expect("registered Integrated Color definition");
    crate::prepared::validate_parameter_layout(&effect.properties, definition.default_properties())
        .map_err(|reason| IntegratedColorError::InvalidBag { reason })?;
    let value = |parameter: &'static str| -> Result<PropertyValue, IntegratedColorError> {
        effect
            .evaluate_parameter(&integrated_color_parameter_id(parameter), time)
            .ok_or(IntegratedColorError::MissingParameter { parameter })
    };
    let boolean = |parameter: &'static str| -> Result<bool, IntegratedColorError> {
        match value(parameter)? {
            PropertyValue::Bool(value) => Ok(value),
            _ => Err(IntegratedColorError::WrongType { parameter }),
        }
    };
    let number = |parameter: &'static str| -> Result<f32, IntegratedColorError> {
        match value(parameter)? {
            PropertyValue::Float(value) => Ok(value),
            _ => Err(IntegratedColorError::WrongType { parameter }),
        }
    };
    let color_value = |parameter: &'static str| -> Result<[f32; 4], IntegratedColorError> {
        match value(parameter)? {
            PropertyValue::Color(color) => Ok([color.r, color.g, color.b, color.a]),
            _ => Err(IntegratedColorError::WrongType { parameter }),
        }
    };
    // Read the base grade in schema order. The sampled HDR wheel controls
    // are validated separately, including when their section is off.
    let high_dynamic_range = boolean("high_dynamic_range")?;
    let basic_hdr_white = number("basic_hdr_white")?;
    let white_balance = color_value("white_balance")?;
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
    let parameters = IntegratedColorParameters {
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
        look: match value("look")? {
            PropertyValue::Enum(key) => IntegratedColorLook::from_key(&key)
                .ok_or(IntegratedColorError::InvalidOption { parameter: "look", value: key })?,
            _ => return Err(IntegratedColorError::WrongType { parameter: "look" }),
        },
        look_intensity: number("look_intensity")?,
        faded_film: number("faded_film")?,
        creative_sharpen: number("creative_sharpen")?,
        vibrance: number("vibrance")?,
        creative_saturation: number("creative_saturation")?,
        tint_balance: number("tint_balance")?,
        hsl_set_color: color_value("hsl_set_color")?,
        hsl_add_color: color_value("hsl_add_color")?,
        hsl_remove_color: color_value("hsl_remove_color")?,
        hsl_show_mask: boolean("hsl_show_mask")?,
        hsl_invert_mask: boolean("hsl_invert_mask")?,
        hsl_denoise: number("hsl_denoise")?,
        hsl_blur: number("hsl_blur")?,
        hsl_correction_temperature: number("hsl_correction_temperature")?,
        hsl_correction_tint: number("hsl_correction_tint")?,
        hsl_correction_contrast: number("hsl_correction_contrast")?,
        hsl_correction_sharpen: number("hsl_correction_sharpen")?,
        hsl_correction_saturation: number("hsl_correction_saturation")?,
        vignette_amount: number("vignette_amount")?,
        vignette_midpoint: number("vignette_midpoint")?,
        vignette_roundness: number("vignette_roundness")?,
        vignette_feather: number("vignette_feather")?,
    };
    // Validate inactive author values too. Only the frozen processing state
    // is neutralized, so restoring a section preserves all its keyframes.
    let mut grade = IntegratedColorGrade::new(parameters, working_color_space)?;
    let neutral = IntegratedColorParameters::documented_defaults();
    let p = &mut grade.parameters;
    if !boolean("basic_enabled")? {
        p.high_dynamic_range = neutral.high_dynamic_range;
        p.basic_hdr_white = neutral.basic_hdr_white;
        p.white_balance = neutral.white_balance;
        p.temperature = neutral.temperature;
        p.tint = neutral.tint;
        p.basic_saturation = neutral.basic_saturation;
        p.exposure = neutral.exposure;
        p.contrast = neutral.contrast;
        p.highlights = neutral.highlights;
        p.shadows = neutral.shadows;
        p.whites = neutral.whites;
        p.blacks = neutral.blacks;
        p.hdr_specular = neutral.hdr_specular;
    }
    if !boolean("creative_enabled")? {
        p.look = neutral.look;
        p.look_intensity = neutral.look_intensity;
        p.faded_film = neutral.faded_film;
        p.creative_sharpen = neutral.creative_sharpen;
        p.vibrance = neutral.vibrance;
        p.creative_saturation = neutral.creative_saturation;
        p.tint_balance = neutral.tint_balance;
    }
    if !boolean("hsl_enabled")? {
        p.hsl_set_color = neutral.hsl_set_color;
        p.hsl_add_color = neutral.hsl_add_color;
        p.hsl_remove_color = neutral.hsl_remove_color;
        p.hsl_show_mask = neutral.hsl_show_mask;
        p.hsl_invert_mask = neutral.hsl_invert_mask;
        p.hsl_denoise = neutral.hsl_denoise;
        p.hsl_blur = neutral.hsl_blur;
        p.hsl_correction_temperature = neutral.hsl_correction_temperature;
        p.hsl_correction_tint = neutral.hsl_correction_tint;
        p.hsl_correction_contrast = neutral.hsl_correction_contrast;
        p.hsl_correction_sharpen = neutral.hsl_correction_sharpen;
        p.hsl_correction_saturation = neutral.hsl_correction_saturation;
    }
    if !boolean("vignette_enabled")? {
        p.vignette_amount = neutral.vignette_amount;
        p.vignette_midpoint = neutral.vignette_midpoint;
        p.vignette_roundness = neutral.vignette_roundness;
        p.vignette_feather = neutral.vignette_feather;
    }
    let wheels = wheels::Wheels::read(boolean("wheels_enabled")?, number, color_value)?;
    Ok(IntegratedSnapshot { base: grade, wheels })
}

/// Keeps Integrated Color authoring errors parameter-named when the generic
/// property-schema gate rejects an out-of-range, non-finite, wrong-type or
/// invalid-option value first.
pub(crate) fn authored_validation_reason(effect: &EffectNode) -> Option<String> {
    if effect.effect_type != EffectType::IntegratedColor {
        return None;
    }
    integrated_color_grade_from_node(effect, TimelineTime::ZERO, WorkingColorSpace::LinearRec709)
        .err()
        .map(|error| error.to_string())
}

/// Applies one validated Integrated Color grade in place to a full frame of
/// straight working-space RGBA Float32 pixels.
///
/// This is an independent reference entry; the production CPU path uses the
/// same controlled helper. Point-only grades run the scalar per-pixel pipeline
/// with no scratch. The spatial path (`creative_sharpen`, effective HSL refine,
/// or local sharpen) uses bounded scratch that peaks at two RGBA-f32 frame
/// equivalents. The helper returns `true` when the dimensions are non-zero and
/// match the pixel buffer exactly (including for the exact identity, which
/// writes nothing); zero dimensions, a width/height overflow or a buffer-length
/// mismatch return `false` without writing anything.
pub fn integrated_color_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &IntegratedColorGrade,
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
    apply_integrated_color_rgba_f32_controlled(pixels, width, height, grade, &mut || {
        Ok::<(), std::convert::Infallible>(())
    })
    .is_ok()
}

/// Applies one validated Integrated Color grade in place to a straight RGBA f32
/// frame with cooperative cancellation checkpoints.
///
/// The checkpoint cadence is fixed and deterministic:
///
/// - point-only grades (no `creative_sharpen`, and no effective Stage C spatial
///   refine/local sharpen): polled at entry, once before each 4096-pixel output
///   chunk and once at the end; the kernel allocates no scratch.
/// - spatial grades: polled at entry, once before each 4096-pixel chunk of
///   every scratch pass, once before each 4096-pixel chunk of the final output
///   pass and once at the end. Pass order is fixed: Stage B pre-sharpen scratch
///   (when `creative_sharpen != 0`), Stage B `pre` scratch (or its point-only
///   fill), HSL raw mask, median denoise (when active), horizontal then vertical
///   mask blur (when active), local-correction q scratch (when local sharpen is
///   active), then the final output pass. A 5000-pixel frame with all-active
///   controls therefore polls 18 times (entry + eight two-chunk passes + final).
///
/// `width * height` must fit in `usize`, and `pixels` must hold at least
/// `width * height` pixels; extras beyond that count are not read or written.
/// On a checkpoint failure the caller's buffer may already contain a processed
/// prefix; callers own the private working buffer and must not publish it.
///
/// # Errors
///
/// Returns [`IntegratedColorExecutionError`] for checkpoint cancellation, extent
/// overflow or an undersized pixel slice.
pub fn apply_integrated_color_rgba_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &IntegratedColorGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), IntegratedColorExecutionError<E>> {
    checkpoint().map_err(IntegratedColorExecutionError::Checkpoint)?;
    let Some(pixel_count) = width.checked_mul(height) else {
        return Err(IntegratedColorExecutionError::ExtentOverflow);
    };
    if pixel_count == 0 {
        return Ok(());
    }
    if pixels.len() < pixel_count {
        return Err(IntegratedColorExecutionError::FrameTooSmall {
            expected: pixel_count,
            actual: pixels.len(),
        });
    }
    let frame = &mut pixels[..pixel_count];

    if !grade.uses_spatial_pass() {
        for (chunk_index, chunk) in frame.chunks_mut(CHECKPOINT_PIXELS).enumerate() {
            checkpoint().map_err(IntegratedColorExecutionError::Checkpoint)?;
            let start = chunk_index * CHECKPOINT_PIXELS;
            for (offset, pixel) in chunk.iter_mut().enumerate() {
                let index = start + offset;
                let source = *pixel;
                if !pixel_is_eligible(&source) {
                    continue;
                }
                let rgb = [source[0], source[1], source[2]];
                let column = index % width;
                let row = index / width;
                let Some(out) = grade.apply_rgb_at(rgb, column, row, width, height) else {
                    continue;
                };
                if !all_finite(out) {
                    continue;
                }
                *pixel = [out[0], out[1], out[2], source[3]];
            }
        }
        checkpoint().map_err(IntegratedColorExecutionError::Checkpoint)?;
        return Ok(());
    }

    // ------------------------------------------------------------------
    // Stage A+B: build the `pre` scratch (RGB + flag).
    // Flag: 0 = ineligible, 1 = eligible with finite Stage A+B result,
    // -1 = eligible whose earlier intermediate was non-finite (the pixel
    // keeps its original bits; spatial passes treat its original RGB as the
    // fallback value it would publish).
    // ------------------------------------------------------------------
    let mut pre = vec![[0.0_f32; 4]; pixel_count];
    if grade.uses_spatial_sharpen() {
        let mut before = vec![[0.0_f32; 4]; pixel_count];
        for (chunk_index, chunk) in frame.chunks(CHECKPOINT_PIXELS).enumerate() {
            checkpoint().map_err(IntegratedColorExecutionError::Checkpoint)?;
            let start = chunk_index * CHECKPOINT_PIXELS;
            for (offset, pixel) in chunk.iter().enumerate() {
                let index = start + offset;
                if !pixel_is_eligible(pixel) {
                    before[index] = [0.0, 0.0, 0.0, 0.0];
                    continue;
                }
                let x0 = [pixel[0], pixel[1], pixel[2]];
                match grade.apply_before_sharpen(x0) {
                    Some(value) if all_finite(value) => {
                        before[index] = [value[0], value[1], value[2], 1.0];
                    }
                    _ => before[index] = [x0[0], x0[1], x0[2], -1.0],
                }
            }
        }
        for (chunk_index, chunk) in frame.chunks(CHECKPOINT_PIXELS).enumerate() {
            checkpoint().map_err(IntegratedColorExecutionError::Checkpoint)?;
            let start = chunk_index * CHECKPOINT_PIXELS;
            for (offset, pixel) in chunk.iter().enumerate() {
                let index = start + offset;
                let center = before[index];
                if center[3] == 0.0 {
                    continue;
                }
                let x0 = [pixel[0], pixel[1], pixel[2]];
                if center[3] != 1.0 {
                    pre[index] = [x0[0], x0[1], x0[2], -1.0];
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
                        let neighbour = before[neighbour_row * width + neighbour_column];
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
                    pre[index] = [x0[0], x0[1], x0[2], -1.0];
                    continue;
                }
                let mean = [
                    sum[0] / count as f32,
                    sum[1] / count as f32,
                    sum[2] / count as f32,
                ];
                let pre_rgb = [center[0], center[1], center[2]];
                match grade.apply_after_sharpen(pre_rgb, mean) {
                    Some(value) if all_finite(value) => {
                        pre[index] = [value[0], value[1], value[2], 1.0];
                    }
                    _ => pre[index] = [x0[0], x0[1], x0[2], -1.0],
                }
            }
        }
    } else {
        for (chunk_index, chunk) in frame.chunks(CHECKPOINT_PIXELS).enumerate() {
            checkpoint().map_err(IntegratedColorExecutionError::Checkpoint)?;
            let start = chunk_index * CHECKPOINT_PIXELS;
            for (offset, pixel) in chunk.iter().enumerate() {
                let index = start + offset;
                if !pixel_is_eligible(pixel) {
                    continue;
                }
                let x0 = [pixel[0], pixel[1], pixel[2]];
                let value = grade
                    .apply_before_sharpen(x0)
                    .and_then(|pre| grade.apply_after_sharpen(pre, pre));
                match value {
                    Some(value) if all_finite(value) => {
                        pre[index] = [value[0], value[1], value[2], 1.0];
                    }
                    _ => pre[index] = [x0[0], x0[1], x0[2], -1.0],
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Stage C mask: raw key mask -> median denoise -> box blur -> invert.
    // When the mask has no consumer (correction neutral, Show Mask off), the
    // effective mask stays 1.0 and no mask scratch is allocated.
    // ------------------------------------------------------------------
    let parameters = grade.parameters();
    let refined = if grade.mask_is_needed() {
        let mut raw = vec![0.0_f32; pixel_count];
        for (chunk_index, chunk) in frame.chunks(CHECKPOINT_PIXELS).enumerate() {
            checkpoint().map_err(IntegratedColorExecutionError::Checkpoint)?;
            let start = chunk_index * CHECKPOINT_PIXELS;
            for (offset, pixel) in chunk.iter().enumerate() {
                let index = start + offset;
                if pre[index][3] == 0.0 {
                    continue;
                }
                let sample = if pre[index][3] == 1.0 {
                    [pre[index][0], pre[index][1], pre[index][2]]
                } else {
                    // Stage B failed for this eligible pixel: its fallback RGB is
                    // the original sample, which is what feeds the mask.
                    [pixel[0], pixel[1], pixel[2]]
                };
                raw[index] = hsl_key_mask_value(parameters, sample);
            }
        }
        let denoised: Vec<f32> = if parameters.hsl_denoise != 0.0 {
            let mut out = vec![0.0_f32; pixel_count];
            for (chunk_index, chunk) in frame.chunks(CHECKPOINT_PIXELS).enumerate() {
                checkpoint().map_err(IntegratedColorExecutionError::Checkpoint)?;
                let start = chunk_index * CHECKPOINT_PIXELS;
                for (offset, _pixel) in chunk.iter().enumerate() {
                    let index = start + offset;
                    if pre[index][3] == 0.0 {
                        continue;
                    }
                    let row = index / width;
                    let column = index % width;
                    let first_row = row.saturating_sub(1);
                    let last_row = (row + 1).min(height - 1);
                    let first_column = column.saturating_sub(1);
                    let last_column = (column + 1).min(width - 1);
                    let mut values = [0.0_f32; 9];
                    let mut length = 0;
                    for neighbour_row in first_row..=last_row {
                        for neighbour_column in first_column..=last_column {
                            let neighbour_index = neighbour_row * width + neighbour_column;
                            if pre[neighbour_index][3] != 0.0 {
                                values[length] = raw[neighbour_index];
                                length += 1;
                            }
                        }
                    }
                    // The eligible centre is always included.
                    values[..length].sort_unstable_by(f32::total_cmp);
                    let median = if length % 2 == 1 {
                        values[length / 2]
                    } else {
                        0.5 * (values[length / 2 - 1] + values[length / 2])
                    };
                    out[index] =
                        raw[index] + (parameters.hsl_denoise / 100.0) * (median - raw[index]);
                }
            }
            drop(raw);
            out
        } else {
            raw
        };
        let blurred: Vec<f32> = if parameters.hsl_blur > 0.0 {
            let radius = hsl_blur_radius(parameters.hsl_blur);
            let mut horizontal = vec![0.0_f32; pixel_count];
            for (chunk_index, chunk) in frame.chunks(CHECKPOINT_PIXELS).enumerate() {
                checkpoint().map_err(IntegratedColorExecutionError::Checkpoint)?;
                let start = chunk_index * CHECKPOINT_PIXELS;
                for (offset, _pixel) in chunk.iter().enumerate() {
                    let index = start + offset;
                    if pre[index][3] == 0.0 {
                        continue;
                    }
                    let row = index / width;
                    let column = index % width;
                    let first_column = column.saturating_sub(radius);
                    let last_column = (column + radius).min(width - 1);
                    let mut sum = 0.0_f32;
                    let mut count = 0_u32;
                    for neighbour_column in first_column..=last_column {
                        let neighbour_index = row * width + neighbour_column;
                        if pre[neighbour_index][3] == 0.0 {
                            continue;
                        }
                        sum += denoised[neighbour_index];
                        count += 1;
                    }
                    horizontal[index] = if count == 0 {
                        denoised[index]
                    } else {
                        sum / count as f32
                    };
                }
            }
            // The horizontal pass has consumed every source mask value.
            let mut out = denoised;
            for (chunk_index, chunk) in frame.chunks(CHECKPOINT_PIXELS).enumerate() {
                checkpoint().map_err(IntegratedColorExecutionError::Checkpoint)?;
                let start = chunk_index * CHECKPOINT_PIXELS;
                for (offset, _pixel) in chunk.iter().enumerate() {
                    let index = start + offset;
                    if pre[index][3] == 0.0 {
                        continue;
                    }
                    let row = index / width;
                    let column = index % width;
                    let first_row = row.saturating_sub(radius);
                    let last_row = (row + radius).min(height - 1);
                    let mut sum = 0.0_f32;
                    let mut count = 0_u32;
                    for neighbour_row in first_row..=last_row {
                        let neighbour_index = neighbour_row * width + column;
                        if pre[neighbour_index][3] == 0.0 {
                            continue;
                        }
                        sum += horizontal[neighbour_index];
                        count += 1;
                    }
                    out[index] = if count == 0 {
                        out[index]
                    } else {
                        sum / count as f32
                    };
                }
            }
            out
        } else {
            denoised
        };
        Some(blurred)
    } else {
        None
    };
    let mask_at =
        |index: usize| refined.as_ref().map_or(1.0, |mask| grade.effective_mask(mask[index]));

    // Show Mask is terminal: eligible pixels that reached Stage C publish the
    // effective mask as gray RGB and skip local correction and vignette. A
    // pixel whose Stage A/B intermediate was non-finite keeps its original bits.
    if parameters.hsl_show_mask {
        for (chunk_index, chunk) in frame.chunks_mut(CHECKPOINT_PIXELS).enumerate() {
            checkpoint().map_err(IntegratedColorExecutionError::Checkpoint)?;
            let start = chunk_index * CHECKPOINT_PIXELS;
            for (offset, pixel) in chunk.iter_mut().enumerate() {
                let index = start + offset;
                if pre[index][3] != 1.0 {
                    continue;
                }
                let mask = mask_at(index);
                let alpha = pixel[3];
                *pixel = [mask, mask, mask, alpha];
            }
        }
        checkpoint().map_err(IntegratedColorExecutionError::Checkpoint)?;
        return Ok(());
    }

    let correction_active = grade.correction_is_active();
    let local_sharpen_spatial = correction_active && parameters.hsl_correction_sharpen != 0.0;
    // A failed correction with a nonzero mask must restore the original.
    // Reuse the existing fallback flag after mask construction. In a zero
    // mask lane the published pre value stays valid, and q still contributes
    // the original RGB to neighbouring means. Peak: pre(4) + mask(1) + q(3).
    let mut q_scratch = None;
    if local_sharpen_spatial {
        let mut q = vec![[0.0_f32; 3]; pixel_count];
        for (chunk_index, chunk) in frame.chunks(CHECKPOINT_PIXELS).enumerate() {
            checkpoint().map_err(IntegratedColorExecutionError::Checkpoint)?;
            let start = chunk_index * CHECKPOINT_PIXELS;
            for (offset, pixel) in chunk.iter().enumerate() {
                let index = start + offset;
                let flag = pre[index][3];
                if flag == 0.0 {
                    continue;
                }
                if flag != 1.0 {
                    // Stage B failed: this eligible pixel's fallback RGB is its
                    // original RGB and that is its contribution to a mean.
                    q[index] = [pixel[0], pixel[1], pixel[2]];
                    continue;
                }
                let pre_rgb = [pre[index][0], pre[index][1], pre[index][2]];
                match grade.correction_pre_sharpen(pre_rgb) {
                    Some(value) if all_finite(value) => {
                        q[index] = value;
                    }
                    _ => {
                        q[index] = [pixel[0], pixel[1], pixel[2]];
                        if mask_at(index) != 0.0 {
                            pre[index][3] = -1.0;
                        }
                    }
                }
            }
        }
        q_scratch = Some(q);
    }

    // Final output pass. The frame still holds the original pixels, so every
    // fail-closed branch simply `continue`s and publishes the original bits.
    for (chunk_index, chunk) in frame.chunks_mut(CHECKPOINT_PIXELS).enumerate() {
        checkpoint().map_err(IntegratedColorExecutionError::Checkpoint)?;
        let start = chunk_index * CHECKPOINT_PIXELS;
        for (offset, pixel) in chunk.iter_mut().enumerate() {
            let index = start + offset;
            if pre[index][3] != 1.0 {
                continue;
            }
            let pre_rgb = [pre[index][0], pre[index][1], pre[index][2]];
            let mask = mask_at(index);
            let mut x = pre_rgb;
            if correction_active && mask != 0.0 {
                let corrected: Option<[f32; 3]> = if let Some(q) = &q_scratch {
                    let q0 = q[index];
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
                            let neighbour_index = neighbour_row * width + neighbour_column;
                            if pre[neighbour_index][3] == 0.0 {
                                continue;
                            }
                            let value = q[neighbour_index];
                            sum[0] += value[0];
                            sum[1] += value[1];
                            sum[2] += value[2];
                            count += 1;
                        }
                    }
                    if count == 0 {
                        None
                    } else {
                        let mean = [
                            sum[0] / count as f32,
                            sum[1] / count as f32,
                            sum[2] / count as f32,
                        ];
                        grade.correction_after_sharpen(q0, mean)
                    }
                } else {
                    grade.correction_value(pre_rgb)
                };
                match corrected {
                    Some(value) if all_finite(value) => {
                        if mask == 1.0 {
                            x = value;
                        } else {
                            let mixed = [
                                pre_rgb[0] + mask * (value[0] - pre_rgb[0]),
                                pre_rgb[1] + mask * (value[1] - pre_rgb[1]),
                                pre_rgb[2] + mask * (value[2] - pre_rgb[2]),
                            ];
                            if !all_finite(mixed) {
                                continue;
                            }
                            x = mixed;
                        }
                    }
                    _ => continue,
                }
            }
            let out = match grade.apply_vignette(x, index % width, index / width, width, height) {
                Some(value) => value,
                None => continue,
            };
            if !all_finite(out) {
                continue;
            }
            *pixel = [out[0], out[1], out[2], pixel[3]];
        }
    }
    checkpoint().map_err(IntegratedColorExecutionError::Checkpoint)?;
    Ok(())
}

fn sample_curves(
    effect: &EffectNode,
    time: TimelineTime,
    space: WorkingColorSpace,
) -> Result<Option<crate::PreparedColorCurves>, IntegratedColorError> {
    use mondrian_core::NormalizedCurve;
    let read = |parameter: &'static str| {
        effect
            .evaluate_curve_parameter(&integrated_color_parameter_id(parameter), time)
            .ok_or(IntegratedColorError::WrongType { parameter })
    };
    let neutral = NormalizedCurve::flat(0.5).expect("neutral secondary curve");
    let values = [
        read("hue_vs_saturation")?,
        read("hue_vs_hue")?,
        read("hue_vs_luma")?,
        read("luma_vs_saturation")?,
        read("saturation_vs_saturation")?,
    ];
    match effect.evaluate_parameter(&integrated_color_parameter_id("curves_enabled"), time) {
        Some(PropertyValue::Bool(false)) => return Ok(None),
        Some(PropertyValue::Bool(true)) => {}
        _ => return Err(IntegratedColorError::WrongType { parameter: "curves_enabled" }),
    }
    if values.iter().all(|value| value == &neutral) {
        return Ok(None);
    }
    let identity = NormalizedCurve::identity();
    let curves = crate::PreparedColorCurves::new(
        crate::ColorCurvesAuthoring {
            mode: crate::ColorCurvesMode::Rgb,
            master: &identity,
            red: &identity,
            green: &identity,
            blue: &identity,
            hue_vs_saturation: &values[0],
            hue_vs_hue: &values[1],
            hue_vs_luma: &values[2],
            luma_vs_saturation: &values[3],
            saturation_vs_saturation: &values[4],
            saturation_vs_luma: &neutral,
        },
        space,
    );
    Ok((!curves.is_identity()).then_some(curves))
}

/// Retain one fused scalar/spatial grade unless an intermediate sampled
/// operation separates creative output from the secondary key.
#[derive(Debug)]
pub struct IntegratedStages {
    pub before: Option<IntegratedColorGrade>,
    pub curves: Option<crate::PreparedColorCurves>,
    pub wheels: Option<crate::PreparedHdrGrading>,
    pub after: Option<IntegratedColorGrade>,
}

/// Compile a complete authoring snapshot in evaluation order.
pub fn integrated_stages(
    effect: &EffectNode,
    time: TimelineTime,
    space: WorkingColorSpace,
) -> Result<IntegratedStages, IntegratedColorError> {
    let IntegratedSnapshot { base: grade, wheels } =
        integrated_color_grade_from_node(effect, time, space)?;
    let curves = sample_curves(effect, time, space)?;
    let wheels = wheels.map(|wheels| wheels.prepare(space));
    if curves.is_none() && wheels.is_none() {
        return Ok(IntegratedStages {
            before: (!grade.is_identity()).then_some(grade),
            curves: None,
            wheels: None,
            after: None,
        });
    }
    let IntegratedColorParameters {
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
        look,
        look_intensity,
        faded_film,
        creative_sharpen,
        vibrance,
        creative_saturation,
        tint_balance,
        hsl_set_color,
        hsl_add_color,
        hsl_remove_color,
        hsl_show_mask,
        hsl_invert_mask,
        hsl_denoise,
        hsl_blur,
        hsl_correction_temperature,
        hsl_correction_tint,
        hsl_correction_contrast,
        hsl_correction_sharpen,
        hsl_correction_saturation,
        vignette_amount,
        vignette_midpoint,
        vignette_roundness,
        vignette_feather,
    } = grade.parameters;
    let before = IntegratedColorGrade::new(
        IntegratedColorParameters {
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
            look,
            look_intensity,
            faded_film,
            creative_sharpen,
            vibrance,
            creative_saturation,
            tint_balance,
            ..IntegratedColorParameters::documented_defaults()
        },
        space,
    )?;
    let after = IntegratedColorGrade::new(
        IntegratedColorParameters {
            hsl_set_color,
            hsl_add_color,
            hsl_remove_color,
            hsl_show_mask,
            hsl_invert_mask,
            hsl_denoise,
            hsl_blur,
            hsl_correction_temperature,
            hsl_correction_tint,
            hsl_correction_contrast,
            hsl_correction_sharpen,
            hsl_correction_saturation,
            vignette_amount,
            vignette_midpoint,
            vignette_roundness,
            vignette_feather,
            ..IntegratedColorParameters::documented_defaults()
        },
        space,
    )?;
    Ok(IntegratedStages {
        before: (!before.is_identity()).then_some(before),
        curves,
        wheels,
        after: (!after.is_identity()).then_some(after),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EffectNodeExt, EffectRenderOp};

    const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;
    type ParameterMutation = fn(&mut IntegratedColorParameters);

    fn bits3(rgb: [f32; 3]) -> [u32; 3] {
        [rgb[0].to_bits(), rgb[1].to_bits(), rgb[2].to_bits()]
    }

    fn bits4(pixel: [f32; 4]) -> [u32; 4] {
        pixel.map(f32::to_bits)
    }

    fn grade(mutate: impl FnOnce(&mut IntegratedColorParameters)) -> IntegratedColorGrade {
        IntegratedColorGrade::new(parameters_with(mutate), WS).expect("valid test grade")
    }

    fn parameters_with(
        mutate: impl FnOnce(&mut IntegratedColorParameters),
    ) -> IntegratedColorParameters {
        let mut parameters = IntegratedColorParameters::default();
        mutate(&mut parameters);
        parameters
    }

    fn active_parameters() -> IntegratedColorParameters {
        IntegratedColorParameters {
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
            look: IntegratedColorLook::WarmFilm,
            look_intensity: 120.0,
            faded_film: 20.0,
            creative_sharpen: 40.0,
            vibrance: 25.0,
            creative_saturation: 120.0,
            tint_balance: 15.0,
            hsl_set_color: [0.8, 0.1, 0.1, 1.0],
            hsl_add_color: [0.1, 0.8, 0.1, 1.0],
            hsl_remove_color: [0.1, 0.1, 0.8, 1.0],
            hsl_show_mask: false,
            hsl_invert_mask: false,
            hsl_denoise: 30.0,
            hsl_blur: 40.0,
            hsl_correction_temperature: 15.0,
            hsl_correction_tint: -10.0,
            hsl_correction_contrast: 20.0,
            hsl_correction_sharpen: 25.0,
            hsl_correction_saturation: 115.0,
            vignette_amount: -1.25,
            vignette_midpoint: 45.0,
            vignette_roundness: 20.0,
            vignette_feather: 35.0,
        }
    }

    #[test]
    fn documented_defaults_are_exact_and_the_default_grade_is_the_identity() {
        let defaults = IntegratedColorParameters::documented_defaults();
        assert_eq!(defaults, IntegratedColorParameters::default());
        assert!(!defaults.high_dynamic_range);
        assert_eq!(defaults.basic_hdr_white, 100.0);
        assert_eq!(
            defaults.white_balance,
            [
                INTEGRATED_COLOR_DEFAULT_GRAY,
                INTEGRATED_COLOR_DEFAULT_GRAY,
                INTEGRATED_COLOR_DEFAULT_GRAY,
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
        assert_eq!(defaults.look, IntegratedColorLook::None);
        assert_eq!(defaults.look_intensity, 100.0);
        assert_eq!(defaults.faded_film, 0.0);
        assert_eq!(defaults.creative_sharpen, 0.0);
        assert_eq!(defaults.vibrance, 0.0);
        assert_eq!(defaults.creative_saturation, 100.0);
        assert_eq!(defaults.tint_balance, 0.0);
        assert_eq!(defaults.hsl_set_color, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(defaults.hsl_add_color, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(defaults.hsl_remove_color, [0.0, 0.0, 0.0, 1.0]);
        assert!(!defaults.hsl_show_mask);
        assert!(!defaults.hsl_invert_mask);
        assert_eq!(defaults.hsl_denoise, 0.0);
        assert_eq!(defaults.hsl_blur, 0.0);
        assert_eq!(defaults.hsl_correction_temperature, 0.0);
        assert_eq!(defaults.hsl_correction_tint, 0.0);
        assert_eq!(defaults.hsl_correction_contrast, 0.0);
        assert_eq!(defaults.hsl_correction_sharpen, 0.0);
        assert_eq!(defaults.hsl_correction_saturation, 100.0);
        assert_eq!(defaults.vignette_amount, 0.0);
        assert_eq!(defaults.vignette_midpoint, 50.0);
        assert_eq!(defaults.vignette_roundness, 0.0);
        assert_eq!(defaults.vignette_feather, 50.0);
        let default_grade = IntegratedColorGrade::default();
        assert_eq!(default_grade.parameters(), &defaults);
        assert_eq!(default_grade.working_color_space(), WS);
        assert_eq!(
            default_grade.luminance_coefficients(),
            WS.luminance_coefficients()
        );
        assert_eq!(default_grade.estimated_cost(), 12);
        assert!(default_grade.is_identity());
        assert_eq!(INTEGRATED_COLOR_ESTIMATED_COST, 12);
        assert_eq!(INTEGRATED_COLOR_MAX_SCRATCH_FRAMES, 2);
        assert_eq!(INTEGRATED_COLOR_STAGE_A_PARAMETER_IDS.len(), 13);
        assert_eq!(INTEGRATED_COLOR_STAGE_B_PARAMETER_IDS.len(), 7);
        assert_eq!(INTEGRATED_COLOR_STAGE_C_PARAMETER_IDS.len(), 16);
        assert_eq!(INTEGRATED_COLOR_PARAMETER_IDS.len(), 63);
        assert_eq!(
            &INTEGRATED_COLOR_PARAMETER_IDS[3..16],
            &INTEGRATED_COLOR_STAGE_A_PARAMETER_IDS
        );
        assert_eq!(
            &INTEGRATED_COLOR_PARAMETER_IDS[21..28],
            &INTEGRATED_COLOR_STAGE_B_PARAMETER_IDS
        );
        assert_eq!(
            [
                &INTEGRATED_COLOR_PARAMETER_IDS[46..58],
                &INTEGRATED_COLOR_PARAMETER_IDS[59..]
            ]
            .concat()
            .as_slice(),
            &INTEGRATED_COLOR_STAGE_C_PARAMETER_IDS
        );
        assert_eq!(
            &INTEGRATED_COLOR_PARAMETER_IDS[34..45],
            &[
                "wheels_enabled",
                "wheels_hdr_white",
                "hdr_range",
                "shadow_wheel",
                "shadow_exposure",
                "midtone_wheel",
                "midtone_exposure",
                "highlight_wheel",
                "highlight_exposure",
                "specular_wheel",
                "specular_exposure",
            ]
        );
        assert_eq!(INTEGRATED_COLOR_DEFAULT_GRAY, 192.0 / 255.0);
        assert_eq!(INTEGRATED_COLOR_PIVOT, 0.18);
        assert!(!default_grade.uses_spatial_sharpen());
        assert!(!default_grade.uses_spatial_pass());
    }

    #[test]
    fn identity_truth_table_ignores_only_documented_inert_bits() {
        let inert: [fn(&mut IntegratedColorParameters); 19] = [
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
                p.look = IntegratedColorLook::TealOrange;
                p.look_intensity = 0.0;
            },
            |p| p.look_intensity = 200.0,
            |p| {
                p.look = IntegratedColorLook::Monochrome;
                p.look_intensity = -0.0;
            },
            |p| p.hsl_set_color = [1.0, 0.0, 0.0, 1.0],
            |p| p.hsl_add_color = [0.0, 1.0, 0.0, 1.0],
            |p| p.hsl_remove_color = [0.0, 0.0, 1.0, 1.0],
            |p| p.hsl_invert_mask = true,
            |p| p.hsl_denoise = 100.0,
            |p| p.hsl_blur = 1000.0,
            |p| {
                p.hsl_show_mask = false;
                p.hsl_correction_temperature = 0.0;
                p.hsl_correction_tint = 0.0;
                p.hsl_correction_contrast = 0.0;
                p.hsl_correction_sharpen = 0.0;
                p.hsl_correction_saturation = 100.0;
                p.vignette_amount = 0.0;
                p.vignette_midpoint = 0.0;
                p.vignette_roundness = -100.0;
                p.vignette_feather = 0.0;
            },
            |p| {
                p.hsl_set_color = [0.9, 0.2, 0.1, 0.5];
                p.vignette_midpoint = 100.0;
            },
            |p| {
                p.vignette_midpoint = 0.0;
                p.vignette_roundness = 100.0;
                p.vignette_feather = 0.0;
            },
        ];
        for mutate in inert {
            let grade = grade(mutate);
            assert!(grade.is_identity(), "inert bit must stay identity");
        }
        let active: [fn(&mut IntegratedColorParameters); 28] = [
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
            |p| p.look = IntegratedColorLook::WarmFilm,
            |p| {
                p.look = IntegratedColorLook::TealOrange;
                p.look_intensity = 50.0;
            },
            |p| p.faded_film = 0.1,
            |p| p.creative_sharpen = 0.1,
            |p| p.vibrance = 0.1,
            |p| p.creative_saturation = 99.9,
            |p| p.tint_balance = 0.1,
            |p| {
                p.look = IntegratedColorLook::Monochrome;
                p.look_intensity = 10.0;
            },
            |p| p.hsl_show_mask = true,
            |p| p.hsl_correction_temperature = 0.1,
            |p| p.hsl_correction_tint = 0.1,
            |p| p.hsl_correction_contrast = 0.1,
            |p| p.hsl_correction_sharpen = 0.1,
            |p| p.hsl_correction_saturation = 99.9,
            |p| p.vignette_amount = 0.01,
            |p| p.vignette_amount = -0.01,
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
        assert!(!IntegratedColorGrade::new(white_with_tone, WS).unwrap().is_identity());
        // A look chosen with zero intensity is inert; the same non-none look
        // with the default intensity is not; and a non-default intensity with
        // look none is inert.
        assert!(!grade(|p| p.look = IntegratedColorLook::WarmFilm).is_identity());
        assert!(grade(|p| {
            p.look = IntegratedColorLook::WarmFilm;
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
            IntegratedColorGrade::new(p, WS),
            Err(IntegratedColorError::NonFinite { parameter: "basic_hdr_white" })
        );
        p.basic_hdr_white = 100.0;
        assert_eq!(
            IntegratedColorGrade::new(p, WS),
            Err(IntegratedColorError::NonFinite { parameter: "white_balance" })
        );
        p.white_balance = [0.5; 4];
        p.temperature = f32::INFINITY;
        p.contrast = f32::NAN;
        assert_eq!(
            IntegratedColorGrade::new(p, WS),
            Err(IntegratedColorError::NonFinite { parameter: "temperature" })
        );
        p.temperature = 0.0;
        assert_eq!(
            IntegratedColorGrade::new(p, WS),
            Err(IntegratedColorError::NonFinite { parameter: "contrast" })
        );
        p.contrast = -150.001;
        assert_eq!(
            IntegratedColorGrade::new(p, WS),
            Err(IntegratedColorError::OutOfRange { parameter: "contrast" })
        );
        p.contrast = 0.0;
        p.white_balance = [1.1, 0.5, 0.5, 1.0];
        assert_eq!(
            IntegratedColorGrade::new(p, WS),
            Err(IntegratedColorError::OutOfRange { parameter: "white_balance" })
        );

        let endpoint = parameters_with(|endpoint| {
            endpoint.high_dynamic_range = true;
            endpoint.basic_hdr_white = INTEGRATED_COLOR_MAX_HDR_WHITE;
            endpoint.white_balance = [1.0, 0.0, 1.0, 0.0];
            endpoint.temperature = INTEGRATED_COLOR_MAX_TEMPERATURE;
            endpoint.tint = INTEGRATED_COLOR_MIN_TEMPERATURE;
            endpoint.basic_saturation = INTEGRATED_COLOR_MIN_SATURATION;
            endpoint.exposure = INTEGRATED_COLOR_MAX_EXPOSURE;
            endpoint.contrast = INTEGRATED_COLOR_MAX_TONE;
            endpoint.highlights = INTEGRATED_COLOR_MIN_TONE;
            endpoint.shadows = INTEGRATED_COLOR_MAX_TONE;
            endpoint.whites = INTEGRATED_COLOR_MIN_TONE;
            endpoint.blacks = INTEGRATED_COLOR_MAX_TONE;
            endpoint.hdr_specular = INTEGRATED_COLOR_MIN_TONE;
        });
        assert!(
            IntegratedColorGrade::new(endpoint, WS).is_ok(),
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
                IntegratedColorGrade::new(parameters_with(mutate), WS),
                Err(IntegratedColorError::NonFinite { parameter })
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
                IntegratedColorGrade::new(parameters_with(mutate), WS),
                Err(IntegratedColorError::OutOfRange { parameter })
            );
        }
        // A later Stage A error wins over any Stage B error; within Stage B,
        // earlier controls win over later ones.
        let stage_a_first = parameters_with(|p| {
            p.look_intensity = f32::NAN;
            p.contrast = 150.1;
        });
        assert_eq!(
            IntegratedColorGrade::new(stage_a_first, WS),
            Err(IntegratedColorError::OutOfRange { parameter: "contrast" })
        );
        let stage_b_order = parameters_with(|p| {
            p.look_intensity = f32::NAN;
            p.faded_film = f32::NAN;
        });
        assert_eq!(
            IntegratedColorGrade::new(stage_b_order, WS),
            Err(IntegratedColorError::NonFinite { parameter: "look_intensity" })
        );
        let stage_b_order_late = parameters_with(|p| {
            p.creative_sharpen = f32::INFINITY;
            p.creative_saturation = -1.0;
        });
        assert_eq!(
            IntegratedColorGrade::new(stage_b_order_late, WS),
            Err(IntegratedColorError::NonFinite { parameter: "creative_sharpen" })
        );
        let stage_b_endpoint = parameters_with(|endpoint| {
            endpoint.look = IntegratedColorLook::TealOrange;
            endpoint.look_intensity = INTEGRATED_COLOR_MAX_LOOK_INTENSITY;
            endpoint.faded_film = INTEGRATED_COLOR_MAX_FADED_FILM;
            endpoint.creative_sharpen = INTEGRATED_COLOR_MIN_CREATIVE_SHARPEN;
            endpoint.vibrance = INTEGRATED_COLOR_MIN_VIBRANCE;
            endpoint.creative_saturation = INTEGRATED_COLOR_MAX_CREATIVE_SATURATION;
            endpoint.tint_balance = INTEGRATED_COLOR_MIN_TINT_BALANCE;
        });
        let endpoint_grade = IntegratedColorGrade::new(stage_b_endpoint, WS)
            .expect("all Stage B inclusive endpoints must validate");
        assert_eq!(endpoint_grade.parameters().look_intensity, 200.0);
        assert_eq!(endpoint_grade.parameters().faded_film, 150.0);
        assert_eq!(endpoint_grade.parameters().creative_sharpen, -100.0);
        assert_eq!(endpoint_grade.parameters().vibrance, -100.0);
        assert_eq!(endpoint_grade.parameters().creative_saturation, 300.0);
        assert_eq!(endpoint_grade.parameters().tint_balance, -150.0);

        // Stage C validation uses the same schema-order, fail-closed contract:
        // non-finite before range within each control, inclusive endpoints
        // accepted.
        let stage_c_nonfinite: [(&'static str, ParameterMutation); 11] = [
            ("hsl_denoise", |p| p.hsl_denoise = f32::NAN),
            ("hsl_blur", |p| p.hsl_blur = f32::INFINITY),
            ("hsl_correction_temperature", |p| {
                p.hsl_correction_temperature = f32::NEG_INFINITY
            }),
            ("hsl_correction_tint", |p| p.hsl_correction_tint = f32::NAN),
            ("hsl_correction_contrast", |p| {
                p.hsl_correction_contrast = f32::INFINITY
            }),
            ("hsl_correction_sharpen", |p| {
                p.hsl_correction_sharpen = f32::NEG_INFINITY
            }),
            ("hsl_correction_saturation", |p| {
                p.hsl_correction_saturation = f32::NAN
            }),
            ("vignette_amount", |p| p.vignette_amount = f32::INFINITY),
            ("vignette_midpoint", |p| p.vignette_midpoint = f32::NAN),
            ("vignette_roundness", |p| {
                p.vignette_roundness = f32::NEG_INFINITY
            }),
            ("vignette_feather", |p| p.vignette_feather = f32::NAN),
        ];
        for (parameter, mutate) in stage_c_nonfinite {
            assert_eq!(
                IntegratedColorGrade::new(parameters_with(mutate), WS),
                Err(IntegratedColorError::NonFinite { parameter })
            );
        }
        let stage_c_out_of_range: [(&'static str, ParameterMutation); 22] = [
            ("hsl_denoise", |p| p.hsl_denoise = -0.1),
            ("hsl_denoise", |p| p.hsl_denoise = 100.1),
            ("hsl_blur", |p| p.hsl_blur = -0.1),
            ("hsl_blur", |p| p.hsl_blur = 1000.1),
            ("hsl_correction_temperature", |p| {
                p.hsl_correction_temperature = -300.1
            }),
            ("hsl_correction_temperature", |p| {
                p.hsl_correction_temperature = 300.1
            }),
            ("hsl_correction_tint", |p| p.hsl_correction_tint = -300.1),
            ("hsl_correction_tint", |p| p.hsl_correction_tint = 300.1),
            ("hsl_correction_contrast", |p| {
                p.hsl_correction_contrast = -150.1
            }),
            ("hsl_correction_contrast", |p| {
                p.hsl_correction_contrast = 150.1
            }),
            ("hsl_correction_sharpen", |p| {
                p.hsl_correction_sharpen = -100.1
            }),
            ("hsl_correction_sharpen", |p| {
                p.hsl_correction_sharpen = 100.1
            }),
            ("hsl_correction_saturation", |p| {
                p.hsl_correction_saturation = -0.1
            }),
            ("hsl_correction_saturation", |p| {
                p.hsl_correction_saturation = 300.1
            }),
            ("vignette_amount", |p| p.vignette_amount = -5.01),
            ("vignette_amount", |p| p.vignette_amount = 5.01),
            ("vignette_midpoint", |p| p.vignette_midpoint = -0.1),
            ("vignette_midpoint", |p| p.vignette_midpoint = 100.1),
            ("vignette_roundness", |p| p.vignette_roundness = -100.1),
            ("vignette_roundness", |p| p.vignette_roundness = 100.1),
            ("vignette_feather", |p| p.vignette_feather = -0.1),
            ("vignette_feather", |p| p.vignette_feather = 100.1),
        ];
        for (parameter, mutate) in stage_c_out_of_range {
            assert_eq!(
                IntegratedColorGrade::new(parameters_with(mutate), WS),
                Err(IntegratedColorError::OutOfRange { parameter })
            );
        }
        for parameter in ["hsl_set_color", "hsl_add_color", "hsl_remove_color"] {
            for channel in 0..4 {
                let mut nonfinite = parameters_with(|_| {});
                get_color_mut(&mut nonfinite, parameter)[channel] = f32::NAN;
                assert_eq!(
                    IntegratedColorGrade::new(nonfinite, WS),
                    Err(IntegratedColorError::NonFinite { parameter })
                );
                let mut out_of_range = parameters_with(|_| {});
                get_color_mut(&mut out_of_range, parameter)[channel] = 1.1;
                assert_eq!(
                    IntegratedColorGrade::new(out_of_range, WS),
                    Err(IntegratedColorError::OutOfRange { parameter })
                );
            }
        }
        let stage_c_order = parameters_with(|p| {
            p.hsl_denoise = f32::NAN;
            p.hsl_set_color[0] = f32::NAN;
        });
        assert_eq!(
            IntegratedColorGrade::new(stage_c_order, WS),
            Err(IntegratedColorError::NonFinite { parameter: "hsl_set_color" })
        );
        let stage_c_order_late = parameters_with(|p| {
            p.vignette_amount = 10.0;
            p.hsl_correction_saturation = -1.0;
        });
        assert_eq!(
            IntegratedColorGrade::new(stage_c_order_late, WS),
            Err(IntegratedColorError::OutOfRange { parameter: "hsl_correction_saturation" })
        );
        let stage_c_endpoint = parameters_with(|endpoint| {
            endpoint.hsl_set_color = [0.0, 0.0, 0.0, 0.0];
            endpoint.hsl_add_color = [1.0, 1.0, 1.0, 1.0];
            endpoint.hsl_remove_color = [1.0, 0.0, 0.5, 0.5];
            endpoint.hsl_denoise = INTEGRATED_COLOR_MAX_HSL_DENOISE;
            endpoint.hsl_blur = INTEGRATED_COLOR_MAX_HSL_BLUR;
            endpoint.hsl_correction_temperature = INTEGRATED_COLOR_MIN_TEMPERATURE;
            endpoint.hsl_correction_tint = INTEGRATED_COLOR_MAX_TEMPERATURE;
            endpoint.hsl_correction_contrast = INTEGRATED_COLOR_MIN_TONE;
            endpoint.hsl_correction_sharpen = INTEGRATED_COLOR_MAX_CREATIVE_SHARPEN;
            endpoint.hsl_correction_saturation = INTEGRATED_COLOR_MAX_SATURATION;
            endpoint.vignette_amount = INTEGRATED_COLOR_MIN_VIGNETTE_AMOUNT;
            endpoint.vignette_midpoint = INTEGRATED_COLOR_MAX_VIGNETTE_MIDPOINT;
            endpoint.vignette_roundness = INTEGRATED_COLOR_MIN_VIGNETTE_ROUNDNESS;
            endpoint.vignette_feather = INTEGRATED_COLOR_MAX_VIGNETTE_FEATHER;
        });
        let stage_c_endpoint_grade = IntegratedColorGrade::new(stage_c_endpoint, WS)
            .expect("all Stage C inclusive endpoints must validate");
        assert_eq!(stage_c_endpoint_grade.parameters().hsl_blur, 1000.0);
        assert_eq!(stage_c_endpoint_grade.parameters().vignette_amount, -5.0);
        assert_eq!(stage_c_endpoint_grade.parameters().vignette_feather, 100.0);
    }

    fn get_color_mut<'a>(
        parameters: &'a mut IntegratedColorParameters,
        parameter: &str,
    ) -> &'a mut [f32; 4] {
        match parameter {
            "hsl_set_color" => &mut parameters.hsl_set_color,
            "hsl_add_color" => &mut parameters.hsl_add_color,
            "hsl_remove_color" => &mut parameters.hsl_remove_color,
            _ => panic!("unknown color parameter {parameter}"),
        }
    }

    #[test]
    fn pixel_eligibility_nonfinite_inputs_and_intermediate_overflow_return_input_bits() {
        let default_grade = IntegratedColorGrade::default();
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

        let active = IntegratedColorGrade::new(active_parameters(), WS).expect("active grade");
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
        let active = IntegratedColorGrade::new(active_parameters(), WS).expect("active grade");
        let point_only = grade(|p| p.creative_sharpen = 0.0);
        assert!(active.uses_spatial_sharpen());
        assert!(!point_only.uses_spatial_sharpen());
        assert!(active.uses_spatial_pass());
        assert!(!point_only.uses_spatial_pass());
        let pixels = vec![
            [0.8_f32, 0.2, 0.1, 1.0],
            [0.2, 0.4, 0.6, 0.0],
            [2.0, -0.1, 0.5, 0.25],
            [0.3, 0.1, 0.9, 0.5],
        ];
        // A point-only grade (including every Stage A-only grade) still equals
        // the per-pixel entry on a multi-pixel frame and allocates no scratch.
        let mut point_frame = pixels.clone();
        assert!(integrated_color_frame_f32(
            &mut point_frame,
            2,
            2,
            &point_only
        ));
        for (source, actual) in pixels.iter().zip(point_frame.iter()) {
            assert_eq!(bits4(*actual), bits4(point_only.apply_pixel(*source)));
        }
        // The spatial sharpen grade equals the controlled kernel and preserves
        // every alpha bit. It does not equal the 1x1 per-pixel entry because
        // its neighbours matter.
        let mut frame = pixels.clone();
        assert!(integrated_color_frame_f32(&mut frame, 2, 2, &active));
        let mut controlled_frame = pixels.clone();
        apply_integrated_color_rgba_f32_controlled(
            &mut controlled_frame,
            2,
            2,
            &active,
            &mut || Ok::<(), std::convert::Infallible>(()),
        )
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
        assert!(!integrated_color_frame_f32(&mut untouched, 0, 2, &active));
        assert!(!integrated_color_frame_f32(&mut untouched, 2, 0, &active));
        assert!(!integrated_color_frame_f32(&mut untouched, 3, 2, &active));
        assert!(!integrated_color_frame_f32(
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
        apply_integrated_color_rgba_f32_controlled(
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
            apply_integrated_color_rgba_f32_controlled(&mut small, 2, 2, &active, &mut infallible),
            Err(IntegratedColorExecutionError::FrameTooSmall { expected: 4, actual: 3 })
        );
        assert_eq!(
            apply_integrated_color_rgba_f32_controlled(
                &mut small,
                usize::MAX,
                2,
                &active,
                &mut infallible
            ),
            Err(IntegratedColorExecutionError::ExtentOverflow)
        );
        let mut zero = Vec::new();
        assert!(apply_integrated_color_rgba_f32_controlled(
            &mut zero,
            0,
            3,
            &active,
            &mut infallible
        )
        .is_ok());

        // Entry checkpoint cancellation.
        let mut cancel_entry = pixels.clone();
        let before = cancel_entry.clone();
        let mut calls = 0usize;
        let result = apply_integrated_color_rgba_f32_controlled(
            &mut cancel_entry,
            2,
            2,
            &active,
            &mut || {
                calls += 1;
                Err("entry cancel")
            },
        );
        assert_eq!(
            result,
            Err(IntegratedColorExecutionError::Checkpoint("entry cancel"))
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
        let result = apply_integrated_color_rgba_f32_controlled(
            &mut cancelled,
            100,
            50,
            &active,
            &mut || {
                calls += 1;
                if calls >= 3 {
                    Err("chunk cancel")
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(
            result,
            Err(IntegratedColorExecutionError::Checkpoint("chunk cancel"))
        );
        assert_eq!(calls, 3);
        // A non-cancelled all-active spatial run polls entry + eight two-chunk
        // passes (B before, B pre, raw mask, median, blur h, blur v, q,
        // output) + final = 18 times and equals the frame helper.
        let mut controlled = large.clone();
        let mut calls = 0usize;
        apply_integrated_color_rgba_f32_controlled(&mut controlled, 100, 50, &active, &mut || {
            calls += 1;
            Ok::<(), &'static str>(())
        })
        .expect("non-cancelled run");
        assert_eq!(
            calls, 18,
            "all-active spatial: entry + 8 two-chunk passes + final"
        );
        let mut helper = large.clone();
        assert!(integrated_color_frame_f32(&mut helper, 100, 50, &active));
        assert_eq!(controlled, helper);
        // The point-only path keeps the Stage A cadence (four polls) and has no
        // second spatial pass.
        let mut point_controlled = large.clone();
        let mut point_calls = 0usize;
        apply_integrated_color_rgba_f32_controlled(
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
        assert!(integrated_color_frame_f32(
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
        fn state_bytes(grade: &IntegratedColorGrade) -> Vec<u8> {
            let mut hasher = Recording::default();
            grade.hash_state(&mut hasher);
            hasher.bytes
        }

        let base_parameters = active_parameters();
        let base = IntegratedColorGrade::new(base_parameters, WS).expect("base");
        let bytes = state_bytes(&base);
        assert_eq!(
            bytes.len(),
            176,
            "3 Bool bytes + look byte + 38 f32 words (28 floats + 3 Color RGB x 3 + 3 luminance); no tag"
        );
        assert_eq!(
            bytes[0], 1,
            "Bool is one byte 1; the op writes tag 204 before this stream"
        );
        assert_eq!(
            bytes[57], 1,
            "Look WarmFilm is enum index 1 after the thirteen Stage A controls; the op writes tag 204 before this stream"
        );
        // Stage C starts at byte 82 (after look + six Stage B floats): three
        // Color RGB triples (36 bytes), Show/Invert Bool bytes, then the eleven
        // floats in schema order.
        let mut set_bits = Vec::new();
        for channel in &base_parameters.hsl_set_color[..3] {
            set_bits.extend_from_slice(&channel.to_bits().to_le_bytes());
        }
        assert_eq!(&bytes[82..94], set_bits.as_slice(), "set colour RGB bits");
        assert_eq!(bytes[118], 0, "Show Mask Bool byte");
        assert_eq!(bytes[119], 0, "Invert Mask Bool byte");
        assert_eq!(
            &bytes[120..124],
            base_parameters.hsl_denoise.to_bits().to_le_bytes().as_slice(),
            "denoise starts the Stage C float words"
        );
        let mut op_hasher = Recording::default();
        EffectRenderOp::IntegratedColor { grade: base }.hash_signature(&mut op_hasher);
        assert_eq!(op_hasher.bytes[0], 204);
        assert_eq!(&op_hasher.bytes[1..], bytes.as_slice());

        // Stored Color alpha is ignored by the hash streams and fingerprint.
        let mut alpha_parameters = base_parameters;
        alpha_parameters.white_balance[3] = 0.25;
        alpha_parameters.hsl_set_color[3] = 0.25;
        alpha_parameters.hsl_add_color[3] = 0.25;
        alpha_parameters.hsl_remove_color[3] = 0.25;
        let alpha = IntegratedColorGrade::new(alpha_parameters, WS).expect("alpha grade");
        assert_ne!(alpha, base);
        assert_eq!(state_bytes(&alpha), bytes);
        assert_eq!(alpha.semantic_fingerprint(), base.semantic_fingerprint());

        // Working-space luminance changes both streams.
        let other_space =
            IntegratedColorGrade::new(base_parameters, WorkingColorSpace::LinearRec2020)
                .expect("other space");
        assert_ne!(state_bytes(&other_space), bytes);
        assert_ne!(
            other_space.semantic_fingerprint(),
            base.semantic_fingerprint()
        );

        // Changing any one of the thirty-six controls changes the hash state and
        // the fingerprint (the four Colors are exercised through RGB, alpha is
        // not; inert fields still hash).
        let variants: [fn(&mut IntegratedColorParameters); 44] = [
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
            |p| p.look = IntegratedColorLook::TealOrange,
            |p| p.look_intensity = 50.0,
            |p| p.faded_film = 30.0,
            |p| p.creative_sharpen = 60.0,
            |p| p.vibrance = 10.0,
            |p| p.creative_saturation = 90.0,
            |p| p.tint_balance = 30.0,
            |p| p.hsl_set_color[0] = 0.7,
            |p| p.hsl_set_color[1] = 0.2,
            |p| p.hsl_set_color[2] = 0.2,
            |p| p.hsl_add_color[0] = 0.2,
            |p| p.hsl_add_color[1] = 0.7,
            |p| p.hsl_add_color[2] = 0.2,
            |p| p.hsl_remove_color[0] = 0.2,
            |p| p.hsl_remove_color[1] = 0.2,
            |p| p.hsl_remove_color[2] = 0.7,
            |p| p.hsl_show_mask = true,
            |p| p.hsl_invert_mask = true,
            |p| p.hsl_denoise = 15.0,
            |p| p.hsl_blur = 60.0,
            |p| p.hsl_correction_temperature = 20.0,
            |p| p.hsl_correction_tint = -5.0,
            |p| p.hsl_correction_contrast = 30.0,
            |p| p.hsl_correction_sharpen = 35.0,
            |p| p.hsl_correction_saturation = 105.0,
            |p| p.vignette_amount = -0.5,
            |p| p.vignette_midpoint = 55.0,
            |p| p.vignette_roundness = 10.0,
            |p| p.vignette_feather = 45.0,
        ];
        for mutate in variants {
            let mut parameters = base_parameters;
            mutate(&mut parameters);
            let variant = IntegratedColorGrade::new(parameters, WS).expect("variant");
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
            IntegratedColorLook::None,
            IntegratedColorLook::WarmFilm,
            IntegratedColorLook::CoolFilm,
            IntegratedColorLook::FadedMatte,
            IntegratedColorLook::HighContrast,
            IntegratedColorLook::BleachBypass,
            IntegratedColorLook::Monochrome,
            IntegratedColorLook::TealOrange,
        ] {
            let mut parameters = base_parameters;
            parameters.look = look;
            let look_grade = IntegratedColorGrade::new(parameters, WS).expect("valid look");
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
            p.hsl_set_color = [0.0; 4];
            p.hsl_add_color = [0.0; 4];
            p.hsl_remove_color = [0.0; 4];
            p.hsl_correction_saturation = 0.0;
            p.vignette_midpoint = 0.0;
            p.vignette_feather = 0.0;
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
        negative.hsl_set_color = [-0.0; 4];
        negative.hsl_add_color = [-0.0; 4];
        negative.hsl_remove_color = [-0.0; 4];
        negative.hsl_denoise = -0.0;
        negative.hsl_blur = -0.0;
        negative.hsl_correction_temperature = -0.0;
        negative.hsl_correction_tint = -0.0;
        negative.hsl_correction_contrast = -0.0;
        negative.hsl_correction_sharpen = -0.0;
        negative.hsl_correction_saturation = -0.0;
        negative.vignette_amount = -0.0;
        negative.vignette_midpoint = -0.0;
        negative.vignette_roundness = -0.0;
        negative.vignette_feather = -0.0;
        assert!(negative.look_intensity.is_sign_negative());
        assert!(negative.tint_balance.is_sign_negative());
        let positive_grade = IntegratedColorGrade::new(positive, WS).expect("positive zero");
        let negative_grade = IntegratedColorGrade::new(negative, WS).expect("negative zero");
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
            positive_grade.parameters().hsl_denoise,
            positive_grade.parameters().hsl_blur,
            positive_grade.parameters().hsl_correction_temperature,
            positive_grade.parameters().hsl_correction_tint,
            positive_grade.parameters().hsl_correction_contrast,
            positive_grade.parameters().hsl_correction_sharpen,
            positive_grade.parameters().hsl_correction_saturation,
            positive_grade.parameters().vignette_amount,
            positive_grade.parameters().vignette_midpoint,
            positive_grade.parameters().vignette_roundness,
            positive_grade.parameters().vignette_feather,
        ] {
            assert_eq!(value.to_bits(), 0.0_f32.to_bits());
        }
        for color in [
            positive_grade.parameters().hsl_set_color,
            positive_grade.parameters().hsl_add_color,
            positive_grade.parameters().hsl_remove_color,
        ] {
            assert!(color.iter().all(|value| value.to_bits() == 0.0_f32.to_bits()));
        }
    }

    #[test]
    fn frame_reference_reports_bad_dimensions_and_authorship_reason_is_parameter_named() {
        // Frame helper zero-dimension rejection is covered above; this test
        // pins the authored_validation_reason bridge used by the prepared gate.
        let node = EffectNode::with_defaults(EffectType::IntegratedColor);
        assert_eq!(
            authored_validation_reason(&node),
            None,
            "a valid fresh bag has no override reason"
        );
        // An empty bag fails on the first schema-order parameter.
        let empty = EffectNode::new(EffectType::IntegratedColor);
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
        assert_eq!(INTEGRATED_COLOR_LOOK_KEYS.len(), 8);
        for (
            index,
            (key, exposure, temperature, tint, contrast, vibrance, saturation, faded, balance),
        ) in expected.into_iter().enumerate()
        {
            let look = IntegratedColorLook::from_key(key).expect("known look key");
            assert_eq!(look.key(), key);
            assert_eq!(look.index() as usize, index);
            assert_eq!(INTEGRATED_COLOR_LOOK_KEYS[index], key);
            assert_eq!(
                IntegratedColorLook::from_key(INTEGRATED_COLOR_LOOK_KEYS[index]),
                Some(look)
            );
            let profile = look.profile();
            assert_eq!(profile, INTEGRATED_COLOR_LOOK_PROFILES[index], "{key}");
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
                IntegratedColorLook::from_key(unknown),
                None,
                "unknown look key {unknown:?} must fail closed"
            );
        }
        assert_eq!(IntegratedColorLook::default(), IntegratedColorLook::None);
        assert!(IntegratedColorLook::None.profile().saturation == 100.0);
        assert!(IntegratedColorLook::None.profile().exposure == 0.0);
        assert!(IntegratedColorLook::None.profile().faded_film == 0.0);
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
        assert!(integrated_color_frame_f32(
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
        assert!(integrated_color_frame_f32(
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
        assert!(integrated_color_frame_f32(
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
        assert!(integrated_color_frame_f32(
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
            p.look = IntegratedColorLook::WarmFilm;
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
        assert!(integrated_color_frame_f32(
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

    #[test]
    fn hsl_key_similarity_uses_fixed_tolerance_windows_and_special_cases() {
        let red = [1.0_f32, 0.0, 0.0];
        assert_eq!(hsl_key_similarity(red, red), 1.0);
        assert_eq!(hsl_key_similarity([0.0, 1.0, 0.0], red), 0.0);
        assert_eq!(hsl_key_similarity([0.0, 0.0, 1.0], red), 0.0);
        assert_eq!(hsl_key_similarity([0.5, 0.5, 0.5], red), 0.0);
        // Near hue inside the 0.04-turn full-match window: [1,0.05,0] has hue
        // 0.05/6 = 0.0083 turns.
        let near_red = [1.0_f32, 0.05, 0.0];
        assert!(hsl_key_similarity(near_red, red) > 0.99);
        // Wrapped hue: [1,0,0.3] has hue 0.95 turns, distance 0.05 to red, just
        // inside the 0.04..0.10 transition, so similarity is partial.
        let wrapped = hsl_key_similarity([1.0, 0.0, 0.3], red);
        assert!(
            wrapped > 0.9 && wrapped < 1.0,
            "wrapped hue distance must stay short: {wrapped}"
        );
        // A hue 1/6 turn away (magenta vs blue) is fully outside the window.
        assert_eq!(hsl_key_similarity([0.5, 0.0, 0.5], [0.0, 0.0, 1.0]), 0.0);
        // Neutral anchors use lightness only; neutral samples never match a
        // chromatic anchor (checked above).
        let gray = [0.5, 0.5, 0.5];
        assert_eq!(hsl_key_similarity([0.5, 0.5, 0.5], gray), 1.0);
        assert_eq!(hsl_key_similarity([1.0, 1.0, 1.0], gray), 0.0);
        assert_eq!(hsl_key_similarity([0.0, 0.0, 0.0], gray), 0.0);
        let partial = hsl_key_similarity([0.72, 0.72, 0.72], gray);
        assert!(
            partial > 0.0 && partial < 1.0,
            "lightness window partial: {partial}"
        );
        // hsl_triplet clamps extended samples before deriving standard HSL.
        assert_eq!(hsl_triplet([1.5, -0.2, 0.0]), hsl_triplet([1.0, 0.0, 0.0]));
        // Anchors are active iff any RGB channel is positive; RGB alpha is
        // irrelevant, and the all-black default is inactive.
        assert!(!hsl_anchor_is_active([0.0, 0.0, 0.0, 1.0]));
        assert!(hsl_anchor_is_active([0.0, 0.0, 0.001, 0.0]));
        assert!(!hsl_anchor_is_active([0.0, 0.0, 0.0, 0.9]));
    }

    #[test]
    fn hsl_blur_radius_maps_amounts_to_one_through_fifty_pixels() {
        assert_eq!(hsl_blur_radius(0.1), 1);
        assert_eq!(hsl_blur_radius(20.0), 1);
        assert_eq!(hsl_blur_radius(20.1), 2);
        assert_eq!(hsl_blur_radius(40.0), 2);
        assert_eq!(hsl_blur_radius(980.0), 49);
        assert_eq!(hsl_blur_radius(1000.0), 50);
        assert_eq!(hsl_blur_radius(5000.0), 50, "radius clamps at 50");
    }

    #[test]
    fn vignette_multiplier_matches_coordinates_roundness_and_feather() {
        let params =
            |amount: f32, midpoint: f32, roundness: f32, feather: f32| IntegratedColorParameters {
                vignette_amount: amount,
                vignette_midpoint: midpoint,
                vignette_roundness: roundness,
                vignette_feather: feather,
                ..IntegratedColorParameters::default()
            };
        let vmult = |amount: f32,
                     midpoint: f32,
                     roundness: f32,
                     feather: f32,
                     column: usize,
                     row: usize,
                     width: usize,
                     height: usize| {
            vignette_multiplier(
                &params(amount, midpoint, roundness, feather),
                column,
                row,
                width,
                height,
            )
        };
        // Frame centre (u = v = 0 -> d = 0): default midpoint/feather gives 1.
        assert_eq!(
            vmult(2.0, 50.0, 0.0, 50.0, 1, 1, 3, 3).expect("centre multiplier"),
            1.0
        );
        // Midpoint 0 keeps d = 0 >= r0, so the centre is fully vignetted.
        assert!(
            (vmult(2.0, 0.0, 0.0, 0.0, 1, 1, 3, 3).expect("centre") - 2.0_f32.powf(1.0)).abs()
                <= 1.0e-6
        );
        // 3x3 corner: u = v = 1, d = 1, hard edge -> exp2(0.5*amount).
        assert!(
            (vmult(1.0, 50.0, 0.0, 0.0, 0, 0, 3, 3).expect("corner") - 2.0_f32.powf(0.5)).abs()
                <= 1.0e-6
        );
        // Row edge u = 6.5/7*2-1 = 0.857, v = 0: r_r = 0.857, r_c = 0.606.
        // Midpoint 70 / feather 0 / amount -2: roundness -100 reaches d = 0.857
        // (full, gain 0.5), +100 uses d = 0.606 < 0.7 (none, multiplier 1).
        assert!((vmult(-2.0, 70.0, -100.0, 0.0, 6, 0, 7, 1).unwrap() - 0.5).abs() <= 1.0e-6);
        assert_eq!(vmult(-2.0, 70.0, 100.0, 0.0, 6, 0, 7, 1), Some(1.0));
        // Feather 100 at midpoint 60: d=0.606 sits inside the soft ramp.
        let soft = vmult(-2.0, 60.0, 0.0, 100.0, 6, 0, 7, 1).unwrap();
        assert!(
            soft > 0.5 && soft < 1.0,
            "soft feather partial multiplier: {soft}"
        );
        // Feather 0 at the same point: d=0.606 >= r0=0.6 -> full gain.
        assert!((vmult(-2.0, 60.0, 0.0, 0.0, 6, 0, 7, 1).unwrap() - 0.5).abs() <= 1.0e-6);
        // Amount zero is the caller's exact skip; the helper itself has no
        // special case and still returns a finite multiplier at the centre.
        assert!(vmult(0.0, 50.0, 0.0, 50.0, 0, 0, 1, 1).is_some());
    }

    #[test]
    fn stage_c_scalar_helpers_cover_show_mask_pre_pass_through_and_overflow_bits() {
        let show_red = grade(|p| {
            p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
            p.hsl_show_mask = true;
        });
        assert_eq!(
            bits4(show_red.apply_pixel([1.0, 0.0, 0.0, 0.25])),
            bits4([1.0, 1.0, 1.0, 0.25])
        );
        assert_eq!(
            bits4(show_red.apply_pixel([0.0, 1.0, 0.0, 1.0])),
            bits4([0.0, 0.0, 0.0, 1.0])
        );
        // A selection-0 pixel publishes the exact pre bytes: exposure doubles the
        // green sample, and the local contrast map is skipped even though active.
        let mixed = grade(|p| {
            p.exposure = 1.0;
            p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
            p.hsl_correction_contrast = 150.0;
        });
        let exposure_only = grade(|p| p.exposure = 1.0);
        let green = [0.0_f32, 0.5, 0.0, 1.0];
        assert_eq!(
            bits4(mixed.apply_pixel(green)),
            bits4(exposure_only.apply_pixel(green)),
            "m=0 must publish pre bytes"
        );
        // A selected red pixel (m=1) publishes c, not pre.
        let red = [0.6_f32, 0.2, 0.1, 1.0];
        assert_ne!(
            bits4(mixed.apply_pixel(red)),
            bits4(exposure_only.apply_pixel(red))
        );
        // If Stage A/B itself overflows, an otherwise-active Show Mask returns the
        // original bits rather than exposing a half-processed mask.
        let show_overflow = grade(|p| {
            p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
            p.hsl_show_mask = true;
            p.exposure = 7.0;
        });
        let huge = [3.0e38_f32, 2.0e38, 1.0e38, 1.0];
        assert_eq!(bits4(show_overflow.apply_pixel(huge)), bits4(huge));
        // Non-finite inputs and zero/negative alpha stay bit-for-bit unchanged.
        for pixel in [
            [f32::NAN, 0.2, 0.3, 1.0],
            [0.2, f32::INFINITY, 0.3, 1.0],
            [1.0, 0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0, -0.25],
        ] {
            assert_eq!(bits4(show_red.apply_pixel(pixel)), bits4(pixel));
        }
        // Local map overflow at contrast 150 the huge sample fails closed to x0.
        let contrast = grade(|p| p.hsl_correction_contrast = 150.0);
        assert_eq!(bits4(contrast.apply_pixel(huge)), bits4(huge));
        // Vignette overflow at amount 5 restores original bits and alpha.
        let vignette = grade(|p| {
            p.vignette_amount = 5.0;
            p.vignette_feather = 0.0;
        });
        assert_eq!(
            bits4(vignette.apply_pixel([huge[0], huge[1], huge[2], 0.5])),
            bits4([huge[0], huge[1], huge[2], 0.5])
        );
    }
}
