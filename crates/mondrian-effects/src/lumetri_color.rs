//! COL-01 Lumetri Color Stage A (`builtin.lumetri_color`): clean-room CPU
//! Float32 Basic Correction + HDR point kernel.
//!
//! This is a new built-in effect, not a third dialect of
//! `builtin.basic_correction`, `builtin.color_wheel`, `builtin.white_balance`,
//! `builtin.vignette` or any other existing builtin. Those definitions keep
//! their own schemas, ops, pixels and hash tags unchanged. This module owns the
//! new `builtin.lumetri_color` key and the new `EffectRenderOp::LumetriColor`
//! operation (hash/shape tag `204`, next free `205`).
//!
//! # Workbook scope (Stage A only)
//!
//! The workbook lists 50 rows for Adobe's Lumetri Color panel. This stage
//! implements **13 of those 50 rows** in exact workbook order, under one new
//! group `基本校正` (Basic Correction):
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
//!
//! The Bool is non-animatable; all eleven Floats and the single Color row are
//! animatable. `high_dynamic_range` is the only Bool and there is no Enum
//! option in Stage A. The workbook has no Brightness row: row 10 is the single
//! `contrast` control, with "Light" only a group caption.
//!
//! The other workbook rows are deliberately **not** represented by schema,
//! placeholder or inert keys. Stage B (Creative, 7 rows) and Stage C
//! (HSL Secondary + Vignette, 16 rows) remain future stages; the 14 excluded
//! rows (Input LUT, Auto Tone intensity, Look colour space, HDR Range, five
//! curve selectors, Face Detection, Wheels HDR White, SpeedGrade custom layer,
//! Legacy Tone And Saturation, Auto Color Active) stay excluded and never enter
//! this effect's schema. The honest ceiling is therefore **36/50** once all
//! three stages land; this Stage A delivers **13/50 effective controls**. It
//! is a P1 partial implementation and does not claim 50/50.
//!
//! # Clean-room contract
//!
//! Adobe does not publish Lumetri's algebra. Every formula below is a Mondrian
//! product contract (`[I]`), not an Adobe/Premiere/After Effects/Resolve
//! pixel-parity claim. HDR here is a simplified scalar luminance domain on
//! working-space RGB; it is not PQ/HLG, display management, camera log decode
//! or host HDR mode equivalence. There is no LUT, Look, curve, colour wheel,
//! qualifier, vignette, temporal read or frame analysis in this stage.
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
//!
//! `is_identity()` is true exactly when all effective controls are neutral:
//! default reference RGB (`G0`) with temperature/tint `0`, exposure `0`,
//! basic saturation `100`, all five tone controls `0`, and either HDR off or
//! `hdr_specular == 0`. The HDR switch and `basic_hdr_white` alone (with
//! neutral tone controls and specular `0`) are inert, so changing them alone
//! neither emits an operation nor changes pixels.
//!
//! # Operation properties
//!
//! CPU Float32 only, deterministic, stateless, `CURRENT_FRAME`, FullFrame,
//! `GeneralDag`, hash/shape tag `204`, cost `12`, reserved upper bound of two
//! RGBA-f32 scratch frames for the future spatial Stage B/C passes (Stage A
//! allocates none). There is no GPU point kind, WGSL kernel or spatial pass:
//! GPU lowering reaches the typed `UnsupportedOperation { op: "lumetri_color" }`
//! refusal and RGBA8 execution fails with `requires_float32`.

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

/// The currently implemented parameter set. Stage A is the complete schema:
/// Stage B and Stage C rows remain future stages and are not accepted keys.
pub const LUMETRI_COLOR_PARAMETER_IDS: [&str; 13] = LUMETRI_COLOR_STAGE_A_PARAMETER_IDS;

/// The single new Stage A parameter group literal.
pub const LUMETRI_COLOR_GROUP_BASIC: &str = "基本校正";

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

/// Fixed incremental scalar cost of the multi-stage grade.
pub const LUMETRI_COLOR_ESTIMATED_COST: u32 = 12;
/// Reserved upper bound of frame-sized scratch owned by the operation. Stage A
/// is point-only and allocates none; the ceiling covers the later spatial
/// Stage B/C passes.
pub const LUMETRI_COLOR_MAX_SCRATCH_FRAMES: usize = 2;

/// Semantic fingerprint domain separator.
pub const LUMETRI_COLOR_FINGERPRINT_DOMAIN: &[u8] = b"mondrian.lumetri-color.v1";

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

/// Author/compile-time failure of a Lumetri Color Stage A grade.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LumetriColorError {
    /// Lumetri Color controls were requested for a different effect type.
    #[error("Lumetri Color controls may only be evaluated on builtin.lumetri_color")]
    WrongEffectType,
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

/// Canonical thirteen-control Stage A parameter set in workbook order.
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
}

