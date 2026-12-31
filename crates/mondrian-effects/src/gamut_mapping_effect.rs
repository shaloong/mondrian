//! CMT-07 Gamut Mapping (`builtin.gamut_mapping`): clean-room CPU point kernel.
//!
//! This is a new built-in effect, not a dialect of `builtin.gamut_compression`.
//! The existing CMT-08 Gamut Limiter keeps its exact four-property fresh bag,
//! its legacy `amount` dialect, its ops and its pixels byte-for-byte; the
//! legacy `gamut_mapping.rs` module (ACES 1.3 gamut compression / highlight
//! recovery) is unrelated and stays untouched. This effect owns the new
//! `builtin.gamut_mapping` key instead.
//!
//! Fourteen workbook controls, in schema order: four non-animatable menus
//! (`gamma`, `tone_mapping_method`, `dynamic_range`, `gamut_mapping_method`)
//! and ten animatable Float values (`max_input_luminance`,
//! `max_output_luminance`, `average_input_luminance`,
//! `saturation_rolloff_start`, `saturation_rolloff_limit`, `saturation_knee`,
//! `saturation_max`, `advanced`, `apply_forward_ootf`, `apply_inverse_ootf`).
//! Every row is a genuine stored control under the new 色域映射 group; there
//! is no legacy row, inert placeholder, hidden mode, preset or analysis.
//!
//! Transfers follow the same scene and display conventions as the limiter.
//! The domain of tone mapping is straight working-space RGB.
//!
//! 1. Decode the selected transfer into its reference light domain.
//!    Timeline resolves to linear.
//! 2. tone mapping (`none`, `clip` or one of the four clean-room shoulder
//!    methods `simple`, `luminance_mapping`, `davinci`, `saturation_preserving`);
//! 3. gamut mapping against the **working-space RGB cube** (`none`, `clip`,
//!    `saturation_compression` HSV saturation remap preserving hue and value);
//! 4. optional working-space OOTF (`Y^0.2` forward or inverse, gated by
//!    `advanced`);
//! 5. encode `gamma`.
//!
//! The target gamut is the working RGB cube only: there are no source/output
//! gamut menus in these fourteen rows and no RCM context. CMT-08 remains the
//! explicit cross-gamut limiter. A selected transfer changes the coding,
//! never the primaries. PQ uses a 10000 nit reference and HLG uses the
//! nominal 1000 nit display. Peak controls scale the decoded signal.
//! The CPU and fused GPU preserve alpha and skip non-finite RGB.

use std::hash::{Hash, Hasher};

use mondrian_core::{PropertyValue, TimelineTime, WorkingColorSpace};

use crate::color_space_transform::ColorSpaceTransformGamma;
use crate::gamut_limiter::{GamutLimiterGamma, GamutLimiterResolvedGamma};
use crate::{EffectNode, EffectType};

/// The fourteen authored property IDs in schema, workbook and hash order.
pub const GAMUT_MAPPING_PARAMETER_IDS: [&str; 14] = [
    "gamma",
    "tone_mapping_method",
    "max_input_luminance",
    "max_output_luminance",
    "average_input_luminance",
    "dynamic_range",
    "saturation_rolloff_start",
    "saturation_rolloff_limit",
    "gamut_mapping_method",
    "saturation_knee",
    "saturation_max",
    "advanced",
    "apply_forward_ootf",
    "apply_inverse_ootf",
];

/// Documented workbook default for `max_input_luminance`, in nits.
pub const GAMUT_MAPPING_DEFAULT_MAX_INPUT_LUMINANCE: f32 = 100.0;
/// Documented workbook default for `max_output_luminance`, in nits.
pub const GAMUT_MAPPING_DEFAULT_MAX_OUTPUT_LUMINANCE: f32 = 100.0;
/// Documented workbook default for `average_input_luminance` (authored, not measured).
pub const GAMUT_MAPPING_DEFAULT_AVERAGE_INPUT_LUMINANCE: f32 = 9.0;
/// Documented workbook default for `saturation_rolloff_start`, in nits.
pub const GAMUT_MAPPING_DEFAULT_SATURATION_ROLLOFF_START: f32 = 100.0;
/// Documented workbook default for `saturation_rolloff_limit`, in nits.
pub const GAMUT_MAPPING_DEFAULT_SATURATION_ROLLOFF_LIMIT: f32 = 10_000.0;
/// Documented workbook default for `saturation_knee`.
pub const GAMUT_MAPPING_DEFAULT_SATURATION_KNEE: f32 = 0.9;
/// Documented workbook default for `saturation_max`.
pub const GAMUT_MAPPING_DEFAULT_SATURATION_MAX: f32 = 1.0;
/// Documented workbook default for the boolean-like `advanced` value.
pub const GAMUT_MAPPING_DEFAULT_ADVANCED: f32 = 1.0;
/// Documented workbook default for the boolean-like `apply_forward_ootf` value.
pub const GAMUT_MAPPING_DEFAULT_APPLY_FORWARD_OOTF: f32 = 0.0;
/// Documented workbook default for the boolean-like `apply_inverse_ootf` value.
pub const GAMUT_MAPPING_DEFAULT_APPLY_INVERSE_OOTF: f32 = 0.0;

/// Inclusive hard bounds for the two luminance maxima and both rolloff values.
pub const GAMUT_MAPPING_MIN_NITS: f32 = 1.0;
/// Inclusive hard upper bound for the luminance maxima and both rolloff values.
pub const GAMUT_MAPPING_MAX_NITS: f32 = 10_000.0;
/// Inclusive hard lower bound for the authored average input luminance.
pub const GAMUT_MAPPING_MIN_AVERAGE_INPUT_LUMINANCE: f32 = 0.0;
/// Inclusive hard upper bound for the authored average input luminance.
pub const GAMUT_MAPPING_MAX_AVERAGE_INPUT_LUMINANCE: f32 = 100.0;
/// Inclusive hard lower bound for every normalized control (`saturation_knee`,
/// `saturation_max`, `advanced`, `apply_forward_ootf`, `apply_inverse_ootf`).
pub const GAMUT_MAPPING_MIN_NORMALIZED: f32 = 0.0;
/// Inclusive hard upper bound for every normalized control.
pub const GAMUT_MAPPING_MAX_NORMALIZED: f32 = 1.0;
/// Fixed incremental scalar work estimate for the per-pixel grade.
pub const GAMUT_MAPPING_ESTIMATED_COST: u32 = 4;

// The only tunables of the disclosed clean-room pipeline. They are named once
// here and used through these constants only.
const TONE_KNEE: f32 = 0.9;
const AVERAGE_INPUT_REFERENCE: f32 = 9.0;
const ADAPTATION_MIN: f32 = 0.25;
const ADAPTATION_MAX: f32 = 4.0;
const TONE_KNEE_MIN: f32 = 0.2;
const TONE_KNEE_MAX: f32 = 0.98;
const OOTF_EXPONENT: f32 = 0.2;
const SHADOW_DESATURATION_END: f32 = 0.02;
const HIGHLIGHT_RAMP_MIN: f32 = 1.0;

/// Authored transfer with stable SDR keys followed by extended curves.
/// The working buffer is scene-linear, so Timeline resolves to Linear.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GamutMappingGamma {
    /// Resolve to Linear (see module docs).
    Timeline,
    /// No transfer function at all.
    Linear,
    /// The piecewise sRGB curve.
    Srgb,
    /// The piecewise Rec.709 curve.
    Rec709,
    /// A pure 2.2 power curve.
    Gamma22,
    /// A pure 2.4 power curve.
    Gamma24,
    /// A pure 2.6 power curve.
    Gamma26,
    /// Signed 2.5 power curve.
    Gamma25,
    /// Logarithmic transfer with a linear toe.
    Acescct,
    /// Absolute PQ with unit light at 10000 nits.
    St2084,
    /// HLG with the reference display's luminance coupling.
    Rec2100Hlg,
}

impl GamutMappingGamma {
    /// The documented workbook default: `Use timeline`.
    pub const DEFAULT: Self = Self::Timeline;

    /// Stored order for the transfer menu.
    pub const ALL: [Self; 11] = [
        Self::Timeline,
        Self::Linear,
        Self::Srgb,
        Self::Rec709,
        Self::Gamma22,
        Self::Gamma24,
        Self::Gamma26,
        Self::Gamma25,
        Self::Acescct,
        Self::St2084,
        Self::Rec2100Hlg,
    ];

    const fn transfer(self) -> GamutLimiterGamma {
        match self {
            Self::Timeline => GamutLimiterGamma::Timeline,
            Self::Linear => GamutLimiterGamma::Linear,
            Self::Srgb => GamutLimiterGamma::Srgb,
            Self::Rec709 => GamutLimiterGamma::Rec709,
            Self::Gamma22 => GamutLimiterGamma::Gamma22,
            Self::Gamma24 => GamutLimiterGamma::Gamma24,
            Self::Gamma26 => GamutLimiterGamma::Gamma26,
            Self::Gamma25 => GamutLimiterGamma::Gamma25,
            Self::Acescct => GamutLimiterGamma::Acescct,
            Self::St2084 => GamutLimiterGamma::St2084,
            Self::Rec2100Hlg => GamutLimiterGamma::Rec2100Hlg,
        }
    }

    /// Stable project key, shared with the limiter.
    pub const fn as_key(self) -> &'static str {
        self.transfer().as_key()
    }

    /// Schema caption for projects without an active translation.
    pub const fn caption(self) -> &'static str {
        self.transfer().caption()
    }

    /// Stable authored tag, independent of GPU dispatch.
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Timeline => 0,
            Self::Linear => 1,
            Self::Srgb => 2,
            Self::Rec709 => 3,
            Self::Gamma22 => 4,
            Self::Gamma24 => 5,
            Self::Gamma26 => 6,
            Self::Gamma25 => 7,
            Self::Acescct => 8,
            Self::St2084 => 9,
            Self::Rec2100Hlg => 10,
        }
    }

    /// Resolve one menu key without accepting limiter-only options.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|gamma| gamma.as_key() == key)
    }

    /// SDR codes retain tags 0..5. Extended curves share limiter tags 7, 8, 10, 11.
    const fn gpu_tag(self) -> u8 {
        match self.resolve() {
            GamutLimiterResolvedGamma::Cmt02(gamma) => gamma.as_u8(),
            _ => self.transfer().as_u8(),
        }
    }

    /// Resolve to the shared RGB transfer, including non-separable HLG.
    pub const fn resolve(self) -> GamutLimiterResolvedGamma {
        self.transfer().resolve()
    }
}

/// Tone mapping method: the six workbook menu entries, in workbook order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GamutMappingToneMapping {
    /// Leaves the decoded channels untouched.
    None,
    /// Scales by `I / O` and clamps each channel to `[0, 1]`.
    Clip,
    /// Clean-room shoulder/expand tone curve selected by `dynamic_range`.
    Simple,
    /// Pure luminance shoulder, without extra desaturation.
    LuminanceMapping,
    /// Shoulder plus clean-room highlight/shadow chroma fade (workbook default).
    Davinci,
    /// Shoulder plus the authored luminance-driven saturation rolloff.
    SaturationPreserving,
}

impl GamutMappingToneMapping {
    /// The documented workbook default (`TM_DRT_V2` inferred as DaVinci).
    pub const DEFAULT: Self = Self::Davinci;

    /// Every tone mapping method, in workbook order.
    pub const ALL: [Self; 6] = [
        Self::None,
        Self::Clip,
        Self::Simple,
        Self::LuminanceMapping,
        Self::Davinci,
        Self::SaturationPreserving,
    ];

    /// The stable menu key stored by the schema.
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Clip => "clip",
            Self::Simple => "simple",
            Self::LuminanceMapping => "luminance_mapping",
            Self::Davinci => "davinci",
            Self::SaturationPreserving => "saturation_preserving",
        }
    }

    /// The schema-owned fallback caption (localized copy lives in FTL).
    pub const fn caption(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Clip => "Clip",
            Self::Simple => "Simple",
            Self::LuminanceMapping => "Luminance Mapping",
            Self::Davinci => "Adaptive Chroma",
            Self::SaturationPreserving => "Saturation Preserving",
        }
    }

    /// The compact tag used by the hash state.
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Clip => 1,
            Self::Simple => 2,
            Self::LuminanceMapping => 3,
            Self::Davinci => 4,
            Self::SaturationPreserving => 5,
        }
    }

    /// Resolves a stored menu key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|method| method.as_key() == key)
    }
}

/// Direction of the `simple` tone mapping method.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GamutMappingDynamicRange {
    /// Shoulder compression in the default output-max units.
    Compress,
    /// Linear expansion; the documented workbook default.
    Expand,
}

impl GamutMappingDynamicRange {
    /// The documented workbook default (`SIMPLE_TM_MODE_COMPRESS`).
    pub const DEFAULT: Self = Self::Compress;

    /// Every dynamic range entry, in workbook order.
    pub const ALL: [Self; 2] = [Self::Compress, Self::Expand];

    /// The stable menu key stored by the schema.
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Compress => "compress",
            Self::Expand => "expand",
        }
    }

    /// The schema-owned fallback caption (localized copy lives in FTL).
    pub const fn caption(self) -> &'static str {
        match self {
            Self::Compress => "Compress",
            Self::Expand => "Expand",
        }
    }

    /// The compact tag used by the hash state.
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Compress => 0,
            Self::Expand => 1,
        }
    }

    /// Resolves a stored menu key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|range| range.as_key() == key)
    }
}

/// Gamut mapping method against the working-space RGB cube.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GamutMappingMethod {
    /// No change; mapped RGB may remain outside `[0, 1]`.
    None,
    /// HSV saturation compression preserving hue and value (workbook default: None).
    SaturationCompression,
    /// Hard per-channel clip to `[0, 1]`.
    Clip,
}

impl GamutMappingMethod {
    /// The documented workbook default (`GM_NONE`).
    pub const DEFAULT: Self = Self::None;

    /// Every gamut mapping method, in workbook order.
    pub const ALL: [Self; 3] = [Self::None, Self::SaturationCompression, Self::Clip];

    /// The stable menu key stored by the schema.
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::SaturationCompression => "saturation_compression",
            Self::Clip => "clip",
        }
    }

    /// The schema-owned fallback caption (localized copy lives in FTL).
    pub const fn caption(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::SaturationCompression => "Saturation Compression",
            Self::Clip => "Clip",
        }
    }

    /// The compact tag used by the hash state.
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::SaturationCompression => 1,
            Self::Clip => 2,
        }
    }

    /// Resolves a stored menu key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|method| method.as_key() == key)
    }
}

