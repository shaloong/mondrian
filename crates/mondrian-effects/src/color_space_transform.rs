//! Colour space transform: decode an input transfer function, rotate the
//! primaries, optionally tone and gamut map, then encode the output transfer
//! function.
//!
//! The effect is pixel local and deterministic: every pixel runs the same
//! composed 3x3 matrix, so it lowers to the fused point pass and keeps its CPU
//! kernel as the reference implementation.

use mondrian_core::RgbChromaticities;
use thiserror::Error;

/// Primaries the frame is interpreted in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorSpaceTransformSpace {
    /// Rec.709 primaries with the D65 white.
    Rec709,
    /// sRGB primaries with the D65 white.
    Srgb,
    /// Display P3 primaries with the D65 white.
    P3D65,
    /// Display P3 primaries with the DCI white.
    P3Dci,
    /// Rec.2020 primaries with the D65 white.
    Rec2020,
    /// ACES AP1 primaries with the ACES white.
    AcesAp1,
    /// ACES AP0 primaries with the ACES white.
    AcesAp0,
}

impl ColorSpaceTransformSpace {
    /// The documented default primaries.
    pub const DEFAULT: Self = Self::Rec709;

    /// Every primaries set, in menu order.
    pub const ALL: [Self; 7] = [
        Self::Rec709,
        Self::Srgb,
        Self::P3D65,
        Self::P3Dci,
        Self::Rec2020,
        Self::AcesAp1,
        Self::AcesAp0,
    ];

    /// The menu key the schema stores.
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Rec709 => "rec709",
            Self::Srgb => "srgb",
            Self::P3D65 => "p3d65",
            Self::P3Dci => "p3dci",
            Self::Rec2020 => "rec2020",
            Self::AcesAp1 => "aces_ap1",
            Self::AcesAp0 => "aces_ap0",
        }
    }

    /// The compact tag the shader reads.
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Rec709 => 0,
            Self::Srgb => 1,
            Self::P3D65 => 2,
            Self::P3Dci => 3,
            Self::Rec2020 => 4,
            Self::AcesAp1 => 5,
            Self::AcesAp0 => 6,
        }
    }

    /// Resolves a menu key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|space| space.as_key() == key)
    }

    /// The white point of the primaries, as CIE 1931 x and y.
    pub const fn white(self) -> (f32, f32) {
        match self {
            Self::Rec709 | Self::Srgb | Self::P3D65 | Self::Rec2020 => (D65_X, D65_Y),
            Self::P3Dci => (DCI_X, DCI_Y),
            Self::AcesAp1 | Self::AcesAp0 => (ACES_X, ACES_Y),
        }
    }
}

/// Transfer function the frame is decoded from and encoded back into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorSpaceTransformGamma {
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
}

impl ColorSpaceTransformGamma {
    /// The documented default transfer function.
    pub const DEFAULT: Self = Self::Linear;

    /// Every separable SDR transfer, in menu order.
    pub const ALL: [Self; 6] = [
        Self::Linear,
        Self::Srgb,
        Self::Rec709,
        Self::Gamma22,
        Self::Gamma24,
        Self::Gamma26,
    ];

    /// The menu key the schema stores.
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Linear => "linear",
            Self::Srgb => "srgb",
            Self::Rec709 => "rec709",
            Self::Gamma22 => "gamma_2_2",
            Self::Gamma24 => "gamma_2_4",
            Self::Gamma26 => "gamma_2_6",
        }
    }

    /// The compact tag the shader reads.
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Linear => 0,
            Self::Srgb => 1,
            Self::Rec709 => 2,
            Self::Gamma22 => 3,
            Self::Gamma24 => 4,
            Self::Gamma26 => 5,
        }
    }

    /// Resolves a menu key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|gamma| gamma.as_key() == key)
    }
}

/// How the tone mapping curve rolls the highlights off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorSpaceTransformToneMapping {
    /// Leaves the values untouched.
    None,
    /// The Reinhard curve, `x / (1 + x)`.
    Reinhard,
    /// The Hable filmic curve, normalised so that one maps to one.
    Hable,
    /// The Narkowicz ACES approximation.
    Aces,
}

impl ColorSpaceTransformToneMapping {
    /// The documented default curve.
    pub const DEFAULT: Self = Self::None;

    /// Every curve, in menu order.
    pub const ALL: [Self; 4] = [Self::None, Self::Reinhard, Self::Hable, Self::Aces];

    /// The menu key the schema stores.
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Reinhard => "reinhard",
            Self::Hable => "hable",
            Self::Aces => "aces",
        }
    }

    /// The compact tag the shader reads.
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Reinhard => 1,
            Self::Hable => 2,
            Self::Aces => 3,
        }
    }

    /// Resolves a menu key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|method| method.as_key() == key)
    }
}

/// How out of gamut colours are brought back into the target primaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorSpaceTransformGamutMapping {
    /// Leaves the values untouched.
    None,
    /// Clamps every channel.
    Clip,
    /// Pulls saturated colours towards the grey axis.
    Desaturate,
}

impl ColorSpaceTransformGamutMapping {
    /// The documented default mapping.
    pub const DEFAULT: Self = Self::None;

    /// Every mapping, in menu order.
    pub const ALL: [Self; 3] = [Self::None, Self::Clip, Self::Desaturate];

    /// The menu key the schema stores.
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Clip => "clip",
            Self::Desaturate => "desaturate",
        }
    }

    /// The compact tag the shader reads.
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Clip => 1,
            Self::Desaturate => 2,
        }
    }

    /// Resolves a menu key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|method| method.as_key() == key)
    }
}

/// Documented default input primaries.
pub const COLOR_SPACE_TRANSFORM_DEFAULT_INPUT_COLOR_SPACE: ColorSpaceTransformSpace =
    ColorSpaceTransformSpace::DEFAULT;
/// Documented default input transfer function.
pub const COLOR_SPACE_TRANSFORM_DEFAULT_INPUT_GAMMA: ColorSpaceTransformGamma =
    ColorSpaceTransformGamma::DEFAULT;
/// Documented default output primaries.
pub const COLOR_SPACE_TRANSFORM_DEFAULT_OUTPUT_COLOR_SPACE: ColorSpaceTransformSpace =
    ColorSpaceTransformSpace::DEFAULT;
/// Documented default output transfer function.
pub const COLOR_SPACE_TRANSFORM_DEFAULT_OUTPUT_GAMMA: ColorSpaceTransformGamma =
    ColorSpaceTransformGamma::DEFAULT;
/// Documented default tone mapping curve.
pub const COLOR_SPACE_TRANSFORM_DEFAULT_TONE_MAPPING_METHOD: ColorSpaceTransformToneMapping =
    ColorSpaceTransformToneMapping::DEFAULT;
/// Documented default gamut mapping method.
pub const COLOR_SPACE_TRANSFORM_DEFAULT_GAMUT_MAPPING_METHOD: ColorSpaceTransformGamutMapping =
    ColorSpaceTransformGamutMapping::DEFAULT;
/// Documented default maximum input, in nits.
pub const COLOR_SPACE_TRANSFORM_DEFAULT_MAX_INPUT_NITS: f32 = 100.0;
/// Documented default maximum output, in nits.
pub const COLOR_SPACE_TRANSFORM_DEFAULT_MAX_OUTPUT_NITS: f32 = 100.0;
/// Documented default adaptation strength.
pub const COLOR_SPACE_TRANSFORM_DEFAULT_ADAPTATION: f32 = 9.0;
/// Documented default saturation rolloff start, in nits.
pub const COLOR_SPACE_TRANSFORM_DEFAULT_SATURATION_ROLLOFF_START: f32 = 100.0;
/// Documented default saturation rolloff limit, in nits.
pub const COLOR_SPACE_TRANSFORM_DEFAULT_SATURATION_ROLLOFF_LIMIT: f32 = 10000.0;
/// Documented default saturation knee.
pub const COLOR_SPACE_TRANSFORM_DEFAULT_SATURATION_KNEE: f32 = 0.9;
/// Documented default saturation maximum.
pub const COLOR_SPACE_TRANSFORM_DEFAULT_SATURATION_MAX: f32 = 1.0;

/// Smallest accepted maximum input, in nits.
pub const COLOR_SPACE_TRANSFORM_MIN_NITS: f32 = 1.0;
/// Largest accepted maximum input or output, in nits.
pub const COLOR_SPACE_TRANSFORM_MAX_NITS: f32 = 10000.0;
/// Smallest accepted adaptation strength.
pub const COLOR_SPACE_TRANSFORM_MIN_ADAPTATION: f32 = 0.0;
/// Largest accepted adaptation strength.
pub const COLOR_SPACE_TRANSFORM_MAX_ADAPTATION: f32 = 100.0;

const D65_X: f32 = 0.3127;
const D65_Y: f32 = 0.3290;
const DCI_X: f32 = 0.3140;
const DCI_Y: f32 = 0.3510;
const ACES_X: f32 = 0.321_68;
const ACES_Y: f32 = 0.337_67;
const REFERENCE_NITS: f32 = 100.0;
const DIFFUSE_WHITE_NITS: f32 = 203.0;
const IDENTITY_TOLERANCE: f32 = 1.0e-6;

pub(crate) type Matrix3 = [[f32; 3]; 3];

/// Default source xy coordinates, ordered like the core's RGB metadata.
pub const CUSTOM_INPUT_XY: [[f32; 2]; 4] = [
    [0.64, 0.33],
    [0.30, 0.60],
    [0.15, 0.06],
    [0.312_713, 0.329_016],
];

/// Allow virtual wide-gamut primaries, including those outside the locus.
pub(crate) const PRIMARY_RANGE: (f32, f32) = (-1., 2.);