/// A validated, canonical Lumetri Color Stage A grade.
///
/// Holds the thirteen canonical controls, the working colour space and its
/// precomputed luminance coefficients. It has no temporal state, frame
/// analysis or derived pixel buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LumetriColorGrade {
    parameters: LumetriColorParameters,
    working_color_space: WorkingColorSpace,
    luminance: [f32; 3],
}

impl LumetriColorGrade {
    /// Validates all thirteen controls in schema order, canonicalises negative
    /// zero and compiles the working-space luminance coefficients.
    ///
    /// Every control is validated even when the grade is otherwise the
    /// identity (for example `hdr_specular` while HDR is off, or
    /// `basic_hdr_white` while HDR is off). Nothing is clamped or defaulted.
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

    /// Whether the grade is the documented Stage A identity.
    ///
    /// The HDR switch and `basic_hdr_white` are inert while all tone controls
    /// and `hdr_specular` are neutral; `white_balance` alpha is ignored; all
    /// other controls must be at their exact documented defaults.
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
    }

    /// Hashes every canonical Stage A control in schema order, then the three
    /// working-space luminance coefficients.
    ///
    /// The Bool is one byte `0/1`; every Float is its four-byte bit pattern;
    /// the Color contributes exactly its RGB channel bits (alpha is excluded);
    /// the luminance coefficients follow as three `f32` bit patterns. The
    /// outer render-op hash writes tag `204` before this stream. Derived values
    /// are not hashed.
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

    /// Applies this grade to one working-space RGB triple.
    ///
    /// The identity, every non-finite triple and every triple whose stage
    /// intermediate overflows returns the input bits unchanged. Alpha is not
    /// part of this entry point; see [`Self::apply_pixel`] and
    /// [`lumetri_color_frame_f32`] for the straight-alpha eligibility gate.
    #[must_use]
    pub fn apply_rgb(&self, rgb: [f32; 3]) -> [f32; 3] {
        if self.is_identity() || !all_finite(rgb) {
            return rgb;
        }
        let p = &self.parameters;
        let mut x = rgb;

        if !self.white_balance_is_default() {
            x = self.apply_white_balance(x);
            if !all_finite(x) {
                return rgb;
            }
        }
        if p.temperature != 0.0 || p.tint != 0.0 {
            x = self.apply_temperature_tint(x);
            if !all_finite(x) {
                return rgb;
            }
        }
        if p.exposure != 0.0 {
            let scale = exp2(p.exposure);
            x = [x[0] * scale, x[1] * scale, x[2] * scale];
            if !all_finite(x) {
                return rgb;
            }
        }
        if self.tone_is_active() {
            let Some(tone) = self.apply_basic_tone(x) else {
                return rgb;
            };
            x = tone;
            if !all_finite(x) {
                return rgb;
            }
        }
        if p.basic_saturation != LUMETRI_COLOR_DEFAULT_SATURATION {
            let Some(saturated) = self.apply_basic_saturation(x) else {
                return rgb;
            };
            x = saturated;
            if !all_finite(x) {
                return rgb;
            }
        }
        x
    }

    /// Applies this grade to one straight-alpha RGBA pixel.
    ///
    /// A pixel participates iff `alpha > 0` and all four channels are finite;
    /// every other pixel is returned bit-for-bit unchanged. Alpha is never
    /// written and no implicit clamp is applied.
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
    /// The documented Stage A defaults compiled for the default working space.
    fn default() -> Self {
        Self::new(
            LumetriColorParameters::default(),
            WorkingColorSpace::LinearRec709,
        )
        .expect("the documented Lumetri Color Stage A defaults are in range")
    }
}

/// Definition-stable identity of one builtin Lumetri Color parameter.
fn lumetri_color_parameter_id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::LumetriColor
        .parameter_id(parameter)
        .expect("builtin Lumetri Color parameter identity")
}

/// Evaluates a Lumetri Color node at `time` and validates all thirteen Stage A
/// controls for `working_color_space`.
///
/// Every definition-stable parameter ID is read at the exact authored time; a
/// missing key, wrong value type, non-finite number or value outside its
/// inclusive hard range fails closed with the first failing parameter named.
/// No value is defaulted, clamped or migrated from another effect.
///
/// # Errors
///
/// Returns [`LumetriColorError::WrongEffectType`] for another effect and the
/// parameter-named reader/validation error for any malformed bag or value.
pub fn lumetri_color_grade_from_node(
    effect: &EffectNode,
    time: TimelineTime,
    working_color_space: WorkingColorSpace,
) -> Result<LumetriColorGrade, LumetriColorError> {
    if effect.effect_type != EffectType::LumetriColor {
        return Err(LumetriColorError::WrongEffectType);
    }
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
    let parameters = LumetriColorParameters {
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
    };
    LumetriColorGrade::new(parameters, working_color_space)
}