/// Effective, derived OOTF state. Both directions on cancel (reciprocal);
/// both off or `advanced` off are also no OOTF.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GamutMappingOotf {
    /// No working-space OOTF is applied.
    None,
    /// `rgb *= Y^0.2`.
    Forward,
    /// `rgb /= Y^0.2`.
    Inverse,
}

/// The fourteen authored Gamut Mapping workbook controls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GamutMappingParameters {
    /// Gamma transfer function used for decode and encode.
    pub gamma: GamutMappingGamma,
    /// Tone mapping method.
    pub tone_mapping_method: GamutMappingToneMapping,
    /// Maximum input luminance, in nits.
    pub max_input_luminance: f32,
    /// Maximum output luminance, in nits.
    pub max_output_luminance: f32,
    /// Authored average input luminance (adaptation), in nits.
    pub average_input_luminance: f32,
    /// `simple` tone mapping direction.
    pub dynamic_range: GamutMappingDynamicRange,
    /// Saturation rolloff start for `saturation_preserving`, in nits.
    pub saturation_rolloff_start: f32,
    /// Saturation rolloff limit for `saturation_preserving`, in nits.
    pub saturation_rolloff_limit: f32,
    /// Gamut mapping method against the working RGB cube.
    pub gamut_mapping_method: GamutMappingMethod,
    /// HSV saturation knee for `saturation_compression`.
    pub saturation_knee: f32,
    /// Maximum saturation for `saturation_compression`.
    pub saturation_max: f32,
    /// Boolean-like master gate for the OOTF flags (`>= 0.5` is on).
    pub advanced: f32,
    /// Boolean-like forward OOTF flag (`>= 0.5` is on).
    pub apply_forward_ootf: f32,
    /// Boolean-like inverse OOTF flag (`>= 0.5` is on).
    pub apply_inverse_ootf: f32,
}

impl GamutMappingParameters {
    /// The documented workbook defaults in schema order.
    #[must_use]
    pub const fn documented_defaults() -> Self {
        Self {
            gamma: GamutMappingGamma::DEFAULT,
            tone_mapping_method: GamutMappingToneMapping::DEFAULT,
            max_input_luminance: GAMUT_MAPPING_DEFAULT_MAX_INPUT_LUMINANCE,
            max_output_luminance: GAMUT_MAPPING_DEFAULT_MAX_OUTPUT_LUMINANCE,
            average_input_luminance: GAMUT_MAPPING_DEFAULT_AVERAGE_INPUT_LUMINANCE,
            dynamic_range: GamutMappingDynamicRange::DEFAULT,
            saturation_rolloff_start: GAMUT_MAPPING_DEFAULT_SATURATION_ROLLOFF_START,
            saturation_rolloff_limit: GAMUT_MAPPING_DEFAULT_SATURATION_ROLLOFF_LIMIT,
            gamut_mapping_method: GamutMappingMethod::DEFAULT,
            saturation_knee: GAMUT_MAPPING_DEFAULT_SATURATION_KNEE,
            saturation_max: GAMUT_MAPPING_DEFAULT_SATURATION_MAX,
            advanced: GAMUT_MAPPING_DEFAULT_ADVANCED,
            apply_forward_ootf: GAMUT_MAPPING_DEFAULT_APPLY_FORWARD_OOTF,
            apply_inverse_ootf: GAMUT_MAPPING_DEFAULT_APPLY_INVERSE_OOTF,
        }
    }
}

impl Default for GamutMappingParameters {
    fn default() -> Self {
        Self::documented_defaults()
    }
}