/// Normalize the primary columns together so equal RGB yields the reference
/// white at Y=1. The declared coordinates bypass nearest-preset matching.
pub fn custom_rgb_to_xyz(
    rgb: RgbChromaticities,
) -> Result<[[f32; 3]; 3], ColorSpaceTransformError> {
    let [red, green, blue, [x, y]] = rgb.xy();
    let invalid = ColorSpaceTransformError { parameter: "custom_primaries" };
    let white_error = ColorSpaceTransformError { parameter: "custom_white" };
    let primaries = [red, green, blue];
    if primaries
        .into_iter()
        .flatten()
        .any(|v| !(PRIMARY_RANGE.0..=PRIMARY_RANGE.1).contains(&v))
    {
        return Err(invalid);
    }
    if !x.is_finite()
        || !y.is_finite()
        || x <= 0.
        || y <= 0.
        || x + y >= 1.
        || cone_white((x, y)).iter().any(|c| !c.is_finite() || *c <= IDENTITY_TOLERANCE)
    {
        return Err(white_error);
    }
    let white = [x / y, 1., (1. - x - y) / y];
    let columns = [
        primaries.map(|p| p[0]),
        primaries.map(|p| p[1]),
        primaries.map(|p| 1. - p[0] - p[1]),
    ];
    let scales = try_matrix3_inverse(columns)
        .ok_or(invalid)?
        .map(|row| row[0] * white[0] + row[1] * white[1] + row[2] * white[2]);
    if scales.iter().any(|v| !v.is_finite() || *v <= IDENTITY_TOLERANCE) {
        return Err(white_error);
    }
    let basis = columns.map(|row| std::array::from_fn(|i| row[i] * scales[i]));
    let inverse = try_matrix3_inverse(basis).ok_or(invalid)?;
    // A determinant alone does not catch badly conditioned primaries.
    let norm = |m: Matrix3| {
        m.map(|row| row.map(f32::abs).iter().sum::<f32>())
            .into_iter()
            .fold(0., f32::max)
    };
    if norm(basis) * norm(inverse) > 1_000. {
        return Err(invalid);
    }
    Ok(basis)
}

/// The source primaries before direction reversal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RgbPrimaries {
    /// A standard gamut with a fixed white.
    Preset(ColorSpaceTransformSpace),
    /// An authored primary triangle and reference white.
    Custom(RgbChromaticities),
}

impl From<ColorSpaceTransformSpace> for RgbPrimaries {
    fn from(space: ColorSpaceTransformSpace) -> Self {
        Self::Preset(space)
    }
}

impl RgbPrimaries {
    fn basis(self) -> Result<(Matrix3, (f32, f32)), ColorSpaceTransformError> {
        match self {
            Self::Preset(space) => Ok((space_rgb_to_xyz(space), space.white())),
            Self::Custom(rgb) => {
                let [x, y] = rgb.xy()[3];
                Ok((custom_rgb_to_xyz(rgb)?, (x, y)))
            }
        }
    }
}

/// Piecewise transfer with a linear toe extended to all negative values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PiecewiseTransfer {
    /// Power exponent in the decoding direction.
    pub gamma: f32,
    /// Linear slope in the encoding direction.
    pub slope: f32,
    /// Transition value in linear light.
    pub limit: f32,
}

impl Default for PiecewiseTransfer {
    fn default() -> Self {
        Self { gamma: 2.4, slope: 12.92, limit: 0.003_130_8 }
    }
}

impl PiecewiseTransfer {
    pub(crate) const GAMMA: (f32, f32) = (1., 6.);
    pub(crate) const SLOPE: (f32, f32) = (0.1, 64.);
    pub(crate) const LIMIT: (f32, f32) = (0., 0.25);

    fn controls(self) -> Result<[f32; 4], ColorSpaceTransformError> {
        let Self { gamma, slope, limit } = self;
        for (parameter, value, (min, max)) in [
            ("custom_gamma", gamma, Self::GAMMA),
            ("custom_slope", slope, Self::SLOPE),
            ("custom_limit", limit, Self::LIMIT),
        ] {
            if !(min..=max).contains(&value) {
                return Err(ColorSpaceTransformError { parameter });
            }
        }
        // Solve y = a x^(1/gamma) + 1 - a for continuity at the toe and
        // white. Keep enough encoded headroom for a stable f32 inverse.
        if slope * limit > 0.99 {
            return Err(ColorSpaceTransformError { parameter: "custom_limit" });
        }
        let a = (1. - f64::from(slope) * f64::from(limit))
            / (1. - f64::from(limit).powf(1. / f64::from(gamma)));
        Ok([gamma, slope, limit, a as f32])
    }
}

/// Standard RGB transfers. HLG requires the complete RGB sample, so it
/// cannot be a scalar gamma in `ColorSpaceTransformGamma`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RgbEncoding {
    /// Linear, SDR broadcast, or a signed power.
    Gamma(ColorSpaceTransformGamma),
    /// SMPTE ST 2084, normalized to 10,000 cd/m².
    St2084,
    /// Rec.2100 HLG with the 1,000 cd/m² reference display OOTF.
    Rec2100Hlg,
}

impl From<ColorSpaceTransformGamma> for RgbEncoding {
    fn from(value: ColorSpaceTransformGamma) -> Self {
        Self::Gamma(value)
    }
}

impl RgbEncoding {
    pub(crate) const MENU: [(&'static str, &'static str); 8] = [
        ("linear", "Linear"),
        ("srgb", "sRGB"),
        ("rec709", "Rec.709"),
        ("gamma_2_2", "Gamma 2.2"),
        ("gamma_2_4", "Gamma 2.4"),
        ("gamma_2_6", "Gamma 2.6"),
        ("st2084", "SMPTE ST 2084 (PQ)"),
        ("rec2100_hlg", "Rec.2100 HLG"),
    ];

    /// Resolve a preset from either authoring menu.
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "st2084" => Some(Self::St2084),
            "rec2100_hlg" => Some(Self::Rec2100Hlg),
            _ => ColorSpaceTransformGamma::from_key(key).map(Self::Gamma),
        }
    }

    fn resolve(self) -> crate::ResolvedGamutTransfer {
        match self {
            Self::Gamma(gamma) => crate::ResolvedGamutTransfer::Cmt02(gamma),
            Self::St2084 => crate::ResolvedGamutTransfer::St2084,
            Self::Rec2100Hlg => crate::ResolvedGamutTransfer::Rec2100Hlg,
        }
    }
}

/// The source transfer before direction reversal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RgbTransfer {
    /// A standard transfer function.
    Preset(RgbEncoding),
    /// An authored toe and power segment.
    Custom(PiecewiseTransfer),
}

impl From<ColorSpaceTransformGamma> for RgbTransfer {
    fn from(curve: ColorSpaceTransformGamma) -> Self {
        Self::Preset(curve.into())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PreparedTransfer {
    Preset(RgbEncoding),
    Piecewise([f32; 4]),
}

impl PreparedTransfer {
    fn tag(self) -> u8 {
        match self {
            Self::Preset(RgbEncoding::Gamma(curve)) => curve.as_u8(),
            Self::Piecewise(_) => 6,
            Self::Preset(RgbEncoding::St2084) => crate::GamutTransfer::St2084.as_u8(),
            Self::Preset(RgbEncoding::Rec2100Hlg) => crate::GamutTransfer::Rec2100Hlg.as_u8(),
        }
    }

    fn decode(self, rgb: [f32; 3]) -> [f32; 3] {
        match self {
            Self::Preset(curve) => curve.resolve().decode_rgb(rgb),
            Self::Piecewise([gamma, slope, limit, a]) => rgb.map(|x| {
                if x <= slope * limit {
                    x / slope
                } else {
                    ((x + (a - 1.)) / a).max(0.).powf(gamma)
                }
            }),
        }
    }

    fn encode(self, rgb: [f32; 3]) -> [f32; 3] {
        match self {
            Self::Preset(curve) => curve.resolve().encode_rgb(rgb),
            Self::Piecewise([gamma, slope, limit, a]) => rgb.map(|x| {
                if x <= limit {
                    x * slope
                } else {
                    a * x.powf(1. / gamma) - (a - 1.)
                }
            }),
        }
    }
}

/// Authoring parameters in forward direction. Swap reverses both complete
/// profiles including their peak overrides, but never inverts a tone curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorSpaceTransformParameters {
    /// Switches the whole transform on.
    pub color_space_transform: f32,
    /// Primaries the frame is read in.
    pub input_color_space: RgbPrimaries,
    /// Transfer function the frame is decoded from.
    pub input_gamma: RgbTransfer,
    /// Primaries the frame is written in.
    pub output_color_space: ColorSpaceTransformSpace,
    /// Transfer function the frame is encoded into.
    pub output_gamma: RgbEncoding,
    /// Swaps the input and output pairs.
    pub swap: f32,
    /// Switches tone mapping on.
    pub tone_mapping: f32,
    /// Curve tone mapping uses.
    pub tone_mapping_method: ColorSpaceTransformToneMapping,
    /// Uses the authored maximum input instead of the reference.
    pub use_custom_max_input: f32,
    /// Maximum input, in nits.
    pub max_input_nits: f32,
    /// Uses the authored maximum output instead of the reference.
    pub use_custom_max_output: f32,
    /// Maximum output, in nits.
    pub max_output_nits: f32,
    /// Tone adaptation strength. Nine is the nominal exposure.
    pub adaptation: f32,
    /// Saturation rolloff start, in nits.
    pub saturation_rolloff_start: f32,
    /// Saturation rolloff limit, in nits.
    pub saturation_rolloff_limit: f32,
    /// Switches gamut mapping on.
    pub gamut_mapping: f32,
    /// Method gamut mapping uses.
    pub gamut_mapping_method: ColorSpaceTransformGamutMapping,
    /// Saturation the desaturation starts at.
    pub saturation_knee: f32,
    /// Saturation the desaturation compresses down to.
    pub saturation_max: f32,
    /// Enables manual HDR, OOTF, white adaptation and gamut compression.
    pub advanced: f32,
    /// Uses the standard HDR conversions.
    pub use_hdr_standard_conversions: f32,
    /// Treats 203 nits as diffuse white.
    pub use_hdr_diffuse_white: f32,
    /// Applies the forward OOTF.
    pub apply_forward_ootf: f32,
    /// Applies the inverse OOTF.
    pub apply_inverse_ootf: f32,
    /// Adapts the white points between the two spaces.
    pub use_white_point_adaptation: f32,
}

impl Default for ColorSpaceTransformParameters {
    fn default() -> Self {
        Self {
            color_space_transform: 1.0,
            input_color_space: ColorSpaceTransformSpace::DEFAULT.into(),
            input_gamma: ColorSpaceTransformGamma::DEFAULT.into(),
            output_color_space: ColorSpaceTransformSpace::DEFAULT,
            output_gamma: ColorSpaceTransformGamma::DEFAULT.into(),
            swap: 0.0,
            tone_mapping: 1.0,
            tone_mapping_method: ColorSpaceTransformToneMapping::DEFAULT,
            use_custom_max_input: 0.0,
            max_input_nits: COLOR_SPACE_TRANSFORM_DEFAULT_MAX_INPUT_NITS,
            use_custom_max_output: 0.0,
            max_output_nits: COLOR_SPACE_TRANSFORM_DEFAULT_MAX_OUTPUT_NITS,
            adaptation: COLOR_SPACE_TRANSFORM_DEFAULT_ADAPTATION,
            saturation_rolloff_start: COLOR_SPACE_TRANSFORM_DEFAULT_SATURATION_ROLLOFF_START,
            saturation_rolloff_limit: COLOR_SPACE_TRANSFORM_DEFAULT_SATURATION_ROLLOFF_LIMIT,
            gamut_mapping: 1.0,
            gamut_mapping_method: ColorSpaceTransformGamutMapping::DEFAULT,
            saturation_knee: COLOR_SPACE_TRANSFORM_DEFAULT_SATURATION_KNEE,
            saturation_max: COLOR_SPACE_TRANSFORM_DEFAULT_SATURATION_MAX,
            advanced: 1.0,
            use_hdr_standard_conversions: 1.0,
            use_hdr_diffuse_white: 1.0,
            apply_forward_ootf: 0.0,
            apply_inverse_ootf: 0.0,
            use_white_point_adaptation: 1.0,
        }
    }
}

/// Rejects an authored value that lies outside its documented range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("color_space_transform.{parameter} must be finite and within its documented range")]
pub struct ColorSpaceTransformError {
    parameter: &'static str,
}

impl ColorSpaceTransformError {
    /// The parameter that failed validation.
    pub const fn parameter(&self) -> &'static str {
        self.parameter
    }
}