/// Keeps Lumetri Color authoring errors parameter-named when the generic
/// property-schema gate rejects an out-of-range, non-finite or wrong-type
/// value first. Valid bags return `None` and keep the generic schema message.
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
/// same [`LumetriColorGrade::apply_pixel`] through the controlled helper. It
/// returns `true` when the dimensions are non-zero and match the pixel buffer
/// exactly (including for the exact identity, which writes nothing); zero
/// dimensions, a width/height overflow or a buffer-length mismatch return
/// `false` without writing anything.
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
    for pixel in pixels.iter_mut() {
        *pixel = grade.apply_pixel(*pixel);
    }
    true
}

/// Applies one validated Lumetri Color grade in place to a straight RGBA f32
/// frame with cooperative cancellation checkpoints.
///
/// The checkpoint is polled at entry, once per 4096-pixel output chunk and
/// once at the end. `width * height` must fit in `usize`, and `pixels` must
/// hold at least `width * height` pixels; extras beyond that count are not read
/// or written. On a checkpoint failure the caller's buffer may already contain
/// a processed prefix; callers own the private working buffer and must not
/// publish it.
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
    for chunk in pixels[..pixel_count].chunks_mut(CHECKPOINT_PIXELS) {
        checkpoint().map_err(LumetriColorExecutionError::Checkpoint)?;
        for pixel in chunk {
            *pixel = grade.apply_pixel(*pixel);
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
        assert_eq!(
            LUMETRI_COLOR_PARAMETER_IDS,
            LUMETRI_COLOR_STAGE_A_PARAMETER_IDS
        );
        assert_eq!(LUMETRI_COLOR_DEFAULT_GRAY, 192.0 / 255.0);
        assert_eq!(LUMETRI_COLOR_PIVOT, 0.18);
    }

    #[test]
    fn identity_truth_table_ignores_only_documented_inert_bits() {
        let inert: [fn(&mut LumetriColorParameters); 7] = [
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
        ];
        for mutate in inert {
            let grade = grade(mutate);
            assert!(grade.is_identity(), "inert bit must stay identity");
        }
        let active: [fn(&mut LumetriColorParameters); 12] = [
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
        let pixels = vec![
            [0.8_f32, 0.2, 0.1, 1.0],
            [0.2, 0.4, 0.6, 0.0],
            [2.0, -0.1, 0.5, 0.25],
            [0.3, 0.1, 0.9, 0.5],
        ];
        let mut frame = pixels.clone();
        assert!(lumetri_color_frame_f32(&mut frame, 2, 2, &active));
        for (source, actual) in pixels.iter().zip(frame.iter()) {
            assert_eq!(bits4(*actual), bits4(active.apply_pixel(*source)));
        }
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

        // apply_frame is the one-row convenience wrapper.
        let mut row = pixels.clone();
        active.apply_frame(&mut row);
        assert_eq!(row, frame);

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

        // A chunk-boundary cancellation after the first 4096-pixel chunk.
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
        // A non-cancelled run equals the frame helper and polls four times.
        let mut controlled = large.clone();
        let mut calls = 0usize;
        apply_lumetri_color_rgba_f32_controlled(&mut controlled, 100, 50, &active, &mut || {
            calls += 1;
            Ok::<(), &'static str>(())
        })
        .expect("non-cancelled run");
        assert_eq!(calls, 4, "entry + two 4096 chunks + final checkpoint");
        let mut helper = large.clone();
        assert!(lumetri_color_frame_f32(&mut helper, 100, 50, &active));
        assert_eq!(controlled, helper);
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
            69,
            "bool + 14 f32 words + 3 luminance words; no tag"
        );
        assert_eq!(
            bytes[0], 1,
            "Bool is one byte 1; the op writes tag 204 before this stream"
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

        // Changing any one of the thirteen controls changes the hash state and
        // the fingerprint (white_balance is exercised through RGB, alpha is not).
        let variants: [fn(&mut LumetriColorParameters); 15] = [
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
        assert_eq!(base.semantic_fingerprint().len(), 32);
        assert_eq!(base.semantic_fingerprint(), base.semantic_fingerprint());

        // Negative zero canonicalises to the same hash stream.
        let positive = parameters_with(|p| {
            p.white_balance = [0.0; 4];
            p.temperature = 0.0;
        });
        let mut negative = positive;
        negative.white_balance = [-0.0; 4];
        negative.temperature = -0.0;
        let positive_grade = LumetriColorGrade::new(positive, WS).expect("positive zero");
        let negative_grade = LumetriColorGrade::new(negative, WS).expect("negative zero");
        assert_eq!(positive_grade, negative_grade);
        assert_eq!(state_bytes(&positive_grade), state_bytes(&negative_grade));
        assert_eq!(
            positive_grade.semantic_fingerprint(),
            negative_grade.semantic_fingerprint()
        );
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
}