/// Why Gamut Mapping controls or a frame could not be accepted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GamutMappingEffectError {
    /// Gamut Mapping controls were requested for a different effect type.
    #[error("Gamut Mapping controls may only be evaluated on builtin.gamut_mapping")]
    WrongEffectType,
    /// The fourteen-row bag is missing a canonical key.
    #[error("Gamut Mapping bag is missing parameter `{parameter}`")]
    MissingParameter {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The parameter carries a value type other than its declared menu/Float.
    #[error("Gamut Mapping parameter `{parameter}` has an unsupported value type")]
    WrongType {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The parameter is NaN or infinite.
    #[error("Gamut Mapping parameter `{parameter}` must be finite")]
    NonFinite {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The validated parameter left its inclusive hard range.
    #[error("Gamut Mapping parameter `{parameter}` is outside its declared range")]
    OutOfRange {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The stored enum key is not one of the supported bounded menu options.
    #[error("Gamut Mapping parameter `{parameter}` has unknown menu option `{key}`")]
    UnknownOption {
        /// Parameter identifier.
        parameter: &'static str,
        /// The unrecognized stored menu key.
        key: String,
    },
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
/// are [`GamutMappingEffectError::NonFinite`] and never misreported as out of range.
/// Authored values are never clamped or defaulted: only the zero sign is
/// canonicalised.
fn validate_parameter(
    parameter: &'static str,
    value: f32,
    minimum: f32,
    maximum: f32,
) -> Result<f32, GamutMappingEffectError> {
    if !value.is_finite() {
        return Err(GamutMappingEffectError::NonFinite { parameter });
    }
    if !(minimum..=maximum).contains(&value) {
        return Err(GamutMappingEffectError::OutOfRange { parameter });
    }
    Ok(canonical_zero(value))
}

/// Clamped Hermite smoothstep: `t*t*(3-2*t)` for `t` clamped to `[0, 1]`.
#[inline]
fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Tone shoulder in output-max units: linear below the adaptation knee, a
/// smoothstep roll-off to `1` at `x_max`, clamped to `min(x, 1)` when
/// `x_max <= 1`.
#[inline]
fn shoulder(x: f32, x_max: f32, knee: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x_max <= HIGHLIGHT_RAMP_MIN {
        return x.min(1.0);
    }
    if x <= knee {
        return x;
    }
    if x >= x_max {
        return 1.0;
    }
    let t = (x - knee) / (x_max - knee);
    knee + (1.0 - knee) * smoothstep(t)
}

/// The effective shoulder onset from the authored average input luminance.
#[inline]
fn tone_knee(average_input_luminance: f32) -> f32 {
    let adaptation =
        (average_input_luminance / AVERAGE_INPUT_REFERENCE).clamp(ADAPTATION_MIN, ADAPTATION_MAX);
    (TONE_KNEE * adaptation).clamp(TONE_KNEE_MIN, TONE_KNEE_MAX)
}

/// Dot product of a straight RGB sample with the working-space luminance
/// coefficients.
#[inline]
fn luminance(rgb: [f32; 3], coefficients: [f32; 3]) -> f32 {
    rgb[0] * coefficients[0] + rgb[1] * coefficients[1] + rgb[2] * coefficients[2]
}

/// A validated, canonical Gamut Mapping grade compiled for one working-space
/// luminance definition. It holds no temporal state and no frame analysis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GamutMappingGrade {
    parameters: GamutMappingParameters,
    working_color_space: WorkingColorSpace,
    resolved_gamma: GamutLimiterResolvedGamma,
    luminance_coefficients: [f32; 3],
    effective_ootf: GamutMappingOotf,
}

impl GamutMappingGrade {
    /// Validates and compiles one Gamut Mapping grade.
    ///
    /// All ten numeric controls are validated in schema order (finiteness
    /// before the inclusive range) and negative zero is canonicalised. Nothing
    /// is clamped or defaulted, and every control is validated even when the
    /// grade would otherwise be the identity. Menu selections are typed enum
    /// values; `grade_from_node` rejects unknown stored keys before reaching
    /// this constructor.
    ///
    /// # Errors
    ///
    /// Returns [`GamutMappingEffectError::NonFinite`] or
    /// [`GamutMappingEffectError::OutOfRange`] naming the first failing parameter.
    pub fn new(
        parameters: GamutMappingParameters,
        working_color_space: WorkingColorSpace,
    ) -> Result<Self, GamutMappingEffectError> {
        let max_input_luminance = validate_parameter(
            "max_input_luminance",
            parameters.max_input_luminance,
            GAMUT_MAPPING_MIN_NITS,
            GAMUT_MAPPING_MAX_NITS,
        )?;
        let max_output_luminance = validate_parameter(
            "max_output_luminance",
            parameters.max_output_luminance,
            GAMUT_MAPPING_MIN_NITS,
            GAMUT_MAPPING_MAX_NITS,
        )?;
        let average_input_luminance = validate_parameter(
            "average_input_luminance",
            parameters.average_input_luminance,
            GAMUT_MAPPING_MIN_AVERAGE_INPUT_LUMINANCE,
            GAMUT_MAPPING_MAX_AVERAGE_INPUT_LUMINANCE,
        )?;
        let saturation_rolloff_start = validate_parameter(
            "saturation_rolloff_start",
            parameters.saturation_rolloff_start,
            GAMUT_MAPPING_MIN_NITS,
            GAMUT_MAPPING_MAX_NITS,
        )?;
        let saturation_rolloff_limit = validate_parameter(
            "saturation_rolloff_limit",
            parameters.saturation_rolloff_limit,
            GAMUT_MAPPING_MIN_NITS,
            GAMUT_MAPPING_MAX_NITS,
        )?;
        let saturation_knee = validate_parameter(
            "saturation_knee",
            parameters.saturation_knee,
            GAMUT_MAPPING_MIN_NORMALIZED,
            GAMUT_MAPPING_MAX_NORMALIZED,
        )?;
        let saturation_max = validate_parameter(
            "saturation_max",
            parameters.saturation_max,
            GAMUT_MAPPING_MIN_NORMALIZED,
            GAMUT_MAPPING_MAX_NORMALIZED,
        )?;
        let advanced = validate_parameter(
            "advanced",
            parameters.advanced,
            GAMUT_MAPPING_MIN_NORMALIZED,
            GAMUT_MAPPING_MAX_NORMALIZED,
        )?;
        let apply_forward_ootf = validate_parameter(
            "apply_forward_ootf",
            parameters.apply_forward_ootf,
            GAMUT_MAPPING_MIN_NORMALIZED,
            GAMUT_MAPPING_MAX_NORMALIZED,
        )?;
        let apply_inverse_ootf = validate_parameter(
            "apply_inverse_ootf",
            parameters.apply_inverse_ootf,
            GAMUT_MAPPING_MIN_NORMALIZED,
            GAMUT_MAPPING_MAX_NORMALIZED,
        )?;
        let parameters = GamutMappingParameters {
            gamma: parameters.gamma,
            tone_mapping_method: parameters.tone_mapping_method,
            max_input_luminance,
            max_output_luminance,
            average_input_luminance,
            dynamic_range: parameters.dynamic_range,
            saturation_rolloff_start,
            saturation_rolloff_limit,
            gamut_mapping_method: parameters.gamut_mapping_method,
            saturation_knee,
            saturation_max,
            advanced,
            apply_forward_ootf,
            apply_inverse_ootf,
        };
        let forward = advanced >= 0.5 && apply_forward_ootf >= 0.5;
        let inverse = advanced >= 0.5 && apply_inverse_ootf >= 0.5;
        let effective_ootf = match (forward, inverse) {
            (true, false) => GamutMappingOotf::Forward,
            (false, true) => GamutMappingOotf::Inverse,
            _ => GamutMappingOotf::None,
        };
        Ok(Self {
            parameters,
            working_color_space,
            resolved_gamma: parameters.gamma.resolve(),
            luminance_coefficients: working_color_space.luminance_coefficients(),
            effective_ootf,
        })
    }

    /// The canonical validated parameters.
    #[must_use]
    pub const fn parameters(&self) -> &GamutMappingParameters {
        &self.parameters
    }

    /// The working color space whose luminance coefficients the grade uses.
    #[must_use]
    pub const fn working_color_space(&self) -> WorkingColorSpace {
        self.working_color_space
    }

    /// Shared RGB transfer, with Timeline resolved to linear light.
    #[must_use]
    pub const fn resolved_gamma(&self) -> GamutLimiterResolvedGamma {
        self.resolved_gamma
    }

    /// The working-space CIE Y coefficients used by tone, OOTF and the
    /// luminance-driven rolloff.
    #[must_use]
    pub const fn luminance_coefficients(&self) -> [f32; 3] {
        self.luminance_coefficients
    }

    /// The effective OOTF state after `advanced` gating and both-on cancelling.
    #[must_use]
    pub const fn effective_ootf(&self) -> GamutMappingOotf {
        self.effective_ootf
    }

    /// Whether the configuration is the exact identity: gamma resolves to
    /// Linear, tone mapping is None, gamut mapping is None and the effective
    /// OOTF is None. In that state every numeric control is inert, so the
    /// builder emits no op.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.resolved_gamma == GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Linear)
            && self.parameters.tone_mapping_method == GamutMappingToneMapping::None
            && self.parameters.gamut_mapping_method == GamutMappingMethod::None
            && self.effective_ootf == GamutMappingOotf::None
    }

    /// Fused point controls in shader order. Resolve adaptation, timeline
    /// transfer and mutually cancelling OOTF flags once per grade.
    #[must_use]
    pub fn gpu_controls(&self) -> [[f32; 4]; 5] {
        let p = &self.parameters;
        let [r, g, b] = self.luminance_coefficients;
        let direction = match self.effective_ootf {
            GamutMappingOotf::None => 0.0,
            GamutMappingOotf::Forward => 1.0,
            GamutMappingOotf::Inverse => -1.0,
        };
        [
            [
                f32::from(p.gamma.gpu_tag()),
                f32::from(p.tone_mapping_method.as_u8()),
                f32::from(p.gamut_mapping_method.as_u8()),
                f32::from(p.dynamic_range.as_u8()),
            ],
            [r, g, b, direction],
            [
                p.max_input_luminance,
                p.max_output_luminance,
                p.max_input_luminance / p.max_output_luminance,
                tone_knee(p.average_input_luminance),
            ],
            [
                p.saturation_rolloff_start,
                p.saturation_rolloff_limit,
                p.saturation_knee,
                p.saturation_max,
            ],
            [
                SHADOW_DESATURATION_END,
                HIGHLIGHT_RAMP_MIN,
                OOTF_EXPONENT,
                0.0,
            ],
        ]
    }

    /// Include the extra transfer stages for high dynamic range encodings.
    #[must_use]
    pub const fn estimated_cost(&self) -> u32 {
        GAMUT_MAPPING_ESTIMATED_COST
            + match self.parameters.gamma {
                GamutMappingGamma::St2084 | GamutMappingGamma::Rec2100Hlg => 4,
                GamutMappingGamma::Acescct => 1,
                _ => 0,
            }
    }

    /// Hashes the fourteen canonical control values in schema order, then the
    /// working color space. Enums hash as their compact `as_u8` tag, floats as
    /// canonical f32 bits (`-0.0` -> `+0.0`). Raw OOTF flags are hashed even
    /// when `advanced` masks them. Derived coefficients are not hashed because
    /// they are a deterministic function of the working space.
    pub fn hash_state(&self, state: &mut impl Hasher) {
        let p = &self.parameters;
        p.gamma.as_u8().hash(state);
        p.tone_mapping_method.as_u8().hash(state);
        canonical_zero(p.max_input_luminance).to_bits().hash(state);
        canonical_zero(p.max_output_luminance).to_bits().hash(state);
        canonical_zero(p.average_input_luminance).to_bits().hash(state);
        p.dynamic_range.as_u8().hash(state);
        canonical_zero(p.saturation_rolloff_start).to_bits().hash(state);
        canonical_zero(p.saturation_rolloff_limit).to_bits().hash(state);
        p.gamut_mapping_method.as_u8().hash(state);
        canonical_zero(p.saturation_knee).to_bits().hash(state);
        canonical_zero(p.saturation_max).to_bits().hash(state);
        canonical_zero(p.advanced).to_bits().hash(state);
        canonical_zero(p.apply_forward_ootf).to_bits().hash(state);
        canonical_zero(p.apply_inverse_ootf).to_bits().hash(state);
        self.working_color_space.hash(state);
    }

    /// Applies this grade to one straight working-space RGB pixel.
    ///
    /// Non-finite RGB samples return their input bits unchanged. The identity
    /// also returns its input bits unchanged. Otherwise the pipeline runs
    /// decode -> tone mapping -> gamut mapping -> OOTF -> encode. Alpha is not
    /// part of this entry point and is never touched by the frame helper.
    #[must_use]
    pub fn apply(self, rgb: [f32; 3]) -> [f32; 3] {
        if rgb.iter().any(|channel| !channel.is_finite()) {
            return rgb;
        }
        if self.is_identity() {
            return rgb;
        }
        let gamma = self.resolved_gamma;
        let linear = gamma.decode_rgb(rgb);
        // Out-of-range log codes and power curves can overflow the working
        // representation. Keep such samples out of the tone pipeline.
        if !matches!(gamma, GamutLimiterResolvedGamma::Cmt02(_))
            && linear.iter().any(|v| !v.is_finite())
        {
            return rgb;
        }
        let mapped = self.apply_tone_mapping(linear);
        let mapped = self.apply_gamut_mapping(mapped);
        let mapped = self.apply_ootf(mapped);
        let encoded = gamma.encode_rgb(mapped);
        if matches!(gamma, GamutLimiterResolvedGamma::Cmt02(_))
            || encoded.iter().all(|v| v.is_finite())
        {
            encoded
        } else {
            rgb
        }
    }

    /// Decode -> tone mapping stage on linear RGB.
    fn apply_tone_mapping(&self, linear: [f32; 3]) -> [f32; 3] {
        let p = &self.parameters;
        match p.tone_mapping_method {
            GamutMappingToneMapping::None => linear,
            GamutMappingToneMapping::Clip => linear.map(|value| {
                ((value * p.max_input_luminance) / p.max_output_luminance).clamp(0.0, 1.0)
            }),
            method => self.apply_luminance_tone_mapping(linear, method),
        }
    }

    /// The four luminance-domain tone methods. A non-positive or non-finite
    /// luminance skips tone work and returns the decoded channels unchanged.
    fn apply_luminance_tone_mapping(
        &self,
        linear: [f32; 3],
        method: GamutMappingToneMapping,
    ) -> [f32; 3] {
        let p = &self.parameters;
        let source_luminance = luminance(linear, self.luminance_coefficients);
        if !(source_luminance > 0.0 && source_luminance.is_finite()) {
            return linear;
        }
        let x_max = p.max_input_luminance / p.max_output_luminance;
        let x = source_luminance * x_max;
        let mapped_luminance = if method == GamutMappingToneMapping::Simple
            && p.dynamic_range == GamutMappingDynamicRange::Expand
        {
            if x_max < 1.0 {
                (x / x_max).clamp(0.0, 1.0)
            } else {
                x.min(1.0)
            }
        } else {
            shoulder(x, x_max, tone_knee(p.average_input_luminance))
        };
        let scale = mapped_luminance / source_luminance;
        let mut mapped = [linear[0] * scale, linear[1] * scale, linear[2] * scale];
        let fade = match method {
            GamutMappingToneMapping::Davinci => self.davinci_chroma_fade(x, x_max),
            GamutMappingToneMapping::SaturationPreserving => {
                self.saturation_preserving_fade(mapped_luminance)
            }
            _ => 0.0,
        };
        if fade >= 1.0 {
            mapped = [mapped_luminance; 3];
        } else if fade > 0.0 {
            let keep = 1.0 - fade;
            for channel in &mut mapped {
                *channel = mapped_luminance + (*channel - mapped_luminance) * keep;
            }
        }
        mapped
    }

    /// DaVinci's built-in brightest/darkest chroma fade, in `[0, 1]`. A zero
    /// weight leaves the shoulder-scaled channels bit-identical.
    fn davinci_chroma_fade(&self, x: f32, x_max: f32) -> f32 {
        let span = (x_max - 1.0).max(HIGHLIGHT_RAMP_MIN);
        let highlight = smoothstep((x - 1.0) / span);
        let shadow = if x_max > 1.0 {
            (1.0 - smoothstep(x / SHADOW_DESATURATION_END)) * (x_max - 1.0) / x_max
        } else {
            0.0
        };
        highlight.max(shadow)
    }

    /// `saturation_preserving`'s authored luminance-driven chroma fade in
    /// `[0, 1]`. `limit <= start` uses the step form from the contract.
    fn saturation_preserving_fade(&self, mapped_luminance: f32) -> f32 {
        let p = &self.parameters;
        let output_luminance = mapped_luminance * p.max_output_luminance;
        let t = if p.saturation_rolloff_limit > p.saturation_rolloff_start {
            (output_luminance - p.saturation_rolloff_start)
                / (p.saturation_rolloff_limit - p.saturation_rolloff_start)
        } else if output_luminance >= p.saturation_rolloff_start {
            1.0
        } else {
            0.0
        };
        smoothstep(t)
    }

    /// Gamut stage: `none` leaves extended values, `clip` clamps each channel,
    /// and `saturation_compression` clamps to the cube first and then remaps
    /// HSV saturation while preserving hue and value.
    fn apply_gamut_mapping(&self, mapped: [f32; 3]) -> [f32; 3] {
        let p = &self.parameters;
        match p.gamut_mapping_method {
            GamutMappingMethod::None => mapped,
            GamutMappingMethod::Clip => mapped.map(|channel| channel.clamp(0.0, 1.0)),
            GamutMappingMethod::SaturationCompression => {
                let mut clamped = mapped.map(|channel| channel.clamp(0.0, 1.0));
                let maximum = clamped[0].max(clamped[1]).max(clamped[2]);
                let minimum = clamped[0].min(clamped[1]).min(clamped[2]);
                if maximum <= 0.0 {
                    return clamped;
                }
                let saturation = (maximum - minimum) / maximum;
                let knee = p.saturation_knee;
                let saturation_max = p.saturation_max;
                // At saturation_max == 1 the map is the exact identity for
                // every saturation (S' = S); skip it so the default is a plain
                // clamp rather than a round-trip through HSV arithmetic. A
                // knee of 1 or a saturation at/below the knee is unchanged.
                if saturation <= knee || knee >= 1.0 || saturation_max >= 1.0 {
                    return clamped;
                }
                let remapped = (knee
                    + (saturation - knee) * (saturation_max - knee) / (1.0 - knee))
                    .clamp(0.0, 1.0);
                if maximum == minimum {
                    return clamped;
                }
                let chroma = maximum * remapped;
                let remapped_minimum = maximum - chroma;
                let range = maximum - minimum;
                let scale = chroma / range;
                for channel in &mut clamped {
                    // `N' = min' + (q - m) * chroma / (V - m)` preserves V at
                    // the max channel and maps the min channel to min'.
                    *channel = remapped_minimum + (*channel - minimum) * scale;
                }
                clamped
            }
        }
    }

    /// OOTF stage after gamut mapping: forward multiplies by `Y^0.2`, inverse
    /// divides by it, and both directions cancel. A non-positive or non-finite
    /// luminance is skipped.
    fn apply_ootf(&self, rgb: [f32; 3]) -> [f32; 3] {
        if self.effective_ootf == GamutMappingOotf::None {
            return rgb;
        }
        let sample_luminance = luminance(rgb, self.luminance_coefficients);
        if !(sample_luminance > 0.0 && sample_luminance.is_finite()) {
            return rgb;
        }
        let gain = sample_luminance.powf(OOTF_EXPONENT);
        if self.effective_ootf == GamutMappingOotf::Forward {
            rgb.map(|channel| channel * gain)
        } else {
            rgb.map(|channel| channel / gain)
        }
    }
}

impl Default for GamutMappingGrade {
    /// The documented workbook defaults compiled for LinearRec709.
    fn default() -> Self {
        Self::new(
            GamutMappingParameters::default(),
            WorkingColorSpace::LinearRec709,
        )
        .expect("the documented Gamut Mapping defaults are in range")
    }
}

/// Definition-stable identity of one builtin Gamut Mapping parameter.
fn gamut_mapping_parameter_id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::GamutMapping
        .parameter_id(parameter)
        .expect("builtin Gamut Mapping parameter identity")
}

/// Evaluates a Gamut Mapping node at `time` and validates every control.
///
/// All fourteen definition-stable parameter IDs are read at the exact authored
/// time in schema order. Menus must be one of the bounded stored keys; numeric
/// rows must be finite and inside their inclusive hard range. Missing, wrongly
/// typed, non-finite, out-of-range or unknown-option values fail closed with
/// the failing parameter named; nothing is defaulted, clamped or migrated. All
/// fourteen rows are validated even when the resulting grade would be the
/// exact identity.
///
/// # Errors
///
/// Returns [`GamutMappingEffectError::WrongEffectType`] for another effect and the
/// parameter-named error for any malformed bag or value.
pub fn gamut_mapping_grade_from_node(
    effect: &EffectNode,
    time: TimelineTime,
    working_color_space: WorkingColorSpace,
) -> Result<GamutMappingGrade, GamutMappingEffectError> {
    if effect.effect_type != EffectType::GamutMapping {
        return Err(GamutMappingEffectError::WrongEffectType);
    }
    let value = |parameter: &'static str| -> Result<PropertyValue, GamutMappingEffectError> {
        effect
            .evaluate_parameter(&gamut_mapping_parameter_id(parameter), time)
            .ok_or(GamutMappingEffectError::MissingParameter { parameter })
    };
    let menu = |parameter: &'static str| -> Result<String, GamutMappingEffectError> {
        match value(parameter)? {
            PropertyValue::Enum(key) => Ok(key),
            _ => Err(GamutMappingEffectError::WrongType { parameter }),
        }
    };
    let number = |parameter: &'static str| -> Result<f32, GamutMappingEffectError> {
        match value(parameter)? {
            PropertyValue::Float(number) => Ok(number),
            _ => Err(GamutMappingEffectError::WrongType { parameter }),
        }
    };
    let gamma_key = menu("gamma")?;
    let gamma = GamutMappingGamma::from_key(&gamma_key)
        .filter(|_| {
            let id = gamut_mapping_parameter_id("gamma");
            effect.properties.iter().any(|(_, property)| {
                property.descriptor.parameter_id() == &id
                    && property
                        .descriptor
                        .schema
                        .enum_options
                        .iter()
                        .map(|entry| entry.key.as_str())
                        .eq(GamutMappingGamma::ALL.map(GamutMappingGamma::as_key))
            })
        })
        .ok_or(GamutMappingEffectError::UnknownOption { parameter: "gamma", key: gamma_key })?;
    let tone_mapping_key = menu("tone_mapping_method")?;
    let tone_mapping_method = GamutMappingToneMapping::from_key(&tone_mapping_key).ok_or(
        GamutMappingEffectError::UnknownOption {
            parameter: "tone_mapping_method",
            key: tone_mapping_key,
        },
    )?;
    let max_input_luminance = number("max_input_luminance")?;
    let max_output_luminance = number("max_output_luminance")?;
    let average_input_luminance = number("average_input_luminance")?;
    let dynamic_range_key = menu("dynamic_range")?;
    let dynamic_range = GamutMappingDynamicRange::from_key(&dynamic_range_key).ok_or(
        GamutMappingEffectError::UnknownOption {
            parameter: "dynamic_range",
            key: dynamic_range_key,
        },
    )?;
    let saturation_rolloff_start = number("saturation_rolloff_start")?;
    let saturation_rolloff_limit = number("saturation_rolloff_limit")?;
    let gamut_mapping_key = menu("gamut_mapping_method")?;
    let gamut_mapping_method = GamutMappingMethod::from_key(&gamut_mapping_key).ok_or(
        GamutMappingEffectError::UnknownOption {
            parameter: "gamut_mapping_method",
            key: gamut_mapping_key,
        },
    )?;
    let saturation_knee = number("saturation_knee")?;
    let saturation_max = number("saturation_max")?;
    let advanced = number("advanced")?;
    let apply_forward_ootf = number("apply_forward_ootf")?;
    let apply_inverse_ootf = number("apply_inverse_ootf")?;
    GamutMappingGrade::new(
        GamutMappingParameters {
            gamma,
            tone_mapping_method,
            max_input_luminance,
            max_output_luminance,
            average_input_luminance,
            dynamic_range,
            saturation_rolloff_start,
            saturation_rolloff_limit,
            gamut_mapping_method,
            saturation_knee,
            saturation_max,
            advanced,
            apply_forward_ootf,
            apply_inverse_ootf,
        },
        working_color_space,
    )
}