/// Constants resolved once per endpoint. The nominal encoding range is
/// separate from a creative override of the content peak.
#[derive(Debug, Clone, Copy)]
struct LightLevels {
    reference: f32,
    nominal: f32,
    peak: f32,
}

impl LightLevels {
    fn new(
        transfer: PreparedTransfer,
        p: &ColorSpaceTransformParameters,
        peak: Option<f32>,
    ) -> Self {
        let advanced = p.advanced >= 0.5;
        let absolute = !advanced || p.use_hdr_standard_conversions >= 0.5;
        let nominal = match transfer {
            PreparedTransfer::Preset(RgbEncoding::St2084) if absolute => 10_000.,
            PreparedTransfer::Preset(RgbEncoding::Rec2100Hlg) if absolute => 1_000.,
            _ => REFERENCE_NITS,
        };
        // BT.2408 HDR reference white. Relative transfers keep linear 1.0
        // at the same reference irrespective of this preference.
        let reference = if nominal > REFERENCE_NITS && (!advanced || p.use_hdr_diffuse_white >= 0.5)
        {
            DIFFUSE_WHITE_NITS
        } else {
            REFERENCE_NITS
        };
        Self { reference, nominal, peak: peak.unwrap_or(nominal) }
    }
}

/// The two paths share this resolved light-domain description. The shader
/// has no authored switches, nit conversions or curve normalization to infer.
#[derive(Debug, Clone, Copy, PartialEq)]
struct LightMapping {
    input_gain: f32,
    output_gain: f32,
    tone: ColorSpaceTransformToneMapping,
    tone_gain: f32,
    tone_scale: f32,
    rolloff: [f32; 2],
    gamut: ColorSpaceTransformGamutMapping,
    ootf_exponent: f32,
    luminance: [f32; 3],
}

impl LightMapping {
    fn new(
        p: &ColorSpaceTransformParameters,
        input: PreparedTransfer,
        output: PreparedTransfer,
        luminance: [f32; 3],
    ) -> Self {
        let mut source_peak = (p.use_custom_max_input >= 0.5).then_some(p.max_input_nits);
        let mut destination_peak = (p.use_custom_max_output >= 0.5).then_some(p.max_output_nits);
        if p.swap >= 0.5 {
            std::mem::swap(&mut source_peak, &mut destination_peak);
        }
        let source = LightLevels::new(input, p, source_peak);
        let destination = LightLevels::new(output, p, destination_peak);
        let tone = if p.tone_mapping >= 0.5 {
            p.tone_mapping_method
        } else {
            ColorSpaceTransformToneMapping::None
        };
        // The adaptation ratio pivots around the authored default. With
        // F = selected curve, map input nits L to
        // Pout * F(a * L / Pout) / F(a * Pin / Pout). Changing adaptation
        // moves midtones while keeping black and the two peak anchors fixed.
        let (tone_gain, tone_scale) = if tone == ColorSpaceTransformToneMapping::None {
            (1., 1.)
        } else {
            let a = (1. + p.adaptation) / (1. + COLOR_SPACE_TRANSFORM_DEFAULT_ADAPTATION);
            let gain = a * source.reference / destination.peak;
            let peak = tone_map(a * source.peak / destination.peak, tone);
            (gain, (destination.peak / destination.reference) / peak)
        };
        let advanced = p.advanced >= 0.5;
        let gamut = if p.gamut_mapping < 0.5 {
            ColorSpaceTransformGamutMapping::None
        } else if !advanced && p.gamut_mapping_method == ColorSpaceTransformGamutMapping::Desaturate
        {
            ColorSpaceTransformGamutMapping::Clip
        } else {
            p.gamut_mapping_method
        };
        // Invert the 1.2 power of output luminance, not the original gain.
        let ootf_exponent = match (
            advanced && p.apply_forward_ootf >= 0.5,
            advanced && p.apply_inverse_ootf >= 0.5,
        ) {
            (true, false) => 0.2,
            (false, true) => -1. / 6.,
            _ => 0.,
        };
        Self {
            input_gain: source.nominal / source.reference,
            output_gain: destination.reference / destination.nominal,
            tone,
            tone_gain,
            tone_scale,
            rolloff: [
                p.saturation_rolloff_start / destination.reference,
                p.saturation_rolloff_limit / destination.reference,
            ],
            gamut,
            ootf_exponent,
            luminance,
        }
    }
}

/// The point pass header and six full-precision uniform cells.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorSpaceTransformUniforms {
    /// Input, output and resolved mode bits, in that order.
    pub header: [u32; 3],
    /// Each row stores three matrix coefficients and one scalar
    /// (input gain, output gain, saturation knee).
    pub rows: [[f32; 4]; 3],
    /// Destination CIE Y coefficients and maximum saturation.
    pub luminance: [f32; 4],
    /// Tone gain, normalization and two unquantized rolloff endpoints.
    pub tone: [f32; 4],
    /// Single user-defined transfer shared across directions.
    pub curve: [f32; 4],
}

/// A validated colour space transform.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorSpaceTransformGrade {
    parameters: ColorSpaceTransformParameters,
    matrix: Matrix3,
    input_gamma: PreparedTransfer,
    output_gamma: PreparedTransfer,
    mapping: LightMapping,
}

impl ColorSpaceTransformGrade {
    /// Validates the parameters and composes the primaries matrix.
    pub fn new(
        parameters: ColorSpaceTransformParameters,
    ) -> Result<Self, ColorSpaceTransformError> {
        for (name, value, minimum, maximum) in [
            (
                "color_space_transform",
                parameters.color_space_transform,
                0.0,
                1.0,
            ),
            ("swap", parameters.swap, 0.0, 1.0),
            ("tone_mapping", parameters.tone_mapping, 0.0, 1.0),
            (
                "use_custom_max_input",
                parameters.use_custom_max_input,
                0.0,
                1.0,
            ),
            (
                "max_input_nits",
                parameters.max_input_nits,
                COLOR_SPACE_TRANSFORM_MIN_NITS,
                COLOR_SPACE_TRANSFORM_MAX_NITS,
            ),
            (
                "use_custom_max_output",
                parameters.use_custom_max_output,
                0.0,
                1.0,
            ),
            (
                "max_output_nits",
                parameters.max_output_nits,
                COLOR_SPACE_TRANSFORM_MIN_NITS,
                COLOR_SPACE_TRANSFORM_MAX_NITS,
            ),
            (
                "adaptation",
                parameters.adaptation,
                COLOR_SPACE_TRANSFORM_MIN_ADAPTATION,
                COLOR_SPACE_TRANSFORM_MAX_ADAPTATION,
            ),
            (
                "saturation_rolloff_start",
                parameters.saturation_rolloff_start,
                0.0,
                10000.0,
            ),
            (
                "saturation_rolloff_limit",
                parameters.saturation_rolloff_limit,
                0.0,
                10000.0,
            ),
            ("gamut_mapping", parameters.gamut_mapping, 0.0, 1.0),
            ("saturation_knee", parameters.saturation_knee, 0.0, 1.0),
            ("saturation_max", parameters.saturation_max, 0.0, 1.0),
            ("advanced", parameters.advanced, 0.0, 1.0),
            (
                "use_hdr_standard_conversions",
                parameters.use_hdr_standard_conversions,
                0.0,
                1.0,
            ),
            (
                "use_hdr_diffuse_white",
                parameters.use_hdr_diffuse_white,
                0.0,
                1.0,
            ),
            (
                "apply_forward_ootf",
                parameters.apply_forward_ootf,
                0.0,
                1.0,
            ),
            (
                "apply_inverse_ootf",
                parameters.apply_inverse_ootf,
                0.0,
                1.0,
            ),
            (
                "use_white_point_adaptation",
                parameters.use_white_point_adaptation,
                0.0,
                1.0,
            ),
        ] {
            if !value.is_finite() || value < minimum || value > maximum {
                return Err(ColorSpaceTransformError { parameter: name });
            }
        }

        let mut input = parameters.input_color_space;
        let mut output = RgbPrimaries::from(parameters.output_color_space);
        let mut input_gamma = match parameters.input_gamma {
            RgbTransfer::Preset(curve) => PreparedTransfer::Preset(curve),
            RgbTransfer::Custom(curve) => PreparedTransfer::Piecewise(curve.controls()?),
        };
        let mut output_gamma = PreparedTransfer::Preset(parameters.output_gamma);
        if parameters.swap >= 0.5 {
            std::mem::swap(&mut input, &mut output);
            std::mem::swap(&mut input_gamma, &mut output_gamma);
        }
        let (from_rgb, source) = input.basis()?;
        let (to_rgb, target) = output.basis()?;
        let adjust_white = (parameters.advanced < 0.5
            || parameters.use_white_point_adaptation >= 0.5)
            && ((source.0 - target.0).abs() > IDENTITY_TOLERANCE
                || (source.1 - target.1).abs() > IDENTITY_TOLERANCE);
        let matrix = if input == output {
            [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]
        } else if adjust_white {
            matrix3_mul(
                matrix3_mul(matrix3_inverse(to_rgb), cat02_matrix(source, target)),
                from_rgb,
            )
        } else {
            matrix3_mul(matrix3_inverse(to_rgb), from_rgb)
        };

        let mapping = LightMapping::new(&parameters, input_gamma, output_gamma, to_rgb[1]);
        Ok(Self {
            parameters,
            matrix,
            input_gamma,
            output_gamma,
            mapping,
        })
    }