/// Keeps Gamut Mapping authoring errors parameter-named when the generic
/// property-schema gate rejects a value first. Valid bags return `None` and
/// keep the generic schema message.
pub(crate) fn authored_validation_reason(effect: &EffectNode) -> Option<String> {
    if effect.effect_type != EffectType::GamutMapping {
        return None;
    }
    gamut_mapping_grade_from_node(effect, TimelineTime::ZERO, WorkingColorSpace::LinearRec709)
        .err()
        .map(|error| error.to_string())
}

/// Applies one validated Gamut Mapping grade in place to a full frame of
/// straight working-space RGBA Float32 pixels.
///
/// This is an independent reference entry; the production CPU point path uses
/// the same [`GamutMappingGrade::apply`] through the shared controlled point
/// helper. It returns `true` when the dimensions are non-zero and match the
/// pixel buffer (including for the exact identity, which writes nothing);
/// zero dimensions, a width/height overflow or a buffer-length mismatch return
/// `false` without writing anything.
///
/// A pixel participates iff its clamped alpha has positive coverage; alpha is
/// never written and non-finite RGB passes through bit-identically. There is
/// no scratch allocation, temporal read or frame analysis.
pub fn gamut_mapping_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &GamutMappingGrade,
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
        if !crate::has_positive_coverage(pixel[3].clamp(0.0, 1.0)) {
            continue;
        }
        let rgb = grade.apply([pixel[0], pixel[1], pixel[2]]);
        pixel[0] = rgb[0];
        pixel[1] = rgb[1];
        pixel[2] = rgb[2];
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::Hasher;

    use crate::EffectNodeExt;
    use crate::EffectRenderOp;

    const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;

    const NUMERIC_PARAMETERS: [&str; 10] = [
        "max_input_luminance",
        "max_output_luminance",
        "average_input_luminance",
        "saturation_rolloff_start",
        "saturation_rolloff_limit",
        "saturation_knee",
        "saturation_max",
        "advanced",
        "apply_forward_ootf",
        "apply_inverse_ootf",
    ];

    fn params() -> GamutMappingParameters {
        GamutMappingParameters::documented_defaults()
    }

    fn grade_in(
        parameters: GamutMappingParameters,
        working: WorkingColorSpace,
    ) -> GamutMappingGrade {
        GamutMappingGrade::new(parameters, working).expect("valid Gamut Mapping grade")
    }

    fn grade_with(control: impl FnOnce(&mut GamutMappingParameters)) -> GamutMappingGrade {
        let mut parameters = params();
        control(&mut parameters);
        grade_in(parameters, WS)
    }

    #[test]
    fn point_controls_resolve_working_luma_timeline_gamma_and_ootf() {
        let space = WorkingColorSpace::LinearP3D65;
        let [r, g, b] = space.luminance_coefficients();
        for (advanced, forward, inverse, direction) in [
            (0.49, 1.0, 0.0, 0.0),
            (0.5, 0.5, 0.0, 1.0),
            (1.0, 0.0, 0.5, -1.0),
            (1.0, 1.0, 1.0, 0.0),
        ] {
            let p = GamutMappingParameters {
                advanced,
                apply_forward_ootf: forward,
                apply_inverse_ootf: inverse,
                max_input_luminance: 800.0,
                max_output_luminance: 200.0,
                ..params()
            };
            let cells = grade_in(p, space).gpu_controls();
            assert_eq!(
                cells[0],
                [
                    f32::from(ColorSpaceTransformGamma::Linear.as_u8()),
                    4.0,
                    0.0,
                    0.0
                ]
            );
            assert_eq!(cells[1], [r, g, b, direction]);
            assert_eq!(
                cells[2],
                [800.0, 200.0, 4.0, tone_knee(p.average_input_luminance)]
            );
            assert_eq!(
                cells[3],
                [
                    p.saturation_rolloff_start,
                    p.saturation_rolloff_limit,
                    p.saturation_knee,
                    p.saturation_max
                ]
            );
            assert_eq!(
                cells[4],
                [
                    SHADOW_DESATURATION_END,
                    HIGHLIGHT_RAMP_MIN,
                    OOTF_EXPONENT,
                    0.0
                ]
            );
        }
    }

    fn grade_error(control: impl FnOnce(&mut GamutMappingParameters)) -> GamutMappingEffectError {
        let mut parameters = params();
        control(&mut parameters);
        GamutMappingGrade::new(parameters, WS).expect_err("invalid Gamut Mapping grade")
    }

    fn set_numeric(parameters: &mut GamutMappingParameters, index: usize, value: f32) {
        match index {
            0 => parameters.max_input_luminance = value,
            1 => parameters.max_output_luminance = value,
            2 => parameters.average_input_luminance = value,
            3 => parameters.saturation_rolloff_start = value,
            4 => parameters.saturation_rolloff_limit = value,
            5 => parameters.saturation_knee = value,
            6 => parameters.saturation_max = value,
            7 => parameters.advanced = value,
            8 => parameters.apply_forward_ootf = value,
            9 => parameters.apply_inverse_ootf = value,
            _ => panic!("numeric control index {index} is out of range"),
        }
    }

    fn numeric_value(parameters: &GamutMappingParameters, index: usize) -> f32 {
        match index {
            0 => parameters.max_input_luminance,
            1 => parameters.max_output_luminance,
            2 => parameters.average_input_luminance,
            3 => parameters.saturation_rolloff_start,
            4 => parameters.saturation_rolloff_limit,
            5 => parameters.saturation_knee,
            6 => parameters.saturation_max,
            7 => parameters.advanced,
            8 => parameters.apply_forward_ootf,
            9 => parameters.apply_inverse_ootf,
            _ => panic!("numeric control index {index} is out of range"),
        }
    }

    fn numeric_range(index: usize) -> (f32, f32) {
        match index {
            0 | 1 | 3 | 4 => (GAMUT_MAPPING_MIN_NITS, GAMUT_MAPPING_MAX_NITS),
            2 => (
                GAMUT_MAPPING_MIN_AVERAGE_INPUT_LUMINANCE,
                GAMUT_MAPPING_MAX_AVERAGE_INPUT_LUMINANCE,
            ),
            _ => (GAMUT_MAPPING_MIN_NORMALIZED, GAMUT_MAPPING_MAX_NORMALIZED),
        }
    }

    fn assert_rgb_close(actual: [f32; 3], expected: [f32; 3], epsilon: f32, context: &str) {
        for channel in 0..3 {
            assert!(
                (actual[channel] - expected[channel]).abs() <= epsilon,
                "{context}: channel {channel}: actual={} expected={} epsilon={epsilon}",
                actual[channel],
                expected[channel]
            );
        }
    }

    fn assert_rgb_bits(actual: [f32; 3], expected: [f32; 3], context: &str) {
        for channel in 0..3 {
            assert_eq!(
                actual[channel].to_bits(),
                expected[channel].to_bits(),
                "{context}: channel {channel} actual={actual:?} expected={expected:?}"
            );
        }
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

    fn grade_hash_bytes(grade: &GamutMappingGrade) -> Vec<u8> {
        let mut hasher = RecordingHasher::default();
        grade.hash_state(&mut hasher);
        hasher.bytes
    }

    fn op_hash_bytes(grade: GamutMappingGrade) -> Vec<u8> {
        let mut hasher = RecordingHasher::default();
        EffectRenderOp::GamutMapping { grade }.hash_signature(&mut hasher);
        hasher.bytes
    }

    fn expected_grade_payload(
        parameters: &GamutMappingParameters,
        working: WorkingColorSpace,
    ) -> Vec<u8> {
        let mut expected = Vec::new();
        expected.push(parameters.gamma.as_u8());
        expected.push(parameters.tone_mapping_method.as_u8());
        for value in [
            parameters.max_input_luminance,
            parameters.max_output_luminance,
            parameters.average_input_luminance,
        ] {
            expected.extend_from_slice(&canonical_zero(value).to_bits().to_ne_bytes());
        }
        expected.push(parameters.dynamic_range.as_u8());
        for value in [
            parameters.saturation_rolloff_start,
            parameters.saturation_rolloff_limit,
        ] {
            expected.extend_from_slice(&canonical_zero(value).to_bits().to_ne_bytes());
        }
        expected.push(parameters.gamut_mapping_method.as_u8());
        for value in [
            parameters.saturation_knee,
            parameters.saturation_max,
            parameters.advanced,
            parameters.apply_forward_ootf,
            parameters.apply_inverse_ootf,
        ] {
            expected.extend_from_slice(&canonical_zero(value).to_bits().to_ne_bytes());
        }
        let mut working_hasher = RecordingHasher::default();
        working.hash(&mut working_hasher);
        expected.extend_from_slice(&working_hasher.bytes);
        expected
    }

    fn identity_params() -> GamutMappingParameters {
        let mut parameters = params();
        parameters.gamma = GamutMappingGamma::Linear;
        parameters.tone_mapping_method = GamutMappingToneMapping::None;
        parameters.gamut_mapping_method = GamutMappingMethod::None;
        parameters
    }

    fn spread(rgb: [f32; 3]) -> f32 {
        rgb[0].max(rgb[1]).max(rgb[2]) - rgb[0].min(rgb[1]).min(rgb[2])
    }

    fn assert_frame_bits(left: &[[f32; 4]], right: &[[f32; 4]], context: &str) {
        assert_eq!(left.len(), right.len(), "{context}: frame length");
        for (index, (actual, expected)) in left.iter().zip(right.iter()).enumerate() {
            for channel in 0..4 {
                assert_eq!(
                    actual[channel].to_bits(),
                    expected[channel].to_bits(),
                    "{context}: pixel {index} channel {channel} actual={actual:?} expected={expected:?}"
                );
            }
        }
    }

    #[test]
    fn extended_transfers_decouple_display_luminance_from_tone_controls() {
        let hlg_half = (1.0f32 / 12.0).powf(1.2);
        for (gamma, code, linear) in [
            (GamutMappingGamma::Gamma25, 0.5, 0.5f32.powf(2.5)),
            (GamutMappingGamma::Acescct, 0.155_251_15, 0.007_812_5),
            (GamutMappingGamma::Acescct, 0.413_588_4, 0.18),
            (GamutMappingGamma::St2084, 0.508_078_4, 0.01),
            (GamutMappingGamma::St2084, 0.751_827_1, 0.1),
            (GamutMappingGamma::Rec2100Hlg, 0.5, hlg_half),
        ] {
            let transfer = gamma.resolve();
            for actual in transfer.decode_rgb([code; 3]) {
                assert!((linear - actual).abs() < 1e-6, "{gamma:?}: {actual}");
            }
            for actual in transfer.encode_rgb([linear; 3]) {
                assert!((code - actual).abs() < 1e-6, "{gamma:?}: {actual}");
            }
        }
        let hlg = GamutMappingGamma::Rec2100Hlg.resolve();
        assert!(hlg.decode_rgb([0.5; 3])[0] > hlg.decode_rgb([0.5, 0., 0.])[0]);
    }

    #[test]
    fn menus_restore_their_documented_keys_defaults_order_and_captions() {
        assert_eq!(GamutMappingGamma::DEFAULT, GamutMappingGamma::Timeline);
        assert_eq!(
            GamutMappingGamma::ALL.map(GamutMappingGamma::as_key),
            [
                "timeline",
                "linear",
                "srgb",
                "rec709",
                "gamma_2_2",
                "gamma_2_4",
                "gamma_2_6",
                "gamma_2_5",
                "acescct",
                "st2084",
                "rec2100_hlg",
            ]
        );
        assert_eq!(
            GamutMappingGamma::ALL.map(GamutMappingGamma::caption),
            [
                "Use timeline",
                "Linear",
                "sRGB",
                "Rec.709",
                "Gamma 2.2",
                "Gamma 2.4",
                "Gamma 2.6",
                "Gamma 2.5",
                "ACEScct",
                "ST2084",
                "Rec.2100 HLG",
            ]
        );
        for (index, gamma) in GamutMappingGamma::ALL.into_iter().enumerate() {
            assert_eq!(gamma.as_u8(), index as u8);
            assert_eq!(GamutMappingGamma::from_key(gamma.as_key()), Some(gamma));
        }
        assert_eq!(GamutMappingGamma::from_key("pq"), None);
        assert_eq!(
            GamutMappingGamma::Timeline.resolve(),
            GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Linear)
        );
        assert_eq!(
            GamutMappingGamma::Linear.resolve(),
            GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Linear)
        );
        assert_eq!(
            GamutMappingGamma::Srgb.resolve(),
            GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Srgb)
        );
        assert_eq!(
            GamutMappingGamma::Rec709.resolve(),
            GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Rec709)
        );
        assert_eq!(
            GamutMappingGamma::Gamma22.resolve(),
            GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Gamma22)
        );
        assert_eq!(
            GamutMappingGamma::Gamma24.resolve(),
            GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Gamma24)
        );
        assert_eq!(
            GamutMappingGamma::Gamma26.resolve(),
            GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Gamma26)
        );

        assert_eq!(
            GamutMappingToneMapping::DEFAULT,
            GamutMappingToneMapping::Davinci
        );
        assert_eq!(
            GamutMappingToneMapping::ALL.map(GamutMappingToneMapping::as_key),
            [
                "none",
                "clip",
                "simple",
                "luminance_mapping",
                "davinci",
                "saturation_preserving"
            ]
        );
        assert_eq!(
            GamutMappingToneMapping::ALL.map(GamutMappingToneMapping::caption),
            [
                "None",
                "Clip",
                "Simple",
                "Luminance Mapping",
                "Adaptive Chroma",
                "Saturation Preserving"
            ]
        );
        for (index, method) in GamutMappingToneMapping::ALL.into_iter().enumerate() {
            assert_eq!(method.as_u8(), index as u8);
            assert_eq!(
                GamutMappingToneMapping::from_key(method.as_key()),
                Some(method)
            );
        }
        assert_eq!(GamutMappingToneMapping::from_key("reinhard"), None);

        assert_eq!(
            GamutMappingDynamicRange::DEFAULT,
            GamutMappingDynamicRange::Compress
        );
        assert_eq!(
            GamutMappingDynamicRange::ALL.map(GamutMappingDynamicRange::as_key),
            ["compress", "expand"]
        );
        assert_eq!(
            GamutMappingDynamicRange::ALL.map(GamutMappingDynamicRange::caption),
            ["Compress", "Expand"]
        );
        for (index, range) in GamutMappingDynamicRange::ALL.into_iter().enumerate() {
            assert_eq!(range.as_u8(), index as u8);
            assert_eq!(
                GamutMappingDynamicRange::from_key(range.as_key()),
                Some(range)
            );
        }
        assert_eq!(GamutMappingDynamicRange::from_key("automatic"), None);

        assert_eq!(GamutMappingMethod::DEFAULT, GamutMappingMethod::None);
        assert_eq!(
            GamutMappingMethod::ALL.map(GamutMappingMethod::as_key),
            ["none", "saturation_compression", "clip"]
        );
        assert_eq!(
            GamutMappingMethod::ALL.map(GamutMappingMethod::caption),
            ["None", "Saturation Compression", "Clip"]
        );
        for (index, method) in GamutMappingMethod::ALL.into_iter().enumerate() {
            assert_eq!(method.as_u8(), index as u8);
            assert_eq!(GamutMappingMethod::from_key(method.as_key()), Some(method));
        }
        assert_eq!(GamutMappingMethod::from_key("desaturate"), None);

        let defaults = GamutMappingParameters::documented_defaults();
        assert_eq!(defaults, GamutMappingParameters::default());
        assert_eq!(defaults.gamma, GamutMappingGamma::Timeline);
        assert_eq!(
            defaults.tone_mapping_method,
            GamutMappingToneMapping::Davinci
        );
        assert_eq!(defaults.max_input_luminance, 100.0);
        assert_eq!(defaults.max_output_luminance, 100.0);
        assert_eq!(defaults.average_input_luminance, 9.0);
        assert_eq!(defaults.dynamic_range, GamutMappingDynamicRange::Compress);
        assert_eq!(defaults.saturation_rolloff_start, 100.0);
        assert_eq!(defaults.saturation_rolloff_limit, 10_000.0);
        assert_eq!(defaults.gamut_mapping_method, GamutMappingMethod::None);
        assert_eq!(defaults.saturation_knee, 0.9);
        assert_eq!(defaults.saturation_max, 1.0);
        assert_eq!(defaults.advanced, 1.0);
        assert_eq!(defaults.apply_forward_ootf, 0.0);
        assert_eq!(defaults.apply_inverse_ootf, 0.0);
    }

    #[test]
    fn validation_rejects_non_finite_and_out_of_range_values_per_parameter_without_clamping() {
        for (index, parameter) in NUMERIC_PARAMETERS.into_iter().enumerate() {
            for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let error = grade_error(|parameters| set_numeric(parameters, index, value));
                assert_eq!(error, GamutMappingEffectError::NonFinite { parameter });
                assert!(error.to_string().contains(parameter), "{error}");
            }
            let (minimum, maximum) = numeric_range(index);
            let below = if minimum == 0.0 {
                -0.000_1
            } else {
                minimum - 0.5
            };
            for value in [below, maximum + 0.5, -2.0, 100_000.0] {
                let error = grade_error(|parameters| set_numeric(parameters, index, value));
                assert_eq!(error, GamutMappingEffectError::OutOfRange { parameter });
                assert!(error.to_string().contains(parameter), "{error}");
            }
            // Inclusive endpoints validate and are never replaced.
            for value in [minimum, maximum] {
                let valid = grade_with(|parameters| set_numeric(parameters, index, value));
                assert_eq!(numeric_value(valid.parameters(), index), value);
            }
        }

        // Values are rejected, never clamped or defaulted: the failing value
        // does not survive into a grade at all. A valid extreme is kept as-is.
        let extreme = grade_with(|parameters| {
            parameters.max_input_luminance = GAMUT_MAPPING_MAX_NITS;
            parameters.saturation_knee = 0.25;
        });
        assert_eq!(
            extreme.parameters().max_input_luminance,
            GAMUT_MAPPING_MAX_NITS
        );
        assert_eq!(extreme.parameters().saturation_knee, 0.25);

        // Several bad values report the first failing parameter in schema order.
        let error = grade_error(|parameters| {
            parameters.max_input_luminance = f32::NAN;
            parameters.max_output_luminance = 0.0;
        });
        assert_eq!(
            error,
            GamutMappingEffectError::NonFinite { parameter: "max_input_luminance" }
        );
        let error = grade_error(|parameters| {
            parameters.max_output_luminance = 100_001.0;
            parameters.average_input_luminance = f32::NEG_INFINITY;
        });
        assert_eq!(
            error,
            GamutMappingEffectError::OutOfRange { parameter: "max_output_luminance" }
        );
    }

    #[test]
    fn identity_controls_still_validate_and_negative_zero_is_canonical() {
        let identity = grade_in(identity_params(), WS);
        assert!(identity.is_identity());
        for (index, parameter) in NUMERIC_PARAMETERS.into_iter().enumerate() {
            let error = {
                let mut parameters = identity_params();
                set_numeric(&mut parameters, index, f32::NAN);
                GamutMappingGrade::new(parameters, WS).expect_err("identity still validates")
            };
            assert_eq!(error, GamutMappingEffectError::NonFinite { parameter });
        }

        // Negative zero canonicalises to positive zero for every control whose
        // minimum is zero; equality and hash then match the positive-zero grade.
        for index in [2usize, 5, 6, 7, 8, 9] {
            let mut positive = params();
            set_numeric(&mut positive, index, 0.0);
            let mut negative = positive;
            set_numeric(&mut negative, index, -0.0);
            let positive_grade = grade_in(positive, WS);
            let negative_grade = grade_in(negative, WS);
            assert_eq!(
                negative_grade,
                positive_grade,
                "{parameter} negative zero",
                parameter = NUMERIC_PARAMETERS[index]
            );
            assert_eq!(
                numeric_value(negative_grade.parameters(), index).to_bits(),
                0,
                "{} must be stored as +0.0",
                NUMERIC_PARAMETERS[index]
            );
            assert_eq!(
                grade_hash_bytes(&negative_grade),
                grade_hash_bytes(&positive_grade)
            );
        }

        // Another effect type is rejected before any property is read.
        let other = EffectNode::with_defaults(EffectType::BasicCorrection);
        assert_eq!(
            gamut_mapping_grade_from_node(&other, TimelineTime::ZERO, WS),
            Err(GamutMappingEffectError::WrongEffectType)
        );
    }

    #[test]
    fn identity_is_linear_gamma_none_tone_none_gamut_and_no_effective_ootf() {
        assert!(grade_in(identity_params(), WS).is_identity());
        let mut timeline_identity = identity_params();
        timeline_identity.gamma = GamutMappingGamma::Timeline;
        assert!(grade_in(timeline_identity, WS).is_identity());

        let default = GamutMappingGrade::default();
        assert!(!default.is_identity());

        let mut srgb = identity_params();
        srgb.gamma = GamutMappingGamma::Srgb;
        assert!(!grade_in(srgb, WS).is_identity());

        for method in [
            GamutMappingToneMapping::Clip,
            GamutMappingToneMapping::Simple,
            GamutMappingToneMapping::LuminanceMapping,
            GamutMappingToneMapping::Davinci,
            GamutMappingToneMapping::SaturationPreserving,
        ] {
            let mut parameters = identity_params();
            parameters.tone_mapping_method = method;
            assert!(
                !grade_in(parameters, WS).is_identity(),
                "{method:?} is not identity"
            );
        }
        for method in [
            GamutMappingMethod::SaturationCompression,
            GamutMappingMethod::Clip,
        ] {
            let mut parameters = identity_params();
            parameters.gamut_mapping_method = method;
            assert!(
                !grade_in(parameters, WS).is_identity(),
                "{method:?} is not identity"
            );
        }

        let mut forward = identity_params();
        forward.apply_forward_ootf = 1.0;
        let forward_grade = grade_in(forward, WS);
        assert!(!forward_grade.is_identity());
        assert_eq!(forward_grade.effective_ootf(), GamutMappingOotf::Forward);

        let mut inverse = identity_params();
        inverse.apply_inverse_ootf = 1.0;
        let inverse_grade = grade_in(inverse, WS);
        assert!(!inverse_grade.is_identity());
        assert_eq!(inverse_grade.effective_ootf(), GamutMappingOotf::Inverse);

        // Both flags on are reciprocal and cancel; advanced=0 masks either flag.
        let mut both = identity_params();
        both.apply_forward_ootf = 1.0;
        both.apply_inverse_ootf = 1.0;
        let both_grade = grade_in(both, WS);
        assert!(both_grade.is_identity());
        assert_eq!(both_grade.effective_ootf(), GamutMappingOotf::None);

        let mut masked_forward = identity_params();
        masked_forward.advanced = 0.0;
        masked_forward.apply_forward_ootf = 1.0;
        let masked_forward_grade = grade_in(masked_forward, WS);
        assert!(masked_forward_grade.is_identity());
        assert_eq!(
            masked_forward_grade.effective_ootf(),
            GamutMappingOotf::None
        );

        let mut masked_inverse = identity_params();
        masked_inverse.advanced = 0.0;
        masked_inverse.apply_inverse_ootf = 1.0;
        assert!(grade_in(masked_inverse, WS).is_identity());

        let mut masked_both = identity_params();
        masked_both.advanced = 0.0;
        masked_both.apply_forward_ootf = 1.0;
        masked_both.apply_inverse_ootf = 1.0;
        assert!(grade_in(masked_both, WS).is_identity());

        // An identity grade returns every finite sample bit-identically,
        // including negative, extended and negative-zero inputs.
        let identity_grade = grade_in(identity_params(), WS);
        for rgb in [
            [0.5, 0.25, 0.1],
            [2.0, -0.5, 0.25],
            [-3.0, 4.0, -5.0],
            [-0.0, 0.0, -0.0],
        ] {
            assert_rgb_bits(identity_grade.apply(rgb), rgb, "identity preserves bits");
        }
    }

    #[test]
    fn default_grade_matches_documented_golden_vectors_and_in_range_is_bit_identical() {
        let default = GamutMappingGrade::default();
        assert_eq!(default, grade_in(params(), WS));
        assert!(!default.is_identity());
        assert_eq!(default.estimated_cost(), 4);
        assert_eq!(
            default.resolved_gamma(),
            GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Linear)
        );
        assert_eq!(default.effective_ootf(), GamutMappingOotf::None);
        assert_eq!(default.luminance_coefficients(), [0.2126, 0.7152, 0.0722]);
        assert_eq!(default.working_color_space(), WS);
        assert_eq!(default.parameters(), &params());

        for rgb in [[0.5, 0.25, 0.1], [0.95, 0.95, 0.95], [0.0, 0.0, 0.0]] {
            assert_rgb_bits(default.apply(rgb), rgb, "default in-range bit identity");
        }
        // Y <= 1 is bit-identical even when an individual channel exceeds 1.
        assert_rgb_bits(
            default.apply([2.0, 0.5, 0.1]),
            [2.0, 0.5, 0.1],
            "low-luma extended bits",
        );

        // Above 1 output-luminance units the shoulder compresses and the
        // highlight fade neutralises the colour.
        assert_rgb_close(
            default.apply([2.0, 2.0, 2.0]),
            [1.0, 1.0, 1.0],
            2.0e-4,
            "over-bright grey",
        );
        assert_rgb_close(
            default.apply([4.0, 2.0, 1.0]),
            [1.0, 1.0, 1.0],
            2.0e-4,
            "over-bright saturated",
        );
        assert_rgb_close(
            default.apply([2.0, 2.0, 0.5]),
            [1.001_869, 1.001_869, 0.975_983],
            2.0e-4,
            "over-bright partially saturated",
        );
        assert!(default.apply([2.0, 2.0, 0.5]).iter().all(|value| value.is_finite()));
    }

    #[test]
    fn gamma_resolution_roundtrips_sdr_curves_and_keeps_extended_values() {
        // The CMT-02 sRGB decode sanity value the workbook contract relies on.
        assert!(
            (crate::color_space_transform::decode_transfer(0.5, ColorSpaceTransformGamma::Srgb)
                - 0.214_041_14)
                .abs()
                <= 1.0e-6
        );

        for gamma in [GamutMappingGamma::Timeline, GamutMappingGamma::Linear] {
            let mut parameters = identity_params();
            parameters.gamma = gamma;
            let resolved = grade_in(parameters, WS);
            assert_eq!(
                resolved.resolved_gamma(),
                GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Linear)
            );
            assert!(resolved.is_identity(), "{gamma:?} resolves to Linear");
        }

        for gamma in [
            GamutMappingGamma::Srgb,
            GamutMappingGamma::Rec709,
            GamutMappingGamma::Gamma22,
            GamutMappingGamma::Gamma24,
            GamutMappingGamma::Gamma26,
        ] {
            let grade = grade_with(|parameters| {
                parameters.gamma = gamma;
                parameters.tone_mapping_method = GamutMappingToneMapping::None;
                parameters.gamut_mapping_method = GamutMappingMethod::None;
            });
            assert!(!grade.is_identity(), "{gamma:?} decode/encode is active");
            for rgb in [[0.0, 0.02, 0.18], [0.5, 0.8, 1.0], [1.7, -0.2, 0.5]] {
                assert_rgb_close(
                    grade.apply(rgb),
                    rgb,
                    2.0e-5,
                    &format!("{gamma:?} decode/encode round-trip {rgb:?}"),
                );
            }
        }

        // A non-linear gamma really changes the tone result: sRGB decode then
        // simple compress at 100 -> 200 nits is not the linear 0.25 grey.
        let srgb_simple = grade_with(|parameters| {
            parameters.gamma = GamutMappingGamma::Srgb;
            parameters.tone_mapping_method = GamutMappingToneMapping::Simple;
            parameters.dynamic_range = GamutMappingDynamicRange::Compress;
            parameters.max_input_luminance = 100.0;
            parameters.max_output_luminance = 200.0;
        });
        assert_rgb_close(
            srgb_simple.apply([0.5, 0.5, 0.5]),
            [0.360_780, 0.360_780, 0.360_780],
            2.0e-4,
            "sRGB decode + simple compress + sRGB encode",
        );
        let linear_simple = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Simple;
            parameters.dynamic_range = GamutMappingDynamicRange::Compress;
            parameters.max_input_luminance = 100.0;
            parameters.max_output_luminance = 200.0;
        });
        assert_rgb_close(
            linear_simple.apply([0.5, 0.5, 0.5]),
            [0.25, 0.25, 0.25],
            2.0e-4,
            "linear simple compress",
        );
    }

    #[test]
    fn tone_none_is_inert_and_clip_scales_and_clamps_per_channel() {
        // `none` does not apply I/O: an active OOTF grade is bit-identical
        // across every otherwise inert numeric control.
        let ootf_base = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::None;
            parameters.apply_forward_ootf = 1.0;
        });
        let rgb = [0.18, 0.36, 0.72];
        let mapped = ootf_base.apply(rgb);
        assert_rgb_close(
            mapped,
            [0.145_720, 0.291_440, 0.582_880],
            2.0e-4,
            "ootf only golden",
        );
        let ootf_modified = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::None;
            parameters.apply_forward_ootf = 1.0;
            parameters.max_input_luminance = 1000.0;
            parameters.max_output_luminance = 50.0;
            parameters.average_input_luminance = 100.0;
            parameters.dynamic_range = GamutMappingDynamicRange::Expand;
            parameters.saturation_rolloff_start = 5000.0;
            parameters.saturation_rolloff_limit = 5000.0;
        });
        assert_rgb_bits(
            ootf_modified.apply(rgb),
            mapped,
            "tone none ignores I/O/avg/range/rolloff",
        );

        // `clip` scales by I / O per channel and clamps to [0, 1]; average,
        // dynamic range and both rolloff values are inert.
        let brighten = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Clip;
            parameters.max_input_luminance = 1000.0;
            parameters.max_output_luminance = 100.0;
        });
        assert_rgb_close(
            brighten.apply([0.05, 0.2, 0.5]),
            [0.5, 1.0, 1.0],
            1.0e-6,
            "clip up",
        );
        let darken = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Clip;
            parameters.max_input_luminance = 50.0;
            parameters.max_output_luminance = 200.0;
        });
        assert_rgb_close(
            darken.apply([0.5, 0.2, 0.1]),
            [0.125, 0.05, 0.025],
            1.0e-6,
            "clip down",
        );
        let default_clip = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Clip;
        });
        assert_rgb_close(
            default_clip.apply([0.5, -0.2, 0.1]),
            [0.5, 0.0, 0.1],
            1.0e-6,
            "clip default I=O clamps negatives",
        );
        let clip_modified = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Clip;
            parameters.average_input_luminance = 100.0;
            parameters.dynamic_range = GamutMappingDynamicRange::Expand;
            parameters.saturation_rolloff_start = 5000.0;
            parameters.saturation_rolloff_limit = 5000.0;
        });
        for rgb in [[0.05, 0.2, 0.5], [0.5, -0.2, 0.1], [2.0, 2.0, 0.5]] {
            assert_rgb_bits(
                clip_modified.apply(rgb),
                default_clip.apply(rgb),
                "clip ignores avg/dynamic/rolloff",
            );
        }
    }

    #[test]
    fn simple_compress_expand_match_the_shoulder_goldens_and_are_equal_at_i_equals_o() {
        let compress = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Simple;
            parameters.dynamic_range = GamutMappingDynamicRange::Compress;
            parameters.max_input_luminance = 100.0;
            parameters.max_output_luminance = 200.0;
        });
        assert_rgb_close(
            compress.apply([0.5, 0.5, 0.5]),
            [0.25, 0.25, 0.25],
            2.0e-4,
            "simple compress grey",
        );
        assert_rgb_close(
            compress.apply([0.5, 0.2, 0.1]),
            [0.25, 0.1, 0.05],
            2.0e-4,
            "simple compress saturated",
        );

        let expand = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Simple;
            parameters.dynamic_range = GamutMappingDynamicRange::Expand;
            parameters.max_input_luminance = 100.0;
            parameters.max_output_luminance = 200.0;
        });
        assert_rgb_close(
            expand.apply([0.5, 0.5, 0.5]),
            [0.5, 0.5, 0.5],
            2.0e-4,
            "simple expand grey",
        );
        assert_rgb_close(
            expand.apply([1.0, 0.5, 0.25]),
            [1.0, 0.5, 0.25],
            2.0e-4,
            "simple expand saturated",
        );

        // `expand` with more input than output headroom follows min(x, 1)
        // rather than the shoulder, so low values scale up by I / O here.
        let expand_over = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Simple;
            parameters.dynamic_range = GamutMappingDynamicRange::Expand;
            parameters.max_input_luminance = 200.0;
            parameters.max_output_luminance = 100.0;
        });
        assert_rgb_close(
            expand_over.apply([0.2, 0.1, 0.05]),
            [0.4, 0.2, 0.1],
            2.0e-4,
            "simple expand with I > O",
        );

        // At I == O and Y <= 1 both directions are the bit-exact identity.
        for method in [
            GamutMappingToneMapping::Simple,
            GamutMappingToneMapping::LuminanceMapping,
            GamutMappingToneMapping::Davinci,
            GamutMappingToneMapping::SaturationPreserving,
        ] {
            for range in [
                GamutMappingDynamicRange::Compress,
                GamutMappingDynamicRange::Expand,
            ] {
                let grade = grade_with(|parameters| {
                    parameters.tone_mapping_method = method;
                    parameters.dynamic_range = range;
                });
                for rgb in [[0.5, 0.25, 0.1], [0.95, 0.95, 0.95], [0.6, 0.3, 0.0]] {
                    assert_rgb_bits(
                        grade.apply(rgb),
                        rgb,
                        &format!("{method:?}/{range:?} I=O in-range identity {rgb:?}"),
                    );
                }
            }
        }

        // `dynamic_range` is read only for `simple`.
        for method in [
            GamutMappingToneMapping::LuminanceMapping,
            GamutMappingToneMapping::Davinci,
            GamutMappingToneMapping::SaturationPreserving,
        ] {
            let compress = grade_with(|parameters| {
                parameters.tone_mapping_method = method;
                parameters.dynamic_range = GamutMappingDynamicRange::Compress;
                parameters.max_input_luminance = 1000.0;
                parameters.max_output_luminance = 100.0;
            });
            let expand = grade_with(|parameters| {
                parameters.tone_mapping_method = method;
                parameters.dynamic_range = GamutMappingDynamicRange::Expand;
                parameters.max_input_luminance = 1000.0;
                parameters.max_output_luminance = 100.0;
            });
            for rgb in [[1.0, 0.2, 0.05], [0.5, 0.5, 0.5], [0.001, 0.0005, 0.0005]] {
                assert_rgb_bits(
                    compress.apply(rgb),
                    expand.apply(rgb),
                    &format!("{method:?} ignores dynamic_range"),
                );
            }
        }
    }

    #[test]
    fn luminance_mapping_and_davinci_match_hdr_goldens_and_adaptation_knee() {
        let hdr = |method| {
            grade_with(|parameters| {
                parameters.tone_mapping_method = method;
                parameters.max_input_luminance = 1000.0;
                parameters.max_output_luminance = 100.0;
            })
        };
        let davinci = hdr(GamutMappingToneMapping::Davinci);
        let luminance = hdr(GamutMappingToneMapping::LuminanceMapping);
        let rgb = [1.0, 0.2, 0.05];
        let davinci_out = davinci.apply(rgb);
        let luminance_out = luminance.apply(rgb);
        assert_rgb_close(
            davinci_out,
            [2.233_493, 0.594_901, 0.287_664],
            2.0e-4,
            "HDR DaVinci golden",
        );
        assert_rgb_close(
            luminance_out,
            [2.563_905, 0.512_781, 0.128_195],
            2.0e-4,
            "HDR luminance mapping golden",
        );
        assert!(
            spread(davinci_out) < spread(luminance_out),
            "DaVinci fade must desaturate the highlight more than pure luminance mapping"
        );
        for rgb in [[0.5, 0.2, 0.05], [3.0, 2.0, 1.0]] {
            assert!(
                spread(davinci.apply(rgb)) <= spread(luminance.apply(rgb)),
                "DaVinci never adds chroma relative to luminance mapping"
            );
        }

        // Average input luminance raises the shoulder knee: more highlight
        // detail as the authored average increases. Default A=9, A=18, A=4.5.
        for (average, expected) in [(9.0, 0.942_607), (18.0, 0.988_377), (4.5, 0.705_577)] {
            let grade = grade_with(|parameters| {
                parameters.tone_mapping_method = GamutMappingToneMapping::Davinci;
                parameters.max_input_luminance = 1000.0;
                parameters.max_output_luminance = 100.0;
                parameters.average_input_luminance = average;
            });
            assert_rgb_close(
                grade.apply([0.5, 0.5, 0.5]),
                [expected; 3],
                2.0e-4,
                &format!("HDR DaVinci grey with A={average}"),
            );
        }
        assert!(
            davinci.apply([0.5, 0.5, 0.5])[0]
                < grade_with(|parameters| {
                    parameters.tone_mapping_method = GamutMappingToneMapping::Davinci;
                    parameters.max_input_luminance = 1000.0;
                    parameters.max_output_luminance = 100.0;
                    parameters.average_input_luminance = 18.0;
                })
                .apply([0.5, 0.5, 0.5])[0],
            "A=18 preserves more highlight detail than A=9"
        );

        // `luminance_mapping` and `simple` are the same pure shoulder; only
        // dynamic_range is unique to simple.
        let simple = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Simple;
            parameters.dynamic_range = GamutMappingDynamicRange::Compress;
            parameters.max_input_luminance = 1000.0;
            parameters.max_output_luminance = 100.0;
        });
        for rgb in [[1.0, 0.2, 0.05], [0.5, 0.5, 0.5], [0.001, 0.0005, 0.0005]] {
            assert_rgb_bits(
                simple.apply(rgb),
                luminance.apply(rgb),
                "simple compress == luminance mapping",
            );
        }

        // Average input luminance is inert unless a shoulder method is active
        // with x_max > 1 (and is inert for simple+expand / none / clip).
        for (method, range) in [
            (
                GamutMappingToneMapping::Simple,
                GamutMappingDynamicRange::Compress,
            ),
            (
                GamutMappingToneMapping::Simple,
                GamutMappingDynamicRange::Expand,
            ),
            (
                GamutMappingToneMapping::LuminanceMapping,
                GamutMappingDynamicRange::Compress,
            ),
            (
                GamutMappingToneMapping::Davinci,
                GamutMappingDynamicRange::Compress,
            ),
            (
                GamutMappingToneMapping::SaturationPreserving,
                GamutMappingDynamicRange::Compress,
            ),
        ] {
            let build = |average| {
                grade_with(|parameters| {
                    parameters.tone_mapping_method = method;
                    parameters.dynamic_range = range;
                    parameters.max_input_luminance = 100.0;
                    parameters.max_output_luminance = 100.0;
                    parameters.average_input_luminance = average;
                })
            };
            for rgb in [[0.5, 0.25, 0.1], [3.0, 2.0, 1.0], [2.0, 2.0, 0.5]] {
                assert_rgb_bits(
                    build(9.0).apply(rgb),
                    build(100.0).apply(rgb),
                    "average inert at I == O",
                );
            }
        }
        let expand_low = {
            let mut parameters = params();
            parameters.tone_mapping_method = GamutMappingToneMapping::Simple;
            parameters.dynamic_range = GamutMappingDynamicRange::Expand;
            parameters.max_input_luminance = 200.0;
            parameters.max_output_luminance = 100.0;
            parameters.average_input_luminance = 9.0;
            grade_in(parameters, WS)
        };
        let expand_high = {
            let mut parameters = *expand_low.parameters();
            parameters.average_input_luminance = 100.0;
            grade_in(parameters, WS)
        };
        assert_rgb_bits(
            expand_low.apply([0.2, 0.1, 0.05]),
            expand_high.apply([0.2, 0.1, 0.05]),
            "average inert for simple+expand",
        );

        // I < O bound for the shoulder methods: x_max <= 1 scales directly by
        // I / O without a knee (grey 0.8 -> 0.08 at 100 -> 1000 nits).
        let low_input = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Simple;
            parameters.max_input_luminance = 100.0;
            parameters.max_output_luminance = 1000.0;
        });
        assert_rgb_close(
            low_input.apply([0.8, 0.8, 0.8]),
            [0.08, 0.08, 0.08],
            2.0e-4,
            "simple compress with I < O",
        );
    }

    #[test]
    fn davinci_shadow_fade_and_saturation_preserving_rolloff_are_mode_scoped() {
        let hdr = |method| {
            grade_with(|parameters| {
                parameters.tone_mapping_method = method;
                parameters.max_input_luminance = 1000.0;
                parameters.max_output_luminance = 100.0;
            })
        };
        let davinci = hdr(GamutMappingToneMapping::Davinci);
        let luminance = hdr(GamutMappingToneMapping::LuminanceMapping);
        // A very dark saturated sample sits inside the shadow fade: DaVinci
        // fades chroma toward neutral while pure luminance mapping does not.
        let dark_saturated = [0.004, 0.0005, 0.0005];
        let davinci_dark = davinci.apply(dark_saturated);
        let luminance_dark = luminance.apply(dark_saturated);
        assert_rgb_close(
            luminance_dark,
            [0.04, 0.005, 0.005],
            1.0e-6,
            "luminance pure scale",
        );
        assert!(
            spread(davinci_dark) < spread(luminance_dark),
            "DaVinci shadow fade reduces chroma"
        );
        assert!(davinci_dark.iter().all(|value| value.is_finite()));
        // The fade is zero at x >= 0.02 (and below the highlight ramp): a
        // mid-bright sample equals pure luminance mapping bit-for-bit.
        let mid = [0.18, 0.08, 0.02];
        assert_rgb_bits(
            davinci.apply(mid),
            luminance.apply(mid),
            "DaVinci fade zero in mid-tones",
        );

        let saturation_preserving = |start: f32, limit: f32| {
            grade_with(|parameters| {
                parameters.tone_mapping_method = GamutMappingToneMapping::SaturationPreserving;
                parameters.max_input_luminance = 1000.0;
                parameters.max_output_luminance = 1000.0;
                parameters.saturation_rolloff_start = start;
                parameters.saturation_rolloff_limit = limit;
            })
        };
        let rgb = [0.5, 0.2, 0.05];
        assert_rgb_close(
            saturation_preserving(100.0, 1000.0).apply(rgb),
            [0.481_020, 0.204_068, 0.065_592],
            2.0e-4,
            "saturation-preserving golden",
        );
        let raised_start = saturation_preserving(200.0, 1000.0).apply(rgb);
        let raised_limit = saturation_preserving(100.0, 2000.0).apply(rgb);
        assert_rgb_close(
            raised_start,
            [0.496_896, 0.200_665, 0.052_550],
            2.0e-4,
            "rolloff start raises the desaturation onset",
        );
        assert_rgb_close(
            raised_limit,
            [0.495_455, 0.200_974, 0.053_734],
            2.0e-4,
            "rolloff limit widens the desaturation ramp",
        );
        assert!(
            spread(raised_start) > spread(saturation_preserving(100.0, 1000.0).apply(rgb)),
            "raising the rolloff start preserves more chroma at the same luminance"
        );
        assert!(
            spread(raised_limit) > spread(saturation_preserving(100.0, 1000.0).apply(rgb)),
            "raising the rolloff limit preserves more chroma at the same luminance"
        );

        // limit <= start uses the step form: below start no fade; at/above
        // start the sample becomes fully neutral at mapped luminance.
        let step_above = saturation_preserving(2000.0, 100.0);
        let step_reached = saturation_preserving(1000.0, 100.0);
        assert_rgb_close(
            step_above.apply([4.0, 2.0, 1.0]),
            [1.699_958, 0.849_979, 0.424_989],
            2.0e-4,
            "rolloff limit <= start, output luminance below start",
        );
        assert_rgb_close(
            step_reached.apply([4.0, 2.0, 1.0]),
            [1.0, 1.0, 1.0],
            2.0e-4,
            "rolloff limit <= start, output luminance reaches start",
        );

        // Rolloff start/limit are read only by `saturation_preserving`.
        for (method, input) in [
            (GamutMappingToneMapping::LuminanceMapping, [1.0, 0.2, 0.05]),
            (GamutMappingToneMapping::Davinci, [1.0, 0.2, 0.05]),
            (GamutMappingToneMapping::Simple, [1.0, 0.2, 0.05]),
        ] {
            let build = |start: f32, limit: f32| {
                grade_with(|parameters| {
                    parameters.tone_mapping_method = method;
                    parameters.max_input_luminance = 1000.0;
                    parameters.max_output_luminance = 100.0;
                    parameters.saturation_rolloff_start = start;
                    parameters.saturation_rolloff_limit = limit;
                })
            };
            assert_rgb_bits(
                build(100.0, 10_000.0).apply(input),
                build(5000.0, 5000.0).apply(input),
                &format!("{method:?} ignores saturation rolloff"),
            );
        }
    }

    #[test]
    fn shoulder_skips_nonpositive_luminance_and_clamps_hdr_channels() {
        // Y <= 0 skips tone work entirely; the decoded channels pass through
        // the rest of the pipeline. Contrast with `clip`, which clamps per
        // channel regardless of luminance.
        let davinci = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Davinci;
        });
        let negative = [-0.2, -0.1, -0.05];
        assert_rgb_bits(
            davinci.apply(negative),
            negative,
            "Y <= 0 skips DaVinci tone work",
        );
        let negative_mixed = [0.5, -0.3, 0.1];
        assert!(luminance(negative_mixed, [0.2126, 0.7152, 0.0722]) < 0.0);
        assert_rgb_bits(
            davinci.apply(negative_mixed),
            negative_mixed,
            "negative luminance skips shoulder/desaturation",
        );
        assert_rgb_bits(
            davinci.apply([0.0, 0.0, 0.0]),
            [0.0, 0.0, 0.0],
            "Y == 0 skips",
        );
        let clip = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Clip;
        });
        assert_rgb_close(
            clip.apply(negative_mixed),
            [0.5, 0.0, 0.1],
            1.0e-6,
            "clip does not use Y",
        );

        // Shoulder bounds with I > O: values beyond x_max saturate to 1; a grey
        // at 1000 -> 100 reaches the shoulder and compresses as documented.
        let hdr = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Davinci;
            parameters.max_input_luminance = 1000.0;
            parameters.max_output_luminance = 100.0;
        });
        assert_rgb_close(
            hdr.apply([10.0, 10.0, 10.0]),
            [1.0, 1.0, 1.0],
            2.0e-4,
            "above x_max",
        );
        assert_rgb_close(
            hdr.apply([0.5, 0.5, 0.5]),
            [0.942_607; 3],
            2.0e-4,
            "inside shoulder",
        );
        assert_rgb_close(
            hdr.apply([0.001, 0.001, 0.001]),
            [0.01; 3],
            2.0e-4,
            "below knee linear",
        );
        assert!(hdr.apply([1.0e30, 1.0e30, 1.0e30]).iter().all(|value| value.is_finite()));
    }

    #[test]
    fn gamut_none_keeps_extended_values_and_clip_clamps_each_channel() {
        let hdr = |method| {
            grade_with(|parameters| {
                parameters.tone_mapping_method = GamutMappingToneMapping::Davinci;
                parameters.max_input_luminance = 1000.0;
                parameters.max_output_luminance = 100.0;
                parameters.gamut_mapping_method = method;
            })
        };
        let rgb = [1.0, 0.2, 0.05];
        let extended = hdr(GamutMappingMethod::None).apply(rgb);
        assert!(
            extended[0] > 1.0,
            "gamut none leaves the extended red channel untouched"
        );
        assert_rgb_close(
            extended,
            [2.233_493, 0.594_901, 0.287_664],
            2.0e-4,
            "HDR none golden",
        );
        let clipped = hdr(GamutMappingMethod::Clip).apply(rgb);
        assert_rgb_close(
            clipped,
            [1.0, 0.594_901, 0.287_664],
            2.0e-4,
            "HDR clip golden",
        );
        assert!(clipped.iter().all(|value| (0.0..=1.0).contains(value)));

        // Direct `clip` on extended and negative channels (tone none, gamma
        // linear) clamps per channel without a luminance round trip.
        let direct_clip = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::None;
            parameters.gamut_mapping_method = GamutMappingMethod::Clip;
        });
        assert_rgb_close(
            direct_clip.apply([1.5, -0.2, 0.5]),
            [1.0, 0.0, 0.5],
            1.0e-6,
            "direct clip extended",
        );
        assert_rgb_bits(
            direct_clip.apply([0.4, 0.6, 0.8]),
            [0.4, 0.6, 0.8],
            "direct clip in-range bits",
        );
        for rgb in [
            [2.0, -0.5, 0.5],
            [1.5, 1.5, 1.5],
            [-1.0, 0.2, 0.4],
            [0.0, 0.0, 0.0],
        ] {
            let out = direct_clip.apply(rgb);
            assert!(
                out.iter().all(|value| (0.0..=1.0).contains(value)),
                "{rgb:?} -> {out:?}"
            );
        }

        // Saturation knee/max are inert unless the gamut method is
        // saturation_compression. (tone clip makes the grade active.)
        for method in [GamutMappingMethod::None, GamutMappingMethod::Clip] {
            let build = |knee: f32, maximum: f32| {
                grade_with(|parameters| {
                    parameters.tone_mapping_method = GamutMappingToneMapping::Clip;
                    parameters.max_input_luminance = 200.0;
                    parameters.max_output_luminance = 100.0;
                    parameters.gamut_mapping_method = method;
                    parameters.saturation_knee = knee;
                    parameters.saturation_max = maximum;
                })
            };
            for rgb in [[0.4, 0.6, 0.8], [1.5, 0.2, 0.1], [0.8, 0.2, 0.0]] {
                assert_rgb_bits(
                    build(0.9, 1.0).apply(rgb),
                    build(0.2, 0.3).apply(rgb),
                    &format!("{method:?} ignores saturation knee/max"),
                );
            }
        }
    }

    #[test]
    fn saturation_compression_preserves_hue_and_value_and_respects_knee_and_max() {
        let sat = |knee: f32, maximum: f32| {
            grade_with(|parameters| {
                parameters.tone_mapping_method = GamutMappingToneMapping::None;
                parameters.gamut_mapping_method = GamutMappingMethod::SaturationCompression;
                parameters.saturation_knee = knee;
                parameters.saturation_max = maximum;
            })
        };
        let lower = sat(0.9, 0.5);
        assert_rgb_close(
            lower.apply([1.0, 0.0, 0.0]),
            [1.0, 0.5, 0.5],
            2.0e-4,
            "S=1 -> smax=0.5",
        );
        assert_rgb_bits(
            lower.apply([0.8, 0.2, 0.1]),
            [0.8, 0.2, 0.1],
            "S <= knee is unchanged",
        );
        assert_rgb_bits(
            lower.apply([0.5, 0.5, 0.5]),
            [0.5, 0.5, 0.5],
            "grey unchanged",
        );
        assert_rgb_bits(
            lower.apply([0.0, 0.0, 0.0]),
            [0.0, 0.0, 0.0],
            "black unchanged",
        );
        assert_rgb_close(
            lower.apply([0.8, 0.2, 0.0]),
            [0.8, 0.5, 0.4],
            2.0e-4,
            "hue and V preserved",
        );
        // V is preserved exactly and the max channel stays at V for [1,0,0].
        let primary = lower.apply([1.0, 0.0, 0.0]);
        assert_eq!(primary[0], 1.0);
        assert_eq!(primary[1], primary[2]);
        // The min channel maps to min' = V - V * S'.
        assert_rgb_close(
            lower.apply([0.9, 0.3, 0.05]),
            [0.9, 0.441_176, 0.25],
            2.0e-4,
            "min' formula",
        );

        // Lower saturation_max desaturates further; a higher knee waits longer.
        assert_rgb_close(
            sat(0.5, 0.5).apply([1.0, 0.0, 0.0]),
            [1.0, 0.5, 0.5],
            2.0e-4,
            "knee 0.5, max 0.5",
        );
        assert_rgb_close(
            sat(0.5, 0.25).apply([1.0, 0.0, 0.0]),
            [1.0, 0.75, 0.75],
            2.0e-4,
            "smax 0.25",
        );
        assert_rgb_close(
            sat(0.8, 0.2).apply([1.0, 0.0, 0.0]),
            [1.0, 0.8, 0.8],
            2.0e-4,
            "smax < knee",
        );
        assert!(
            spread(sat(0.5, 0.25).apply([1.0, 0.0, 0.0]))
                < spread(sat(0.5, 0.5).apply([1.0, 0.0, 0.0]))
        );
        assert_rgb_bits(
            sat(0.5, 1.0).apply([1.0, 0.0, 0.0]),
            [1.0, 0.0, 0.0],
            "smax 1 at knee 0.5",
        );

        // Default knee=0.9 and saturation_max=1 is a clamp-only identity for
        // in-range colours (bit-identical, including high-saturation inputs).
        let default_sat = sat(0.9, 1.0);
        for rgb in [
            [1.0, 0.0, 0.0],
            [0.8, 0.1, 0.05],
            [0.9, 0.2, 0.1],
            [0.7, 0.4, 0.2],
            [0.6, 0.3, 0.0],
        ] {
            assert_rgb_bits(
                default_sat.apply(rgb),
                rgb,
                "default saturation map is clamp-only",
            );
        }
        // knee == 1 disables the map even with saturation_max < 1.
        let knee_one = sat(1.0, 0.2);
        for rgb in [[1.0, 0.0, 0.0], [0.8, 0.1, 0.05]] {
            assert_rgb_bits(knee_one.apply(rgb), rgb, "knee 1 is unchanged");
        }

        // The HSV remap clamps first, so extended/negative samples are reduced
        // to the cube before V/m/S are derived.
        assert_rgb_close(
            lower.apply([2.0, -0.5, 0.5]),
            [1.0, 0.5, 0.75],
            2.0e-4,
            "pre-clamp before saturation compression",
        );
        for method in [
            GamutMappingMethod::Clip,
            GamutMappingMethod::SaturationCompression,
        ] {
            let grade = grade_with(|parameters| {
                parameters.tone_mapping_method = GamutMappingToneMapping::None;
                parameters.gamut_mapping_method = method;
                parameters.saturation_knee = 0.9;
                parameters.saturation_max = 0.5;
            });
            for rgb in [
                [2.0, -0.5, 0.5],
                [-1.0, 0.2, 0.4],
                [1.5, 1.5, 1.5],
                [0.2, 0.9, -3.0],
            ] {
                let out = grade.apply(rgb);
                assert!(
                    out.iter().all(|value| (0.0..=1.0).contains(value)),
                    "{method:?} {rgb:?} -> {out:?} must stay in the cube"
                );
            }
        }

        // Saturation rolloff start/limit are inert in saturation_compression.
        let rolloff_changed = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::None;
            parameters.gamut_mapping_method = GamutMappingMethod::SaturationCompression;
            parameters.saturation_knee = 0.5;
            parameters.saturation_max = 0.25;
            parameters.saturation_rolloff_start = 5000.0;
            parameters.saturation_rolloff_limit = 5000.0;
        });
        for rgb in [[1.0, 0.0, 0.0], [0.8, 0.2, 0.0], [2.0, -0.5, 0.5]] {
            assert_rgb_bits(
                rolloff_changed.apply(rgb),
                sat(0.5, 0.25).apply(rgb),
                "saturation compression ignores rolloff start/limit",
            );
        }
    }

    #[test]
    fn ootf_goldens_cancel_mask_and_follow_tone_and_gamut() {
        let fwd = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::None;
            parameters.apply_forward_ootf = 1.0;
        });
        let inv = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::None;
            parameters.apply_inverse_ootf = 1.0;
        });
        let rgb = [0.18, 0.36, 0.72];
        assert_rgb_close(
            fwd.apply(rgb),
            [0.145_720, 0.291_440, 0.582_880],
            2.0e-4,
            "OOTF forward Rec.709",
        );
        assert_rgb_close(
            inv.apply(rgb),
            [0.222_344, 0.444_688, 0.889_376],
            2.0e-4,
            "OOTF inverse Rec.709",
        );

        let mut rec2020 = params();
        rec2020.tone_mapping_method = GamutMappingToneMapping::None;
        rec2020.apply_forward_ootf = 1.0;
        let rec2020_grade = grade_in(rec2020, WorkingColorSpace::LinearRec2020);
        assert_rgb_close(
            rec2020_grade.apply(rgb),
            [0.144_557, 0.289_113, 0.578_226],
            2.0e-4,
            "OOTF forward Rec.2020",
        );
        assert_eq!(
            rec2020_grade.luminance_coefficients(),
            WorkingColorSpace::LinearRec2020.luminance_coefficients()
        );

        // Both flags on are reciprocal and cancel to the exact input bits.
        let mut both = params();
        both.tone_mapping_method = GamutMappingToneMapping::None;
        both.apply_forward_ootf = 1.0;
        both.apply_inverse_ootf = 1.0;
        let both_grade = grade_in(both, WS);
        assert_eq!(both_grade.effective_ootf(), GamutMappingOotf::None);
        assert!(both_grade.is_identity());
        for rgb in [rgb, [-0.2, -0.1, -0.05], [2.0, 0.5, 0.1]] {
            assert_rgb_bits(both_grade.apply(rgb), rgb, "both OOTF flags cancel");
        }
        let mut off = params();
        off.tone_mapping_method = GamutMappingToneMapping::None;
        let off_grade = grade_in(off, WS);
        assert!(off_grade.is_identity());
        for rgb in [rgb, [-0.2, -0.1, -0.05], [2.0, 0.5, 0.1]] {
            assert_rgb_bits(off_grade.apply(rgb), rgb, "both OOTF flags off");
            assert_rgb_bits(
                both_grade.apply(rgb),
                off_grade.apply(rgb),
                "both on == both off pixels",
            );
        }

        // advanced=0 masks a single flag: tone still applies, OOTF does not.
        let masked = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Clip;
            parameters.max_input_luminance = 200.0;
            parameters.max_output_luminance = 100.0;
            parameters.advanced = 0.0;
            parameters.apply_forward_ootf = 1.0;
        });
        assert_eq!(masked.effective_ootf(), GamutMappingOotf::None);
        assert_rgb_close(
            masked.apply([0.4, 0.6, 0.8]),
            [0.8, 1.0, 1.0],
            1.0e-6,
            "advanced=0 masks OOTF after tone",
        );

        // Y <= 0 skips the OOTF; neither direction changes the sample.
        for grade in [fwd, inv] {
            for rgb in [[-0.2, -0.1, -0.05], [0.5, -0.3, 0.1], [0.0, 0.0, 0.0]] {
                assert_rgb_bits(grade.apply(rgb), rgb, "OOTF skips non-positive luminance");
            }
        }

        // OOTF runs after tone mapping (clip 200 -> 100 first, then Y^0.2).
        let tone_then_ootf = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Clip;
            parameters.max_input_luminance = 200.0;
            parameters.max_output_luminance = 100.0;
            parameters.apply_forward_ootf = 1.0;
        });
        assert_rgb_close(
            tone_then_ootf.apply([0.4, 0.6, 0.8]),
            [0.793_078, 0.991_348, 0.991_348],
            2.0e-4,
            "tone then OOTF golden",
        );
        // ...and after gamut mapping: clip [1.5,0.2,0.1] to [1,0.2,0.1], then OOTF.
        let gamut_then_ootf = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::None;
            parameters.gamut_mapping_method = GamutMappingMethod::Clip;
            parameters.apply_forward_ootf = 1.0;
        });
        assert_rgb_close(
            gamut_then_ootf.apply([1.5, 0.2, 0.1]),
            [0.816_484, 0.163_297, 0.081_648],
            2.0e-4,
            "gamut then OOTF golden",
        );
        assert!(gamut_then_ootf.apply([1.5, 0.2, 0.1]).iter().all(|value| value.is_finite()));
    }

    #[test]
    fn frame_helper_honours_alpha_coverage_nonfinite_rgb_and_dimension_checks() {
        let grade = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Clip;
            parameters.max_input_luminance = 200.0;
            parameters.max_output_luminance = 100.0;
        });
        let source = vec![
            [0.4, 0.6, 0.8, 1.0],
            [1.5, -0.2, 0.5, 0.5],
            [0.4, 0.6, 0.8, 0.0],
            [0.4, 0.6, 0.8, -0.25],
            [0.4, 0.6, 0.8, f32::NAN],
            [f32::NAN, 0.2, 0.3, 1.0],
            [0.2, f32::INFINITY, 0.3, 1.0],
            [0.2, 0.3, f32::NEG_INFINITY, 1.0],
            [0.4, 0.6, 0.8, 0.000_001],
        ];
        let mut frame = source.clone();
        assert!(gamut_mapping_frame_f32(&mut frame, source.len(), 1, &grade));
        for (index, (input, output)) in source.iter().zip(frame.iter()).enumerate() {
            assert_eq!(
                output[3].to_bits(),
                input[3].to_bits(),
                "alpha at pixel {index} must be bit-preserved"
            );
            let eligible =
                input[3].clamp(0.0, 1.0) > 0.0 && input[..3].iter().all(|value| value.is_finite());
            if eligible {
                assert_rgb_bits(
                    [output[0], output[1], output[2]],
                    grade.apply([input[0], input[1], input[2]]),
                    &format!("eligible pixel {index}"),
                );
            } else {
                for channel in 0..4 {
                    assert_eq!(
                        output[channel].to_bits(),
                        input[channel].to_bits(),
                        "ineligible pixel {index} channel {channel} must stay bit-identical"
                    );
                }
            }
        }
        assert_eq!(frame[0], [0.8, 1.0, 1.0, 1.0]);
        assert_eq!(frame[8], [0.8, 1.0, 1.0, 0.000_001]);

        // Zero dimensions, an overflowing product and a length mismatch all
        // return false without writing anything.
        let mut untouched = source.clone();
        assert!(!gamut_mapping_frame_f32(&mut untouched, 0, 1, &grade));
        assert!(!gamut_mapping_frame_f32(&mut untouched, 1, 0, &grade));
        assert!(!gamut_mapping_frame_f32(
            &mut untouched,
            usize::MAX,
            2,
            &grade
        ));
        assert!(!gamut_mapping_frame_f32(&mut untouched, 2, 1, &grade));
        assert!(!gamut_mapping_frame_f32(
            &mut untouched,
            source.len(),
            2,
            &grade
        ));
        assert_frame_bits(&untouched, &source, "rejected calls must not write");

        // Determinism: two runs produce identical bits.
        let mut first = source.clone();
        let mut second = source.clone();
        assert!(gamut_mapping_frame_f32(&mut first, source.len(), 1, &grade));
        assert!(gamut_mapping_frame_f32(
            &mut second,
            source.len(),
            1,
            &grade
        ));
        assert_frame_bits(&first, &second, "repeat runs are deterministic");

        // The identity writes nothing yet reports valid dimensions.
        let identity = grade_in(identity_params(), WS);
        let mut copy = source.clone();
        assert!(gamut_mapping_frame_f32(
            &mut copy,
            source.len(),
            1,
            &identity
        ));
        assert_frame_bits(&copy, &source, "identity frame helper writes nothing");
    }

    #[test]
    fn controlled_point_dispatch_uses_4096_pixel_checkpoints_and_matches_frame_helper() {
        let grade = grade_with(|parameters| {
            parameters.tone_mapping_method = GamutMappingToneMapping::Clip;
            parameters.max_input_luminance = 200.0;
            parameters.max_output_luminance = 100.0;
        });
        let op = EffectRenderOp::GamutMapping { grade };
        let large = vec![[0.4_f32, 0.6, 0.8, 1.0]; 5_000];
        let mut chunked = large.clone();
        let mut checkpoint_calls = 0usize;
        let result = crate::adjustment::apply_render_op_f32_controlled(
            &mut chunked,
            100,
            50,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &op,
            0,
            &mut || {
                checkpoint_calls += 1;
                if checkpoint_calls >= 2 {
                    Err("cancel")
                } else {
                    Ok(())
                }
            },
        );
        assert!(
            result.is_err(),
            "the second checkpoint cancels the chunked run"
        );
        assert_eq!(
            checkpoint_calls, 2,
            "5,000 pixels split into two 4,096-pixel checkpoints"
        );

        let mut controlled = large.clone();
        let mut never_cancel = || Ok::<(), &'static str>(());
        assert!(crate::adjustment::apply_render_op_f32_controlled(
            &mut controlled,
            100,
            50,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &op,
            0,
            &mut never_cancel,
        )
        .expect("controlled full run"));
        let mut frame = large.clone();
        assert!(gamut_mapping_frame_f32(&mut frame, 100, 50, &grade));
        assert_eq!(
            controlled, frame,
            "controlled op equals the frame helper bitwise"
        );
    }

    #[test]
    fn hash_payload_is_tag_201_plus_schema_order_and_working_space() {
        let base_parameters = GamutMappingParameters {
            gamma: GamutMappingGamma::Srgb,
            tone_mapping_method: GamutMappingToneMapping::Davinci,
            max_input_luminance: 1000.0,
            max_output_luminance: 200.0,
            average_input_luminance: 18.0,
            dynamic_range: GamutMappingDynamicRange::Expand,
            saturation_rolloff_start: 200.0,
            saturation_rolloff_limit: 2000.0,
            gamut_mapping_method: GamutMappingMethod::SaturationCompression,
            saturation_knee: 0.8,
            saturation_max: 0.6,
            advanced: 1.0,
            apply_forward_ootf: 1.0,
            apply_inverse_ootf: 0.0,
        };
        let base = grade_in(base_parameters, WS);
        assert!(!base.is_identity());
        let grade_bytes = grade_hash_bytes(&base);
        assert_eq!(
            grade_bytes,
            expected_grade_payload(base.parameters(), WS),
            "four enum tags + ten f32 bit patterns in schema order + working space"
        );
        assert_eq!(
            grade_bytes.len(),
            52,
            "4 enum bytes + 40 float bytes + 8 working-space bytes"
        );
        let base_op_bytes = op_hash_bytes(base);
        assert_eq!(base_op_bytes.len(), 53, "tag byte plus the grade payload");
        assert_eq!(
            base_op_bytes[0], 201,
            "CMT-07 takes hash tag 201 after COL-14's 200"
        );
        assert_eq!(&base_op_bytes[1..], grade_bytes.as_slice());

        // Every one of the fourteen stored controls changes the op bytes,
        // including controls that are inert for some other selected modes.
        let mut variants: Vec<(&str, GamutMappingParameters)> = Vec::new();
        for (name, mutate) in [
            (
                "gamma",
                (|p: &mut GamutMappingParameters| p.gamma = GamutMappingGamma::Linear)
                    as fn(&mut GamutMappingParameters),
            ),
            ("tone_mapping_method", |p| {
                p.tone_mapping_method = GamutMappingToneMapping::Clip
            }),
            ("max_input_luminance", |p| p.max_input_luminance = 200.0),
            ("max_output_luminance", |p| p.max_output_luminance = 100.0),
            ("average_input_luminance", |p| {
                p.average_input_luminance = 9.0
            }),
            ("dynamic_range", |p| {
                p.dynamic_range = GamutMappingDynamicRange::Compress
            }),
            ("saturation_rolloff_start", |p| {
                p.saturation_rolloff_start = 100.0
            }),
            ("saturation_rolloff_limit", |p| {
                p.saturation_rolloff_limit = 1000.0
            }),
            ("gamut_mapping_method", |p| {
                p.gamut_mapping_method = GamutMappingMethod::Clip
            }),
            ("saturation_knee", |p| p.saturation_knee = 0.9),
            ("saturation_max", |p| p.saturation_max = 1.0),
            ("advanced", |p| p.advanced = 0.0),
            ("apply_forward_ootf", |p| p.apply_forward_ootf = 0.0),
            ("apply_inverse_ootf", |p| p.apply_inverse_ootf = 1.0),
        ] {
            let mut changed = base_parameters;
            mutate(&mut changed);
            variants.push((name, changed));
        }
        assert_eq!(variants.len(), 14, "one variant per stored control");
        for (name, changed) in variants {
            let changed_grade = grade_in(changed, WS);
            assert_ne!(changed_grade, base, "{name} changes the grade");
            assert_ne!(
                op_hash_bytes(changed_grade),
                base_op_bytes,
                "{name} must change the op hash payload"
            );
        }

        // Working-space identity is hashed; derived luminance coefficients
        // follow from it and are therefore never hashed separately.
        for working in [
            WorkingColorSpace::LinearRec2020,
            WorkingColorSpace::LinearP3D65,
            WorkingColorSpace::AcesCg,
        ] {
            let changed_grade = grade_in(base_parameters, working);
            assert_eq!(changed_grade.resolved_gamma(), base.resolved_gamma());
            assert_eq!(changed_grade.effective_ootf(), base.effective_ootf());
            assert_eq!(
                changed_grade.luminance_coefficients(),
                working.luminance_coefficients()
            );
            assert_eq!(
                grade_hash_bytes(&changed_grade),
                expected_grade_payload(&base_parameters, working)
            );
            assert_ne!(
                grade_hash_bytes(&changed_grade),
                grade_bytes,
                "{working:?} changes the hash"
            );
            assert_ne!(op_hash_bytes(changed_grade), base_op_bytes);
        }

        // Raw OOTF flags are hashed even when advanced=0 masks them and pixels
        // are identical; both-on flags are also distinguished from both-off.
        let off = GamutMappingParameters {
            advanced: 0.0,
            apply_forward_ootf: 0.0,
            apply_inverse_ootf: 0.0,
            ..base_parameters
        };
        let masked = GamutMappingParameters {
            advanced: 0.0,
            apply_forward_ootf: 1.0,
            apply_inverse_ootf: 0.0,
            ..base_parameters
        };
        let off_grade = grade_in(off, WS);
        let masked_grade = grade_in(masked, WS);
        assert_eq!(off_grade.effective_ootf(), GamutMappingOotf::None);
        assert_eq!(masked_grade.effective_ootf(), GamutMappingOotf::None);
        for rgb in [[0.18, 0.36, 0.72], [1.0, 0.2, 0.05]] {
            assert_rgb_bits(
                off_grade.apply(rgb),
                masked_grade.apply(rgb),
                "masked flags are pixel-equivalent",
            );
        }
        assert_ne!(
            grade_hash_bytes(&off_grade),
            grade_hash_bytes(&masked_grade)
        );
        let both_on = GamutMappingParameters {
            advanced: 1.0,
            apply_forward_ootf: 1.0,
            apply_inverse_ootf: 1.0,
            ..base_parameters
        };
        let both_on_grade = grade_in(both_on, WS);
        assert_eq!(both_on_grade.effective_ootf(), GamutMappingOotf::None);
        assert_ne!(
            grade_hash_bytes(&both_on_grade),
            grade_hash_bytes(&off_grade)
        );

        // The default hash is stable and repeated calls agree.
        assert_eq!(
            grade_hash_bytes(&GamutMappingGrade::default()),
            grade_hash_bytes(&GamutMappingGrade::default())
        );
    }
}