    /// The documented defaults.
    pub fn documented_defaults() -> Self {
        Self::new(ColorSpaceTransformParameters::default()).expect("the defaults are in range")
    }

    /// The authored parameters.
    pub const fn parameters(&self) -> &ColorSpaceTransformParameters {
        &self.parameters
    }

    /// The primaries the frame is read in after applying the swap.
    pub fn input_space(&self) -> RgbPrimaries {
        if self.parameters.swap >= 0.5 {
            self.parameters.output_color_space.into()
        } else {
            self.parameters.input_color_space
        }
    }

    /// The primaries the frame is written in after applying the swap.
    pub fn output_space(&self) -> RgbPrimaries {
        if self.parameters.swap >= 0.5 {
            self.parameters.input_color_space
        } else {
            self.parameters.output_color_space.into()
        }
    }

    /// The composed primaries matrix.
    pub const fn matrix(&self) -> &Matrix3 {
        &self.matrix
    }

    /// Whether the authored configuration leaves every pixel untouched.
    pub fn is_identity(&self) -> bool {
        self.parameters.color_space_transform < 0.5
            || (self.input_space() == self.output_space()
                && self.input_gamma == self.output_gamma
                && self.mapping.tone == ColorSpaceTransformToneMapping::None
                && self.mapping.gamut == ColorSpaceTransformGamutMapping::None
                && self.mapping.ootf_exponent == 0.)
    }

    /// Relative cost of the fused point operation.
    pub const fn cost(&self) -> u32 {
        4
    }

    /// Resolve operation tags in the integer header. No two continuous
    /// parameters share a float, even for a custom curve and a narrow ramp.
    pub fn gpu_controls(&self) -> ColorSpaceTransformUniforms {
        let p = &self.parameters;
        let m = &self.mapping;
        let mode = u32::from(m.tone.as_u8())
            | (u32::from(m.gamut.as_u8()) << 2)
            | (u32::from(m.ootf_exponent > 0.) << 4)
            | (u32::from(m.ootf_exponent < 0.) << 5)
            | (u32::from(!self.is_identity()) << 6);
        let row = |i: usize, last| {
            let [x, y, z] = self.matrix[i];
            [x, y, z, last]
        };
        let [r, g, b] = m.luminance;
        ColorSpaceTransformUniforms {
            header: [
                self.input_gamma.tag().into(),
                self.output_gamma.tag().into(),
                mode,
            ],
            rows: [
                row(0, m.input_gain),
                row(1, m.output_gain),
                row(2, p.saturation_knee),
            ],
            luminance: [r, g, b, p.saturation_max],
            tone: [m.tone_gain, m.tone_scale, m.rolloff[0], m.rolloff[1]],
            curve: match (self.input_gamma, self.output_gamma) {
                (PreparedTransfer::Piecewise(controls), _)
                | (_, PreparedTransfer::Piecewise(controls)) => controls,
                _ => [0.; 4],
            },
        }
    }

    /// Hashes the authored configuration into the render op.
    pub fn hash_state(&self, state: &mut impl std::hash::Hasher) {
        for space in [self.input_space(), self.output_space()] {
            match space {
                RgbPrimaries::Preset(preset) => preset.as_u8().hash(state),
                RgbPrimaries::Custom(rgb) => {
                    7u8.hash(state);
                    rgb.hash(state);
                }
            }
        }
        self.input_gamma.tag().hash(state);
        self.output_gamma.tag().hash(state);
        if let RgbTransfer::Custom(curve) = self.parameters.input_gamma {
            [curve.gamma, curve.slope, curve.limit]
                .map(|v| if v == 0. { 0 } else { v.to_bits() })
                .hash(state);
        }
        self.parameters.tone_mapping_method.as_u8().hash(state);
        self.parameters.gamut_mapping_method.as_u8().hash(state);
        for value in [
            self.parameters.color_space_transform,
            self.parameters.swap,
            self.parameters.tone_mapping,
            self.parameters.use_custom_max_input,
            self.parameters.max_input_nits,
            self.parameters.use_custom_max_output,
            self.parameters.max_output_nits,
            self.parameters.adaptation,
            self.parameters.saturation_rolloff_start,
            self.parameters.saturation_rolloff_limit,
            self.parameters.gamut_mapping,
            self.parameters.saturation_knee,
            self.parameters.saturation_max,
            self.parameters.advanced,
            self.parameters.use_hdr_standard_conversions,
            self.parameters.use_hdr_diffuse_white,
            self.parameters.apply_forward_ootf,
            self.parameters.apply_inverse_ootf,
            self.parameters.use_white_point_adaptation,
        ] {
            (if value == 0. { 0 } else { value.to_bits() }).hash(state);
        }
    }
}

impl std::hash::Hash for ColorSpaceTransformGrade {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.hash_state(state);
    }
}

use std::hash::Hash;

/// The primaries matrix from the space's RGB to XYZ, relative to its own white.
pub(crate) fn space_rgb_to_xyz(space: ColorSpaceTransformSpace) -> Matrix3 {
    match space {
        ColorSpaceTransformSpace::Rec709 | ColorSpaceTransformSpace::Srgb => [
            [0.412_390_8, 0.357_584_3, 0.180_480_8],
            [0.212_639, 0.715_168_7, 0.072_192_3],
            [0.019_330_8, 0.119_194_8, 0.950_532_2],
        ],
        ColorSpaceTransformSpace::P3D65 => [
            [0.486_570_9, 0.265_667_7, 0.198_217_3],
            [0.228_974_6, 0.691_738_5, 0.079_286_9],
            [0.000_000_0, 0.045_113_4, 1.043_944_4],
        ],
        ColorSpaceTransformSpace::P3Dci => matrix3_mul(
            cat02_matrix((D65_X, D65_Y), (DCI_X, DCI_Y)),
            [
                [0.486_570_9, 0.265_667_7, 0.198_217_3],
                [0.228_974_6, 0.691_738_5, 0.079_286_9],
                [0.000_000_0, 0.045_113_4, 1.043_944_4],
            ],
        ),
        ColorSpaceTransformSpace::Rec2020 => [
            [0.636_958, 0.144_616_9, 0.168_881],
            [0.262_700_2, 0.677_998_1, 0.059_301_7],
            [0.000_000_0, 0.028_072_7, 1.060_985_1],
        ],
        ColorSpaceTransformSpace::AcesAp1 => [
            [0.662_454_2, 0.134_004_2, 0.156_187_7],
            [0.272_228_7, 0.674_081_8, 0.053_689_5],
            [-0.005_574_6, 0.004_060_7, 1.010_339_1],
        ],
        ColorSpaceTransformSpace::AcesAp0 => [
            [0.952_552_4, 0.000_000_0, 0.000_093_7],
            [0.343_966_4, 0.728_166_1, -0.072_132_5],
            [0.000_000_0, 0.000_000_0, 1.008_825_2],
        ],
    }
}

/// The primaries matrix from XYZ to the space's RGB, relative to its own white.
pub(crate) fn space_xyz_to_rgb(space: ColorSpaceTransformSpace) -> Matrix3 {
    matrix3_inverse(space_rgb_to_xyz(space))
}

/// The row-major product of two matrices.
pub(crate) fn matrix3_mul(left: Matrix3, right: Matrix3) -> Matrix3 {
    let mut product = [[0.0; 3]; 3];
    for (row, product_row) in product.iter_mut().enumerate() {
        for (column, value) in product_row.iter_mut().enumerate() {
            *value = left[row][0] * right[0][column]
                + left[row][1] * right[1][column]
                + left[row][2] * right[2][column];
        }
    }
    product
}

/// The inverse of a matrix, or the identity when it is singular.
pub(crate) fn matrix3_inverse(matrix: Matrix3) -> Matrix3 {
    try_matrix3_inverse(matrix).unwrap_or([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]])
}

fn try_matrix3_inverse(matrix: Matrix3) -> Option<Matrix3> {
    let a = matrix[0][0];
    let b = matrix[0][1];
    let c = matrix[0][2];
    let d = matrix[1][0];
    let e = matrix[1][1];
    let f = matrix[1][2];
    let g = matrix[2][0];
    let h = matrix[2][1];
    let i = matrix[2][2];
    let determinant = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    if !determinant.is_finite() || determinant.abs() <= IDENTITY_TOLERANCE {
        return None;
    }
    let scale = 1.0 / determinant;
    Some([
        [
            (e * i - f * h) * scale,
            (c * h - b * i) * scale,
            (b * f - c * e) * scale,
        ],
        [
            (f * g - d * i) * scale,
            (a * i - c * g) * scale,
            (c * d - a * f) * scale,
        ],
        [
            (d * h - e * g) * scale,
            (b * g - a * h) * scale,
            (a * e - b * d) * scale,
        ],
    ])
}

/// The CAT02 cone response matrix.
const CAT02: Matrix3 = [
    [0.732_8, 0.429_6, -0.162_4],
    [-0.703_6, 1.697_5, 0.006_1],
    [0.003_0, 0.013_6, 0.983_4],
];

/// The Von Kries adaptation between two white points, in XYZ.
pub(crate) fn cat02_matrix(source: (f32, f32), target: (f32, f32)) -> Matrix3 {
    let source = cone_white(source);
    let target = cone_white(target);
    let mut ratio = Matrix3::default();
    for index in 0..3 {
        let denominator = source[index];
        ratio[index][index] = if denominator.abs() <= 1.0e-6 {
            1.0
        } else {
            target[index] / denominator
        };
    }
    // Derive the inverse from the same coefficients. A separately rounded
    // inverse leaks high-luminance channels into the toe on a round trip.
    matrix3_mul(matrix3_inverse(CAT02), matrix3_mul(ratio, CAT02))
}

/// The white point in cone response space.
fn cone_white(white: (f32, f32)) -> [f32; 3] {
    let xyz = [white.0 / white.1, 1.0, (1.0 - white.0 - white.1) / white.1];
    [
        CAT02[0][0] * xyz[0] + CAT02[0][1] * xyz[1] + CAT02[0][2] * xyz[2],
        CAT02[1][0] * xyz[0] + CAT02[1][1] * xyz[1] + CAT02[1][2] * xyz[2],
        CAT02[2][0] * xyz[0] + CAT02[2][1] * xyz[1] + CAT02[2][2] * xyz[2],
    ]
}

/// Decodes a transfer function to linear light.
pub(crate) fn decode_transfer(value: f32, gamma: ColorSpaceTransformGamma) -> f32 {
    match gamma {
        ColorSpaceTransformGamma::Linear => value,
        ColorSpaceTransformGamma::Srgb => {
            if value <= 0.040_45 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        }
        ColorSpaceTransformGamma::Rec709 => {
            if value < 0.081 {
                value / 4.5
            } else {
                ((value + 0.099) / 1.099).powf(1.0 / 0.45)
            }
        }
        ColorSpaceTransformGamma::Gamma22 => signed_pow(value, 2.2),
        ColorSpaceTransformGamma::Gamma24 => signed_pow(value, 2.4),
        ColorSpaceTransformGamma::Gamma26 => signed_pow(value, 2.6),
    }
}

/// Encodes linear light into a transfer function.
pub(crate) fn encode_transfer(value: f32, gamma: ColorSpaceTransformGamma) -> f32 {
    match gamma {
        ColorSpaceTransformGamma::Linear => value,
        ColorSpaceTransformGamma::Srgb => {
            if value <= 0.003_130_8 {
                value * 12.92
            } else {
                1.055 * value.powf(1.0 / 2.4) - 0.055
            }
        }
        ColorSpaceTransformGamma::Rec709 => {
            if value < 0.018 {
                value * 4.5
            } else {
                1.099 * value.powf(0.45) - 0.099
            }
        }
        ColorSpaceTransformGamma::Gamma22 => signed_pow(value, 1.0 / 2.2),
        ColorSpaceTransformGamma::Gamma24 => signed_pow(value, 1.0 / 2.4),
        ColorSpaceTransformGamma::Gamma26 => signed_pow(value, 1.0 / 2.6),
    }
}

/// A power that keeps the sign of its input.
pub(crate) fn signed_pow(value: f32, exponent: f32) -> f32 {
    if value < 0.0 {
        -((-value).powf(exponent))
    } else {
        value.powf(exponent)
    }
}

/// LightMapping normalizes the chosen curve at the source peak. Keeping
/// the Hable black offset outside the denominator is essential. Factoring
/// out x avoids cancellation at low levels and makes black exact.
fn tone_map(value: f32, method: ColorSpaceTransformToneMapping) -> f32 {
    let x = value.max(0.);
    match method {
        ColorSpaceTransformToneMapping::None => value,
        ColorSpaceTransformToneMapping::Reinhard => x / (1. + x),
        ColorSpaceTransformToneMapping::Hable => {
            x * (0.14 * x + 1. / 60.) / (x * (0.15 * x + 0.5) + 0.06)
        }
        ColorSpaceTransformToneMapping::Aces => {
            ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0., 1.)
        }
    }
}

impl LightMapping {
    #[inline]
    fn y(&self, rgb: [f32; 3]) -> f32 {
        let [r, g, b] = self.luminance;
        r * rgb[0] + g * rgb[1] + b * rgb[2]
    }

    /// Retain chromaticity until the mapped luminance reaches the rolloff
    /// interval. Crossed and coincident endpoints give a step at the start.
    fn map_tone(&self, rgb: [f32; 3]) -> [f32; 3] {
        let y = self.y(rgb);
        if !(y > 0. && y.is_finite()) {
            return rgb;
        }
        let mapped = tone_map(y * self.tone_gain, self.tone) * self.tone_scale;
        let [start, limit] = self.rolloff;
        if mapped >= limit.max(start) {
            return [mapped; 3];
        }
        let gain = mapped / y;
        if mapped <= start {
            return rgb.map(|channel| channel * gain);
        }
        let t = (mapped - start) / (limit - start);
        let keep = 1. - t * t * (3. - 2. * t);
        rgb.map(|channel| mapped + (channel * gain - mapped) * keep)
    }

    /// Intersect the neutral-to-colour ray with the destination RGB cube.
    /// Then apply the authored knee to HSV saturation, still on that ray.
    fn map_gamut(&self, rgb: [f32; 3], p: &ColorSpaceTransformParameters) -> [f32; 3] {
        let upper = 1. / self.output_gain;
        if self.gamut == ColorSpaceTransformGamutMapping::Clip {
            return rgb.map(|v| v.clamp(0., upper));
        }
        let y = self.y(rgb);
        if y <= 0. || y >= upper {
            return [y.clamp(0., upper); 3];
        }
        let high = rgb[0].max(rgb[1]).max(rgb[2]);
        let low = rgb[0].min(rgb[1]).min(rgb[2]);
        let mut factor = 1.0_f32;
        if low < 0. {
            factor = y / (y - low);
        }
        if high > upper {
            factor = factor.min((upper - y) / (high - y));
        }
        let range = high - low;
        let saturation = factor * range / (y + factor * (high - y));
        // An authored maximum below the knee is a hard ceiling.
        let knee = p.saturation_knee.min(p.saturation_max);
        if saturation > knee && p.saturation_max < 1. {
            let limited = knee + (saturation - knee) * (p.saturation_max - knee) / (1. - knee);
            // S = f * (high - low) / (Y + f * (high - Y)).
            factor = factor.min(y * limited / (range - limited * (high - y)));
        }
        if factor >= 1. {
            return rgb;
        }
        rgb.map(|channel| (y + (channel - y) * factor).clamp(0., upper))
    }

    fn apply(&self, mut rgb: [f32; 3], p: &ColorSpaceTransformParameters) -> [f32; 3] {
        if self.tone != ColorSpaceTransformToneMapping::None {
            rgb = self.map_tone(rgb);
        }
        if self.gamut != ColorSpaceTransformGamutMapping::None {
            rgb = self.map_gamut(rgb, p);
        }
        if self.ootf_exponent != 0. {
            let y = self.y(rgb);
            if y > 0. && y.is_finite() {
                let gain = y.powf(self.ootf_exponent);
                rgb = rgb.map(|channel| channel * gain);
            }
        }
        rgb.map(|channel| channel * self.output_gain)
    }
}

/// Transforms a whole frame in place.
pub fn color_space_transform_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &ColorSpaceTransformGrade,
) -> bool {
    apply_color_space_transform_f32_controlled(pixels, width, height, grade, &mut || Ok(()))
        .unwrap_or_else(|error: std::convert::Infallible| match error {})
}

/// Transforms a whole frame in place, honouring a cancellation checkpoint.
pub(crate) fn apply_color_space_transform_f32_controlled<E>(
    working: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &ColorSpaceTransformGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(pixel_count) = width.checked_mul(height) else {
        return Ok(false);
    };
    if pixel_count == 0 || working.len() < pixel_count || width == 0 || height == 0 {
        return Ok(false);
    }
    if grade.is_identity() {
        return Ok(true);
    }
    checkpoint()?;

    let matrix = grade.matrix;
    for chunk in working[..pixel_count].chunks_mut(4_096) {
        checkpoint()?;
        for pixel in chunk {
            let [r, g, b, alpha] = *pixel;
            if !(alpha > 0. && r.is_finite() && g.is_finite() && b.is_finite()) {
                continue;
            }
            let linear = grade.input_gamma.decode([r, g, b]);
            let colour = matrix.map(|row| {
                (row[0] * linear[0] + row[1] * linear[1] + row[2] * linear[2])
                    * grade.mapping.input_gain
            });
            let mapped = grade.mapping.apply(colour, &grade.parameters);
            let encoded = grade.output_gamma.encode(mapped);
            if encoded.iter().all(|v| v.is_finite()) {
                pixel[..3].copy_from_slice(&encoded);
            }
        }
    }
    checkpoint()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::Hasher;

    fn grade(parameters: ColorSpaceTransformParameters) -> ColorSpaceTransformGrade {
        ColorSpaceTransformGrade::new(parameters).expect("valid grade")
    }

    fn flat(width: usize, height: usize, colour: [f32; 4]) -> Vec<[f32; 4]> {
        vec![colour; width * height]
    }

    fn transform(rgb: [f32; 3], p: ColorSpaceTransformParameters) -> [f32; 3] {
        let [r, g, b] = rgb;
        let mut frame = [[r, g, b, 0.25]];
        assert!(color_space_transform_frame_f32(&mut frame, 1, 1, &grade(p)));
        let [[red, green, blue, a]] = frame;
        assert_eq!(a, 0.25);
        [red, green, blue]
    }

    #[test]
    fn custom_rgb_rebuilds_the_standard_basis_and_rejects_invalid_triangles() {
        use mondrian_core::ColorSpace;
        for (source, preset) in [
            (ColorSpace::LinearRec709, ColorSpaceTransformSpace::Rec709),
            (ColorSpace::LinearP3D65, ColorSpaceTransformSpace::P3D65),
            (ColorSpace::LinearRec2020, ColorSpaceTransformSpace::Rec2020),
            (ColorSpace::Aces2065_1, ColorSpaceTransformSpace::AcesAp0),
            (ColorSpace::AcesCg, ColorSpaceTransformSpace::AcesAp1),
        ] {
            let rgb = source.scene_linear_chromaticities().unwrap();
            let basis = custom_rgb_to_xyz(rgb).unwrap();
            for (actual, expected) in
                basis.into_iter().flatten().zip(space_rgb_to_xyz(preset).into_iter().flatten())
            {
                assert!(
                    (actual - expected).abs() < 5e-7,
                    "{source:?} {actual} != {expected}"
                );
            }
        }
        let [red, green, blue, white] = CUSTOM_INPUT_XY;
        for invalid in [
            [red, red, blue, white],
            [red, green, blue, [0.7, 0.2]],
            [red, green, blue, [0.3, 0.]],
            [red, green, [0.2, 2.1], white],
            [[f32::NAN, 0.5], green, blue, white],
        ] {
            assert!(custom_rgb_to_xyz(RgbChromaticities::from_xy(invalid)).is_err());
        }
    }

    #[test]
    fn piecewise_curve_is_continuous_and_invertible_across_the_linear_join() {
        let defaults = PiecewiseTransfer::default();
        let curve = PreparedTransfer::Piecewise(defaults.controls().unwrap());
        let join = defaults.slope * defaults.limit;
        let encode = |x| curve.encode([x; 3])[0];
        let decode = |x| curve.decode([x; 3])[0];
        assert_eq!(encode(defaults.limit), join);
        assert!((encode(defaults.limit + 1e-8) - join).abs() < 3e-7);
        assert!((decode(join + 1e-7) - defaults.limit).abs() < 1e-7);
        assert_eq!(encode(-0.5), -0.5 * defaults.slope);
        for x in [-0.25, 0., 0.001, defaults.limit, 0.18, 1., 1.5, 4.] {
            assert!((decode(encode(x)) - x).abs() < 2e-6);
            assert!((encode(x) - encode_transfer(x, ColorSpaceTransformGamma::Srgb)).abs() < 1e-6);
        }
        for invalid in [
            PiecewiseTransfer { gamma: 0., ..defaults },
            PiecewiseTransfer { slope: -1., ..defaults },
            PiecewiseTransfer { limit: 0.1, ..defaults },
            PiecewiseTransfer { limit: f32::NAN, ..defaults },
        ] {
            assert!(invalid.controls().is_err());
        }
    }

    #[test]
    fn custom_profile_identity_separates_chromaticities_and_piecewise_fields() {
        let fingerprint = |xy, curve| {
            let mut state = std::collections::hash_map::DefaultHasher::new();
            grade(ColorSpaceTransformParameters {
                input_color_space: RgbPrimaries::Custom(RgbChromaticities::from_xy(xy)),
                input_gamma: RgbTransfer::Custom(curve),
                ..Default::default()
            })
            .hash_state(&mut state);
            state.finish()
        };
        let curve = PiecewiseTransfer::default();
        let baseline = fingerprint(CUSTOM_INPUT_XY, curve);
        for axis in 0..8 {
            let mut xy = CUSTOM_INPUT_XY;
            xy[axis / 2][axis % 2] += 0.0001;
            assert_ne!(fingerprint(xy, curve), baseline);
        }
        for changed in [
            PiecewiseTransfer { gamma: 2.2, ..curve },
            PiecewiseTransfer { slope: 4.5, ..curve },
            PiecewiseTransfer { limit: 0.018, ..curve },
        ] {
            assert_ne!(fingerprint(CUSTOM_INPUT_XY, changed), baseline);
        }
    }

    #[test]
    fn custom_profile_adapts_white_and_reverses_the_full_transform() {
        let params = ColorSpaceTransformParameters {
            input_color_space: RgbPrimaries::Custom(RgbChromaticities::from_xy([
                [0.64, 0.33],
                [0.30, 0.60],
                [0.15, 0.06],
                [0.34567, 0.3585],
            ])),
            input_gamma: RgbTransfer::Custom(PiecewiseTransfer::default()),
            ..Default::default()
        };
        let forward = grade(params);
        let reverse = grade(ColorSpaceTransformParameters { swap: 1., ..params });
        let originals = [
            [1., 1., 1., 1.],
            [0.3, 0.85, 0.42, 0.25],
            [-0.05, 0.1, 1.2, 1.],
            [0.4, 0., 1., 0.],
        ];
        let mut pixels = originals;
        assert!(color_space_transform_frame_f32(&mut pixels, 4, 1, &forward));
        assert!(pixels[0][..3].iter().all(|x| (x - 1.).abs() < 2e-6));
        assert_eq!(pixels[3], originals[3]);
        assert!((pixels[1][0] - originals[1][0]).abs() > 0.05);
        assert!(color_space_transform_frame_f32(&mut pixels, 4, 1, &reverse));
        for (actual, expected) in pixels.into_iter().flatten().zip(originals.into_iter().flatten())
        {
            assert!((actual - expected).abs() < 1e-5, "{actual} != {expected}");
        }
    }

    #[test]
    fn rejects_values_outside_the_documented_ranges() {
        for (parameter, parameters) in [
            (
                "max_input_nits",
                ColorSpaceTransformParameters {
                    max_input_nits: 0.5,
                    ..ColorSpaceTransformParameters::default()
                },
            ),
            (
                "max_output_nits",
                ColorSpaceTransformParameters {
                    max_output_nits: 20000.0,
                    ..ColorSpaceTransformParameters::default()
                },
            ),
            (
                "adaptation",
                ColorSpaceTransformParameters {
                    adaptation: 101.0,
                    ..ColorSpaceTransformParameters::default()
                },
            ),
            (
                "saturation_knee",
                ColorSpaceTransformParameters {
                    saturation_knee: 1.5,
                    ..ColorSpaceTransformParameters::default()
                },
            ),
            (
                "color_space_transform",
                ColorSpaceTransformParameters {
                    color_space_transform: f32::NAN,
                    ..ColorSpaceTransformParameters::default()
                },
            ),
        ] {
            let error = ColorSpaceTransformGrade::new(parameters).expect_err("out of range");
            assert_eq!(error.parameter(), parameter);
        }
    }

    #[test]
    fn documented_defaults_are_stable() {
        let grade = ColorSpaceTransformGrade::documented_defaults();
        let p = grade.parameters();
        assert_eq!(p.input_color_space, ColorSpaceTransformSpace::Rec709.into());
        assert_eq!(p.output_gamma, ColorSpaceTransformGamma::Linear.into());
        assert_eq!(p.max_input_nits, 100.0);
        assert_eq!(p.max_output_nits, 100.0);
        assert_eq!(p.adaptation, 9.0);
        assert_eq!(p.saturation_knee, 0.9);
        assert!(grade.is_identity(), "same space, linear, no mapping");
        assert_eq!(grade.cost(), 4);
    }

    #[test]
    fn menu_keys_round_trip() {
        for space in ColorSpaceTransformSpace::ALL {
            assert_eq!(
                ColorSpaceTransformSpace::from_key(space.as_key()),
                Some(space)
            );
        }
        for gamma in ColorSpaceTransformGamma::ALL {
            assert_eq!(
                ColorSpaceTransformGamma::from_key(gamma.as_key()),
                Some(gamma)
            );
        }
        for method in ColorSpaceTransformToneMapping::ALL {
            assert_eq!(
                ColorSpaceTransformToneMapping::from_key(method.as_key()),
                Some(method)
            );
        }
        for method in ColorSpaceTransformGamutMapping::ALL {
            assert_eq!(
                ColorSpaceTransformGamutMapping::from_key(method.as_key()),
                Some(method)
            );
        }
    }

    #[test]
    fn uniform_cells_carry_the_matrix_and_the_tags() {
        let grade = grade(ColorSpaceTransformParameters {
            input_color_space: ColorSpaceTransformSpace::Rec709.into(),
            output_color_space: ColorSpaceTransformSpace::P3D65,
            input_gamma: ColorSpaceTransformGamma::Srgb.into(),
            output_gamma: ColorSpaceTransformGamma::Gamma22.into(),
            tone_mapping_method: ColorSpaceTransformToneMapping::Reinhard,
            gamut_mapping_method: ColorSpaceTransformGamutMapping::Clip,
            ..ColorSpaceTransformParameters::default()
        });
        let packed = grade.gpu_controls();
        for (row, expected) in packed.rows.iter().zip(grade.matrix()) {
            assert_eq!(&row[..3], expected);
        }
        assert_eq!(packed.header[0], 1, "input gamma tag is sRGB");
        assert_eq!(packed.header[1], 3, "output gamma tag is 2.2");
        assert_eq!(
            packed.header[2],
            1 | (1 << 2) | 64,
            "Reinhard, Clip and enabled"
        );
        assert_eq!(packed.rows[0][3], 1.);
        assert_eq!(packed.rows[1][3], 1.);
        assert_eq!(packed.rows[2][3], 0.9);
        assert_eq!(
            &packed.luminance[..3],
            &space_rgb_to_xyz(ColorSpaceTransformSpace::P3D65)[1]
        );
        assert_eq!(packed.luminance[3], 1.);
        assert_eq!(packed.tone, [1., 2., 1., 100.]);
        assert_eq!(packed.curve, [0.; 4]);
    }

    #[test]
    fn same_space_and_transfer_leave_the_frame_alone() {
        let grade = ColorSpaceTransformGrade::documented_defaults();
        let mut frame = flat(4, 1, [0.25, 0.5, 0.75, 1.0]);
        assert!(color_space_transform_frame_f32(&mut frame, 4, 1, &grade));
        assert_eq!(frame[0], [0.25, 0.5, 0.75, 1.0]);
    }

    #[test]
    fn switching_the_effect_off_leaves_the_frame_alone() {
        let grade = grade(ColorSpaceTransformParameters {
            color_space_transform: 0.0,
            input_color_space: ColorSpaceTransformSpace::Rec709.into(),
            output_color_space: ColorSpaceTransformSpace::Rec2020,
            ..ColorSpaceTransformParameters::default()
        });
        let mut frame = flat(2, 1, [0.8, 0.2, 0.1, 1.0]);
        assert!(color_space_transform_frame_f32(&mut frame, 2, 1, &grade));
        assert_eq!(frame[0], [0.8, 0.2, 0.1, 1.0]);
    }

    #[test]
    fn rec709_primaries_move_towards_rec2020() {
        let grade = grade(ColorSpaceTransformParameters {
            input_color_space: ColorSpaceTransformSpace::Rec709.into(),
            output_color_space: ColorSpaceTransformSpace::Rec2020,
            ..ColorSpaceTransformParameters::default()
        });
        let mut frame = flat(1, 1, [1.0, 0.0, 0.0, 1.0]);
        assert!(color_space_transform_frame_f32(&mut frame, 1, 1, &grade));
        let pixel = frame[0];
        assert!(
            pixel[0] < 0.75,
            "the red primary is less saturated: {pixel:?}"
        );
        assert!(pixel[1] > 0.05, "green picks up the wider gamut: {pixel:?}");
    }

    #[test]
    fn swapping_reverses_the_direction() {
        let forward = grade(ColorSpaceTransformParameters {
            input_color_space: ColorSpaceTransformSpace::Rec709.into(),
            output_color_space: ColorSpaceTransformSpace::P3D65,
            ..ColorSpaceTransformParameters::default()
        });
        let backward = grade(ColorSpaceTransformParameters {
            input_color_space: ColorSpaceTransformSpace::Rec709.into(),
            output_color_space: ColorSpaceTransformSpace::P3D65,
            swap: 1.0,
            ..ColorSpaceTransformParameters::default()
        });
        assert_eq!(
            backward.input_space(),
            ColorSpaceTransformSpace::P3D65.into()
        );
        assert_eq!(
            backward.output_space(),
            ColorSpaceTransformSpace::Rec709.into()
        );
        let mut left = flat(1, 1, [1.0, 0.2, 0.1, 1.0]);
        let mut right = left.clone();
        assert!(color_space_transform_frame_f32(&mut left, 1, 1, &forward));
        assert!(color_space_transform_frame_f32(&mut right, 1, 1, &backward));
        assert!((left[0][0] - right[0][0]).abs() > 1.0e-3);
    }

    #[test]
    fn transfer_functions_round_trip() {
        for gamma in ColorSpaceTransformGamma::ALL {
            for value in [0.05, 0.25, 0.5, 1.0] {
                let decoded = decode_transfer(value, gamma);
                let encoded = encode_transfer(decoded, gamma);
                assert!(
                    (encoded - value).abs() <= 2.0e-4,
                    "{gamma:?} {value} -> {encoded}"
                );
            }
        }
    }

    #[test]
    fn decoding_linear_input_is_a_passthrough() {
        for value in [0.1, 0.4, 0.9] {
            assert!(
                (decode_transfer(value, ColorSpaceTransformGamma::Linear) - value).abs() < 1e-6
            );
        }
    }

    #[test]
    fn srgb_and_rec709_curves_differ_below_the_knee() {
        let srgb = decode_transfer(0.05, ColorSpaceTransformGamma::Srgb);
        let rec709 = decode_transfer(0.05, ColorSpaceTransformGamma::Rec709);
        assert!(srgb < rec709, "{srgb} vs {rec709}");
    }

    #[test]
    fn hdr_white_uses_complete_rgb_transfers_and_relative_mode_is_explicit() {
        // Reference-display codes at 203 and 100 cd/m², respectively.
        for (encoding, reference, sdr, peak) in [
            (RgbEncoding::St2084, 0.580_688_9, 0.508_078_4, 10_000.),
            (RgbEncoding::Rec2100Hlg, 0.749_877_4, 0.629_620_3, 1_000.),
        ] {
            let absolute = ColorSpaceTransformParameters {
                input_gamma: RgbTransfer::Preset(encoding),
                ..Default::default()
            };
            let decode = |code, parameters| transform([code; 3], parameters)[1];
            let encode = |parameters| {
                transform(
                    [1.; 3],
                    ColorSpaceTransformParameters { swap: 1., ..parameters },
                )[1]
            };
            assert!((decode(reference, absolute) - 1.).abs() < 2e-6);
            assert!((encode(absolute) - reference).abs() < 2e-6);
            let base = ColorSpaceTransformParameters { use_hdr_diffuse_white: 0., ..absolute };
            assert!((decode(reference, base) - 2.03).abs() < 3e-6);
            assert!((encode(base) - sdr).abs() < 2e-6);
            let relative =
                ColorSpaceTransformParameters { use_hdr_standard_conversions: 0., ..base };
            assert!((decode(reference, relative) - 203. / peak).abs() < 2e-6);
            assert!((encode(relative) - 1.).abs() < 2e-6);
            let automatic = ColorSpaceTransformParameters { advanced: 0., ..relative };
            assert_eq!(decode(reference, automatic), decode(reference, absolute));
        }
    }

    #[test]
    fn manual_ootf_and_white_override_are_gated_but_the_automatic_cat_is_retained() {
        let manual = ColorSpaceTransformParameters {
            output_color_space: ColorSpaceTransformSpace::P3Dci,
            use_white_point_adaptation: 0.,
            ..Default::default()
        };
        let gray = [0.5; 3];
        let raw = transform(gray, manual);
        assert!((raw[0] - raw[1]).abs() > 0.01);
        let automatic =
            ColorSpaceTransformParameters { advanced: 0., apply_inverse_ootf: 1., ..manual };
        for channel in transform(gray, automatic) {
            assert!((channel - 0.5).abs() < 2e-6);
        }
        let p = ColorSpaceTransformParameters {
            advanced: 0.,
            apply_forward_ootf: 1.,
            ..Default::default()
        };
        assert!(grade(p).is_identity());
        let p = ColorSpaceTransformParameters {
            input_color_space: ColorSpaceTransformSpace::Rec2020.into(),
            output_color_space: ColorSpaceTransformSpace::Rec2020,
            advanced: 1.,
            ..p
        };
        let red = transform([1., 0., 0.], p);
        assert!((red[0] - 0.262_700_2_f32.powf(0.2)).abs() < 1e-6);
    }

    #[test]
    fn peak_anchored_tone_adjusts_midtones_and_exchanges_peak_overrides() {
        let p = ColorSpaceTransformParameters {
            tone_mapping_method: ColorSpaceTransformToneMapping::Reinhard,
            ..Default::default()
        };
        let mid = |controls| transform([0.25; 3], controls)[0];
        // F(0.25) / F(1), then F(0.5) / F(2)
        assert!((mid(p) - 0.4).abs() < 1e-6);
        assert!((mid(ColorSpaceTransformParameters { adaptation: 19., ..p }) - 0.5).abs() < 1e-6);
        for curve in [
            ColorSpaceTransformToneMapping::Reinhard,
            ColorSpaceTransformToneMapping::Hable,
            ColorSpaceTransformToneMapping::Aces,
        ] {
            for adaptation in [0., 9., 100.] {
                let p = ColorSpaceTransformParameters {
                    tone_mapping_method: curve,
                    adaptation,
                    use_custom_max_input: 1.,
                    max_input_nits: 400.,
                    use_custom_max_output: 1.,
                    max_output_nits: 200.,
                    ..p
                };
                assert!((transform([4.; 3], p)[1] - 2.).abs() < 2e-6);
                let reverse = ColorSpaceTransformParameters { swap: 1., ..p };
                assert!((transform([2.; 3], reverse)[1] - 4.).abs() < 3e-6);
            }
        }
    }

    #[test]
    fn hable_is_monotone_through_black_and_matches_the_rational_curve() {
        let hable = |v| tone_map(v, ColorSpaceTransformToneMapping::Hable);
        assert_eq!(hable(0.), 0.);
        let mut last = 0.;
        for i in 1..=1500 {
            let x = i as f64 * 0.0001;
            let reference = (x * (0.15 * x + 0.10 * 0.50) + 0.20 * 0.02)
                / (x * (0.15 * x + 0.50) + 0.20 * 0.30)
                - 0.02 / 0.30;
            let result = hable(x as f32);
            assert!((result - reference as f32).abs() < 1e-7);
            assert!(result > last);
            last = result;
        }
        for peak in [1., 10_000.] {
            let p = ColorSpaceTransformParameters {
                use_custom_max_input: 1.,
                max_input_nits: peak,
                use_custom_max_output: 1.,
                max_output_nits: 10_000.,
                tone_mapping_method: ColorSpaceTransformToneMapping::Hable,
                adaptation: 0.,
                ..Default::default()
            };
            assert!((transform([peak / 100.; 3], p)[0] - 100.).abs() < 2e-5);
        }
    }

    #[test]
    fn rolloff_uses_output_nits_and_preserves_luminance_even_on_a_reversed_step() {
        let source = [0.75, 0.125, 0.2];
        let p = ColorSpaceTransformParameters {
            tone_mapping_method: ColorSpaceTransformToneMapping::Reinhard,
            ..Default::default()
        };
        let base = transform(source, p);
        let y = grade(p).mapping.y(base);
        let middle = y * 100.;
        let fade = |start, limit| {
            transform(
                source,
                ColorSpaceTransformParameters {
                    saturation_rolloff_start: start,
                    saturation_rolloff_limit: limit,
                    ..p
                },
            )
        };
        assert_eq!(fade(middle + 0.5, middle + 1.), base);
        let half = fade(middle - 0.5, middle + 0.5);
        for (actual, channel) in half.into_iter().zip(base) {
            assert!((actual - (channel + y) * 0.5).abs() < 2e-5);
        }
        let gray = fade(middle - 0.5, 0.);
        assert_eq!(gray, fade(middle - 0.5, middle - 0.5));
        for value in gray {
            assert!((value - y).abs() < 1e-6);
        }
        assert_eq!(
            transform(
                source,
                ColorSpaceTransformParameters {
                    tone_mapping: 0.,
                    saturation_rolloff_start: 0.,
                    saturation_rolloff_limit: 0.,
                    ..p
                }
            ),
            source
        );
    }

    #[test]
    fn gamut_knee_preserves_destination_luminance_and_honours_the_maximum() {
        let p = ColorSpaceTransformParameters {
            gamut_mapping_method: ColorSpaceTransformGamutMapping::Desaturate,
            saturation_knee: 0.4,
            saturation_max: 0.7,
            ..Default::default()
        };
        let map = grade(p).mapping;
        for (rgb, expected_saturation) in [
            ([0.8, 0.7, 0.6], 0.25),
            ([0.8, 0.4, 0.2], 0.575),
            ([0.8, 0.4, 0.0], 0.7),
            ([1.1, 0.4, -0.5], 0.7),
            // Red reaches 1 first. The neutral ray then has saturation
            // 1.7 * (1 - Y) / (1.4 - Y) = 0.888443, so S' = 0.644222.
            ([1.4, 0.4, -0.3], 0.644_221_54),
        ] {
            let out = transform(rgb, p);
            assert!((map.y(rgb) - map.y(out)).abs() < 1e-6);
            assert!(out.iter().all(|x| (0.0..=1.0).contains(x)));
            assert!((1. - out[2] / out[0] - expected_saturation).abs() < 1e-6);
        }
        let ceiling = transform(
            [1., 0., 0.],
            ColorSpaceTransformParameters { saturation_knee: 1., ..p },
        );
        assert!((ceiling[1] / ceiling[0] - 0.3).abs() < 1e-6);
        let basic = ColorSpaceTransformParameters { advanced: 0., ..p };
        assert_eq!(transform([1.4, 0.4, -0.3], basic), [1., 0.4, 0.]);
        assert_eq!(
            transform(
                [1.4, 0.4, -0.3],
                ColorSpaceTransformParameters { gamut_mapping: 0., ..basic }
            ),
            [1.4, 0.4, -0.3]
        );
    }

    #[test]
    fn tone_mapping_compresses_highlights() {
        let grade = grade(ColorSpaceTransformParameters {
            input_color_space: ColorSpaceTransformSpace::Rec709.into(),
            output_color_space: ColorSpaceTransformSpace::Rec709,
            tone_mapping_method: ColorSpaceTransformToneMapping::Reinhard,
            max_input_nits: 400.0,
            use_custom_max_input: 1.0,
            max_output_nits: 100.0,
            use_custom_max_output: 1.0,
            ..ColorSpaceTransformParameters::default()
        });
        let mut frame = flat(1, 1, [0.9, 0.9, 0.9, 1.0]);
        assert!(color_space_transform_frame_f32(&mut frame, 1, 1, &grade));
        assert!(frame[0][0] < 0.9, "the highlight rolls off: {:?}", frame[0]);
    }

    #[test]
    fn the_aces_curve_is_monotonic() {
        let mut previous = f32::MIN;
        for step in 0..32 {
            let value = step as f32 / 16.0;
            let mapped = tone_map(value, ColorSpaceTransformToneMapping::Aces);
            assert!(mapped >= previous - 1.0e-6, "{value}");
            previous = mapped;
        }
    }

    #[test]
    fn gamut_desaturation_pulls_saturated_colour_towards_grey() {
        let mapped = transform(
            [1., 0., 0.],
            ColorSpaceTransformParameters {
                gamut_mapping_method: ColorSpaceTransformGamutMapping::Desaturate,
                saturation_knee: 0.5,
                saturation_max: 0.5,
                ..Default::default()
            },
        );
        assert!(
            mapped[1] > 0.0,
            "green rises towards the grey axis: {mapped:?}"
        );
    }

    #[test]
    fn gamut_clipping_bounds_every_channel() {
        let mapped = transform(
            [1.4, -0.2, 0.5],
            ColorSpaceTransformParameters {
                gamut_mapping_method: ColorSpaceTransformGamutMapping::Clip,
                ..Default::default()
            },
        );
        assert_eq!(mapped, [1.0, 0.0, 0.5]);
    }

    #[test]
    fn separate_ootf_directions_reverse_luminance_in_shadows_and_highlights() {
        let forward =
            grade(ColorSpaceTransformParameters { apply_forward_ootf: 1., ..Default::default() });
        let inverse =
            grade(ColorSpaceTransformParameters { apply_inverse_ootf: 1., ..Default::default() });
        let source = [
            [0.001, 0.003, 0.002, 1.],
            [0.35, 0.08, 0.21, 0.25],
            [2.2, 1.3, 1.7, 1.],
            [-0.1, -0.2, 0., 1.],
        ];
        let mut pixels = source;
        assert!(color_space_transform_frame_f32(&mut pixels, 4, 1, &forward));
        assert!(pixels[0][1] < source[0][1] && pixels[2][1] > source[2][1]);
        assert_eq!(pixels[3], source[3]);
        assert!(color_space_transform_frame_f32(&mut pixels, 4, 1, &inverse));
        for (actual, expected) in pixels.into_iter().flatten().zip(source.into_iter().flatten()) {
            assert!((actual - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn the_ootf_pair_cancels_itself() {
        let grade = grade(ColorSpaceTransformParameters {
            input_color_space: ColorSpaceTransformSpace::Rec709.into(),
            output_color_space: ColorSpaceTransformSpace::Rec709,
            apply_forward_ootf: 1.0,
            apply_inverse_ootf: 1.0,
            ..ColorSpaceTransformParameters::default()
        });
        assert!(grade.is_identity());
        assert_eq!(grade.gpu_controls().header[2] & (16 | 32), 0);
        let mut frame = flat(1, 1, [0.3, 0.4, 0.5, 1.0]);
        assert!(color_space_transform_frame_f32(&mut frame, 1, 1, &grade));
        assert!((frame[0][0] - 0.3).abs() <= 2.0e-4, "{:?}", frame[0]);
        assert!((frame[0][1] - 0.4).abs() <= 2.0e-4, "{:?}", frame[0]);
    }

    #[test]
    fn alpha_is_passed_through() {
        let grade = grade(ColorSpaceTransformParameters {
            input_color_space: ColorSpaceTransformSpace::Rec709.into(),
            output_color_space: ColorSpaceTransformSpace::AcesAp1,
            ..ColorSpaceTransformParameters::default()
        });
        let mut frame = flat(2, 1, [0.5, 0.5, 0.5, 0.25]);
        assert!(color_space_transform_frame_f32(&mut frame, 2, 1, &grade));
        assert_eq!(frame[0][3], 0.25);
        assert_eq!(frame[1][3], 0.25);
    }

    #[test]
    fn transparent_pixels_are_left_alone() {
        let grade = grade(ColorSpaceTransformParameters {
            input_color_space: ColorSpaceTransformSpace::Rec709.into(),
            output_color_space: ColorSpaceTransformSpace::Rec2020,
            ..ColorSpaceTransformParameters::default()
        });
        let mut frame = flat(1, 1, [0.0, 0.0, 0.0, 0.0]);
        assert!(color_space_transform_frame_f32(&mut frame, 1, 1, &grade));
        assert_eq!(frame[0], [0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn short_and_empty_frames_are_rejected() {
        let grade = ColorSpaceTransformGrade::documented_defaults();
        let mut one = flat(1, 1, [0.5, 0.5, 0.5, 1.0]);
        assert!(!color_space_transform_frame_f32(&mut one, 2, 1, &grade));
        let mut empty: Vec<[f32; 4]> = Vec::new();
        assert!(!color_space_transform_frame_f32(&mut empty, 0, 0, &grade));
    }

    #[test]
    fn the_frame_conversion_is_deterministic() {
        let grade = grade(ColorSpaceTransformParameters {
            input_color_space: ColorSpaceTransformSpace::Srgb.into(),
            output_color_space: ColorSpaceTransformSpace::Rec2020,
            input_gamma: ColorSpaceTransformGamma::Srgb.into(),
            output_gamma: ColorSpaceTransformGamma::Gamma24.into(),
            ..ColorSpaceTransformParameters::default()
        });
        let mut first = flat(3, 2, [0.2, 0.4, 0.6, 0.8]);
        let mut second = first.clone();
        assert!(color_space_transform_frame_f32(&mut first, 3, 2, &grade));
        assert!(color_space_transform_frame_f32(&mut second, 3, 2, &grade));
        assert_eq!(first, second);
    }

    #[test]
    fn cancellation_stops_the_conversion() {
        let grade = grade(ColorSpaceTransformParameters {
            output_color_space: ColorSpaceTransformSpace::Rec2020,
            ..ColorSpaceTransformParameters::default()
        });
        let mut frame = flat(8, 8, [0.5, 0.5, 0.5, 1.0]);
        let mut calls = 0;
        let result: Result<bool, &'static str> =
            apply_color_space_transform_f32_controlled(&mut frame, 8, 8, &grade, &mut || {
                calls += 1;
                if calls >= 2 {
                    Err("cancelled")
                } else {
                    Ok(())
                }
            });
        assert_eq!(result, Err("cancelled"));
    }

    #[test]
    fn the_hash_separates_spaces_and_curves() {
        let mut first = std::collections::hash_map::DefaultHasher::new();
        grade(ColorSpaceTransformParameters {
            output_color_space: ColorSpaceTransformSpace::P3D65,
            ..ColorSpaceTransformParameters::default()
        })
        .hash_state(&mut first);
        let mut second = std::collections::hash_map::DefaultHasher::new();
        grade(ColorSpaceTransformParameters {
            output_color_space: ColorSpaceTransformSpace::Rec2020,
            ..ColorSpaceTransformParameters::default()
        })
        .hash_state(&mut second);
        assert_ne!(first.finish(), second.finish());
    }
}
