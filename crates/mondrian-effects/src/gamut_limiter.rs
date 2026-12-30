//! Gamut Limiter v2 additive dialect on `builtin.gamut_compression` (CMT-08).
//!
//! Fresh `builtin.gamut_compression` nodes carry the legacy, inert `amount`
//! row plus three new menu properties: `current_gamut`, `current_gamma` and
//! `limiting_gamut`. The fresh default (`timeline` for all three) resolves to
//! the working color space primaries and a linear transfer function, so a
//! fresh default node hard-clips the working linear RGB cube. This is **three
//! effective workbook controls**: no hidden mode, strength, warning colour or
//! soft-knee parameter exists, and the legacy `amount` is never read, hashed
//! or applied in the fresh dialect.
//!
//! Additive-v2 landing rule (STY-17 structure): any of the three v2-exclusive
//! keys selects the fresh dialect, and that bag must be the **complete fresh
//! bag** (`amount` plus the three v2 keys). The preserved legacy dialect is
//! exactly the frozen amount-only bag and keeps the old `GamutCompression` op
//! (hash tag 16). Partial, mixed or missing bags fail closed as
//! `InvalidAuthorState`; nothing is defaulted, inferred or auto-upgraded.
//!
//! This is a **Mondrian clean-room product contract**, not a Resolve pixel
//! parity claim. Stage A expands the bounded menu subset to nine gamuts
//! (`Use timeline` + seven existing primaries + DaVinci Wide Gamut) and twelve
//! transfer functions (`Use timeline` + six existing SDR curves + Gamma 2.5,
//! ACEScct, DaVinci Intermediate, ST2084 and Rec.2100 HLG). Stage B1 adds the
//! ARRI camera package: ARRI Wide Gamut 3 and ARRI Wide Gamut 4 (eleven
//! gamuts) plus ARRI LogC3 (EI 800) and ARRI LogC4 (fourteen transfer
//! functions). The remaining host menus (other camera gamuts/logs, PQ nit
//! variants, HLG variants, ACEScc, non-RGB models) are still not
//! provided.
//!
//! CPU Float32 pipeline, per pixel:
//! decode `current_gamma` -> current gamut primaries -> working linear RGB ->
//! limiting gamut primaries -> hard clamp target -> back through working
//! primaries -> current primaries -> encode `current_gamma`. White-point
//! differences always use the shared CAT02 adaptation. Alpha is straight and
//! never changed; RGB with a non-finite channel is returned unchanged. When
//! current and limiting gamuts resolve to the same primaries the current-gamut
//! matrices are skipped and the decoded channels are clamped directly, so the
//! linear default timeline is an exact per-channel clamp.
//!
//! The six original CMT-02 SDR gammas keep their frozen target-linear `[0, 1]`
//! clamp on the old f32 path, so old pixels are bit-identical. The Stage A/B1
//! gammas clamp the **target gamut's encoded code domain** to `[0, 1]`: the
//! separable gammas clamp target linear light to `[decode(0), decode(1)]`, and
//! Rec.2100 HLG encodes the target, clamps its non-separable code, then decodes
//! it again. This clamp domain is a Mondrian clean-room product contract, not
//! a measured Resolve clip domain. The Stage A/B1 log/PQ/HLG scalar curves are
//! evaluated in f64 for reference accuracy and rounded back to f32 samples;
//! the pixel pipeline, matrices and op storage stay f32 (Gamma 2.5 reuses the
//! f32 signed power helper).

use std::hash::{Hash, Hasher};

use mondrian_core::{PropertyValue, TimelineTime, WorkingColorSpace};

use crate::color_space_transform::{
    cat02_matrix, decode_transfer, encode_transfer, matrix3_inverse, matrix3_mul, signed_pow,
    space_rgb_to_xyz, space_xyz_to_rgb, ColorSpaceTransformGamma, ColorSpaceTransformSpace,
    Matrix3,
};
use crate::coverage::has_positive_coverage;
use crate::{EffectNode, EffectType};

/// Stored key of the preserved legacy amount-only Gamut Compression dialect.
pub const GAMUT_COMPRESSION_LEGACY_AMOUNT_PARAMETER: &str = "amount";

/// The three v2-exclusive stored property IDs, in schema and hash order.
pub const GAMUT_LIMITER_V2_PARAMETER_IDS: [&str; 3] =
    ["current_gamut", "current_gamma", "limiting_gamut"];

/// Current-gamut menu: `Use timeline`, the seven existing primaries, the
/// Stage A clean-room DaVinci Wide Gamut entry and the Stage B1 ARRI camera
/// gamut entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GamutLimiterGamut {
    /// Resolve to the working color space primaries (linear working default).
    Timeline,
    /// Rec.709 primaries, D65 white.
    Rec709,
    /// sRGB primaries, D65 white.
    Srgb,
    /// Display P3 primaries, D65 white.
    P3D65,
    /// Display P3 primaries, DCI white.
    P3Dci,
    /// Rec.2020 primaries, D65 white.
    Rec2020,
    /// ACES AP1 primaries, ACES white.
    AcesAp1,
    /// ACES AP0 primaries, ACES white.
    AcesAp0,
    /// DaVinci Wide Gamut primaries, D65 white (Stage A).
    DavinciWideGamut,
    /// ARRI Wide Gamut 3 primaries, D65 white (Stage B1).
    ArriWideGamut3,
    /// ARRI Wide Gamut 4 primaries, D65 white (Stage B1).
    ArriWideGamut4,
}

impl GamutLimiterGamut {
    /// The documented default: `Use timeline`.
    pub const DEFAULT: Self = Self::Timeline;

    /// Every gamut menu entry, in workbook order.
    pub const ALL: [Self; 11] = [
        Self::Timeline,
        Self::Rec709,
        Self::Srgb,
        Self::P3D65,
        Self::P3Dci,
        Self::Rec2020,
        Self::AcesAp1,
        Self::AcesAp0,
        Self::DavinciWideGamut,
        Self::ArriWideGamut3,
        Self::ArriWideGamut4,
    ];

    /// The stable menu key stored by the schema.
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Timeline => "timeline",
            Self::Rec709 => "rec709",
            Self::Srgb => "srgb",
            Self::P3D65 => "p3d65",
            Self::P3Dci => "p3dci",
            Self::Rec2020 => "rec2020",
            Self::AcesAp1 => "aces_ap1",
            Self::AcesAp0 => "aces_ap0",
            Self::DavinciWideGamut => "davinci_wide_gamut",
            Self::ArriWideGamut3 => "arri_wide_gamut3",
            Self::ArriWideGamut4 => "arri_wide_gamut4",
        }
    }

    /// The schema-owned fallback caption (the localized copy lives in FTL).
    pub const fn caption(self) -> &'static str {
        match self {
            Self::Timeline => "Use timeline",
            Self::Rec709 => "Rec.709",
            Self::Srgb => "sRGB",
            Self::P3D65 => "P3 D65",
            Self::P3Dci => "P3 DCI",
            Self::Rec2020 => "Rec.2020",
            Self::AcesAp1 => "ACES AP1",
            Self::AcesAp0 => "ACES AP0",
            Self::DavinciWideGamut => "DaVinci Wide Gamut",
            Self::ArriWideGamut3 => "ARRI Wide Gamut 3",
            Self::ArriWideGamut4 => "ARRI Wide Gamut 4",
        }
    }

    /// The compact tag used by the hash state.
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Timeline => 0,
            Self::Rec709 => 1,
            Self::Srgb => 2,
            Self::P3D65 => 3,
            Self::P3Dci => 4,
            Self::Rec2020 => 5,
            Self::AcesAp1 => 6,
            Self::AcesAp0 => 7,
            Self::DavinciWideGamut => 8,
            Self::ArriWideGamut3 => 9,
            Self::ArriWideGamut4 => 10,
        }
    }

    /// Resolves a stored menu key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|gamut| gamut.as_key() == key)
    }

    /// Resolves `Use timeline` to the working-space primaries; explicit entries
    /// map straight to the existing CMT-02 primaries, the Stage A DaVinci Wide
    /// Gamut primaries or the Stage B1 ARRI camera primaries.
    pub const fn resolve(
        self,
        working_color_space: WorkingColorSpace,
    ) -> GamutLimiterResolvedGamut {
        match self {
            Self::Timeline => working_color_space_to_gamut_space(working_color_space),
            Self::Rec709 => GamutLimiterResolvedGamut::Cmt02(ColorSpaceTransformSpace::Rec709),
            Self::Srgb => GamutLimiterResolvedGamut::Cmt02(ColorSpaceTransformSpace::Srgb),
            Self::P3D65 => GamutLimiterResolvedGamut::Cmt02(ColorSpaceTransformSpace::P3D65),
            Self::P3Dci => GamutLimiterResolvedGamut::Cmt02(ColorSpaceTransformSpace::P3Dci),
            Self::Rec2020 => GamutLimiterResolvedGamut::Cmt02(ColorSpaceTransformSpace::Rec2020),
            Self::AcesAp1 => GamutLimiterResolvedGamut::Cmt02(ColorSpaceTransformSpace::AcesAp1),
            Self::AcesAp0 => GamutLimiterResolvedGamut::Cmt02(ColorSpaceTransformSpace::AcesAp0),
            Self::DavinciWideGamut => GamutLimiterResolvedGamut::DavinciWideGamut,
            Self::ArriWideGamut3 => GamutLimiterResolvedGamut::ArriWideGamut3,
            Self::ArriWideGamut4 => GamutLimiterResolvedGamut::ArriWideGamut4,
        }
    }
}

/// Current-gamma menu: `Use timeline`, the six existing SDR transfer functions,
/// the five Stage A clean-room transfer functions and the two Stage B1 ARRI
/// log transfer functions. `Use timeline` resolves to Linear because the
/// Mondrian working buffer is scene-linear and carries no timeline transfer
/// function.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GamutLimiterGamma {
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
    /// A pure 2.5 power curve (Stage A).
    Gamma25,
    /// The ACEScct log transfer function (Stage A).
    Acescct,
    /// The DaVinci Intermediate log transfer function (Stage A).
    DavinciIntermediate,
    /// The SMPTE ST 2084 Perceptual Quantizer EOTF (Stage A).
    St2084,
    /// The ITU-R BT.2100 Rec.2100 HLG OETF/OOTF (Stage A).
    Rec2100Hlg,
    /// The ARRI LogC3 (EI 800) log transfer function (Stage B1).
    ArriLogc3,
    /// The ARRI LogC4 log transfer function (Stage B1).
    ArriLogc4,
}

impl GamutLimiterGamma {
    /// The documented default: `Use timeline`.
    pub const DEFAULT: Self = Self::Timeline;

    /// Every gamma menu entry, in workbook order.
    pub const ALL: [Self; 14] = [
        Self::Timeline,
        Self::Linear,
        Self::Srgb,
        Self::Rec709,
        Self::Gamma22,
        Self::Gamma24,
        Self::Gamma26,
        Self::Gamma25,
        Self::Acescct,
        Self::DavinciIntermediate,
        Self::St2084,
        Self::Rec2100Hlg,
        Self::ArriLogc3,
        Self::ArriLogc4,
    ];

    /// The stable menu key stored by the schema.
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Timeline => "timeline",
            Self::Linear => "linear",
            Self::Srgb => "srgb",
            Self::Rec709 => "rec709",
            Self::Gamma22 => "gamma_2_2",
            Self::Gamma24 => "gamma_2_4",
            Self::Gamma26 => "gamma_2_6",
            Self::Gamma25 => "gamma_2_5",
            Self::Acescct => "acescct",
            Self::DavinciIntermediate => "davinci_intermediate",
            Self::St2084 => "st2084",
            Self::Rec2100Hlg => "rec2100_hlg",
            Self::ArriLogc3 => "arri_logc3",
            Self::ArriLogc4 => "arri_logc4",
        }
    }

    /// The schema-owned fallback caption (the localized copy lives in FTL).
    pub const fn caption(self) -> &'static str {
        match self {
            Self::Timeline => "Use timeline",
            Self::Linear => "Linear",
            Self::Srgb => "sRGB",
            Self::Rec709 => "Rec.709",
            Self::Gamma22 => "Gamma 2.2",
            Self::Gamma24 => "Gamma 2.4",
            Self::Gamma26 => "Gamma 2.6",
            Self::Gamma25 => "Gamma 2.5",
            Self::Acescct => "ACEScct",
            Self::DavinciIntermediate => "DaVinci Intermediate",
            Self::St2084 => "ST2084",
            Self::Rec2100Hlg => "Rec.2100 HLG",
            Self::ArriLogc3 => "ARRI LogC3",
            Self::ArriLogc4 => "ARRI LogC4",
        }
    }

    /// The compact tag used by the hash state.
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
            Self::DavinciIntermediate => 9,
            Self::St2084 => 10,
            Self::Rec2100Hlg => 11,
            Self::ArriLogc3 => 12,
            Self::ArriLogc4 => 13,
        }
    }

    /// Resolves a stored menu key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|gamma| gamma.as_key() == key)
    }

    /// Resolves `Use timeline` to Linear; explicit entries map to the existing
    /// CMT-02 transfer functions, the Stage A clean-room transfer functions or
    /// the Stage B1 ARRI log transfer functions.
    pub const fn resolve(self) -> GamutLimiterResolvedGamma {
        match self {
            Self::Timeline | Self::Linear => {
                GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Linear)
            }
            Self::Srgb => GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Srgb),
            Self::Rec709 => GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Rec709),
            Self::Gamma22 => GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Gamma22),
            Self::Gamma24 => GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Gamma24),
            Self::Gamma26 => GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Gamma26),
            Self::Gamma25 => GamutLimiterResolvedGamma::Gamma25,
            Self::Acescct => GamutLimiterResolvedGamma::Acescct,
            Self::DavinciIntermediate => GamutLimiterResolvedGamma::DavinciIntermediate,
            Self::St2084 => GamutLimiterResolvedGamma::St2084,
            Self::Rec2100Hlg => GamutLimiterResolvedGamma::Rec2100Hlg,
            Self::ArriLogc3 => GamutLimiterResolvedGamma::ArriLogc3,
            Self::ArriLogc4 => GamutLimiterResolvedGamma::ArriLogc4,
        }
    }
}

/// A `current_gamut` or `limiting_gamut` selection resolved to its primaries,
/// including the Stage A DaVinci Wide Gamut entry and the Stage B1 ARRI Wide
/// Gamut 3/4 entries that are not part of the CMT-02 space enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GamutLimiterResolvedGamut {
    /// One of the existing CMT-02 primaries/white-point identities.
    Cmt02(ColorSpaceTransformSpace),
    /// DaVinci Wide Gamut primaries with a D65 white (Stage A).
    DavinciWideGamut,
    /// ARRI Wide Gamut 3 primaries with a D65 white (Stage B1).
    ArriWideGamut3,
    /// ARRI Wide Gamut 4 primaries with a D65 white (Stage B1).
    ArriWideGamut4,
}

impl GamutLimiterResolvedGamut {
    /// White point of the primaries as CIE 1931 x and y.
    pub(crate) const fn white(self) -> (f32, f32) {
        match self {
            Self::Cmt02(space) => space.white(),
            Self::DavinciWideGamut => DAVINCI_WIDE_GAMUT_WHITE,
            Self::ArriWideGamut3 | Self::ArriWideGamut4 => ARRI_WIDE_GAMUT_WHITE,
        }
    }

    /// Row-major RGB -> XYZ matrix relative to the resolved white point.
    pub(crate) fn rgb_to_xyz(self) -> Matrix3 {
        match self {
            Self::Cmt02(space) => space_rgb_to_xyz(space),
            Self::DavinciWideGamut => DAVINCI_WIDE_GAMUT_RGB_TO_XYZ,
            Self::ArriWideGamut3 => ARRI_WIDE_GAMUT3_RGB_TO_XYZ,
            Self::ArriWideGamut4 => ARRI_WIDE_GAMUT4_RGB_TO_XYZ,
        }
    }

    /// Row-major XYZ -> RGB matrix relative to the resolved white point.
    pub(crate) fn xyz_to_rgb(self) -> Matrix3 {
        match self {
            Self::Cmt02(space) => space_xyz_to_rgb(space),
            Self::DavinciWideGamut => matrix3_inverse(DAVINCI_WIDE_GAMUT_RGB_TO_XYZ),
            Self::ArriWideGamut3 => matrix3_inverse(ARRI_WIDE_GAMUT3_RGB_TO_XYZ),
            Self::ArriWideGamut4 => matrix3_inverse(ARRI_WIDE_GAMUT4_RGB_TO_XYZ),
        }
    }
}

/// A `current_gamma` selection resolved to its transfer function, including the
/// five Stage A clean-room curves and the two Stage B1 ARRI log curves that are
/// not part of the CMT-02 gamma enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GamutLimiterResolvedGamma {
    /// One of the existing CMT-02 transfer functions (the frozen SDR set).
    Cmt02(ColorSpaceTransformGamma),
    /// A pure 2.5 power curve with signed extension (Stage A).
    Gamma25,
    /// The ACEScct log transfer function (Stage A).
    Acescct,
    /// The DaVinci Intermediate log transfer function (Stage A).
    DavinciIntermediate,
    /// The SMPTE ST 2084 Perceptual Quantizer EOTF (Stage A).
    St2084,
    /// The ITU-R BT.2100 Rec.2100 HLG OETF/OOTF (Stage A).
    Rec2100Hlg,
    /// The ARRI LogC3 (EI 800) log transfer function (Stage B1).
    ArriLogc3,
    /// The ARRI LogC4 log transfer function (Stage B1).
    ArriLogc4,
}

impl GamutLimiterResolvedGamma {
    /// Decodes one RGB sample from the current gamma into scene-linear light.
    pub(crate) fn decode_rgb(self, rgb: [f32; 3]) -> [f32; 3] {
        match self {
            Self::Cmt02(gamma) => rgb.map(|value| decode_transfer(value, gamma)),
            Self::Gamma25 => rgb.map(|value| signed_pow(value, 2.5)),
            Self::Acescct => rgb.map(decode_acescct),
            Self::DavinciIntermediate => rgb.map(decode_davinci_intermediate),
            Self::St2084 => rgb.map(decode_st2084),
            Self::Rec2100Hlg => decode_rec2100_hlg(rgb),
            Self::ArriLogc3 => rgb.map(decode_arri_logc3),
            Self::ArriLogc4 => rgb.map(decode_arri_logc4),
        }
    }

    /// Encodes one RGB sample from linear light back to the current gamma.
    pub(crate) fn encode_rgb(self, rgb: [f32; 3]) -> [f32; 3] {
        match self {
            Self::Cmt02(gamma) => rgb.map(|value| encode_transfer(value, gamma)),
            Self::Gamma25 => rgb.map(|value| signed_pow(value, 1.0 / 2.5)),
            Self::Acescct => rgb.map(encode_acescct),
            Self::DavinciIntermediate => rgb.map(encode_davinci_intermediate),
            Self::St2084 => rgb.map(encode_st2084),
            Self::Rec2100Hlg => encode_rec2100_hlg(rgb),
            Self::ArriLogc3 => rgb.map(encode_arri_logc3),
            Self::ArriLogc4 => rgb.map(encode_arri_logc4),
        }
    }

    /// The target-linear clamp bounds equivalent to the encoded code domain
    /// `[0, 1]` for a separable gamma. HLG clamps its code explicitly instead
    /// (`uses_code_clamp`), so the returned `[0, 1]` is only its code domain.
    pub(crate) fn clip_bounds(self) -> (f32, f32) {
        match self {
            Self::Cmt02(_) => (0.0, 1.0),
            Self::Gamma25 => (signed_pow(0.0, 2.5), signed_pow(1.0, 2.5)),
            Self::Acescct => (decode_acescct(0.0), decode_acescct(1.0)),
            Self::DavinciIntermediate => (
                decode_davinci_intermediate(0.0),
                decode_davinci_intermediate(1.0),
            ),
            Self::St2084 => (decode_st2084(0.0), decode_st2084(1.0)),
            Self::Rec2100Hlg => (0.0, 1.0),
            Self::ArriLogc3 => (decode_arri_logc3(0.0), decode_arri_logc3(1.0)),
            Self::ArriLogc4 => (decode_arri_logc4(0.0), decode_arri_logc4(1.0)),
        }
    }

    /// True when the limiter must clamp the encoded target code directly
    /// because the transfer function's OOTF is not separable per channel.
    pub(crate) const fn uses_code_clamp(self) -> bool {
        matches!(self, Self::Rec2100Hlg)
    }
}

/// DaVinci Wide Gamut white point (D65, CIE 1931 x/y).
const DAVINCI_WIDE_GAMUT_WHITE: (f32, f32) = (0.3127, 0.3290);

/// DaVinci Wide Gamut RGB -> XYZ matrix, BMD *Wide Gamut Intermediate* v1.1
/// (2021-07-31) p.3, row-major. Its rows sum to the D65 XYZ white point.
const DAVINCI_WIDE_GAMUT_RGB_TO_XYZ: Matrix3 = [
    [0.700_622_4, 0.148_774_82, 0.101_058_72],
    [0.274_118_5, 0.873_631_9, -0.147_750_41],
    [-0.098_962_91, -0.137_895_33, 1.325_915_9],
];

/// ARRI Wide Gamut 3/4 white point (D65, CIE 1931 x/y).
const ARRI_WIDE_GAMUT_WHITE: (f32, f32) = (0.3127, 0.3290);

/// ARRI Wide Gamut 3 RGB -> XYZ matrix, ARRI *ALEXA LogC Curve – Usage in VFX*
/// (2017-03) p.8–10, row-major. Its rows sum to the D65 XYZ white point.
const ARRI_WIDE_GAMUT3_RGB_TO_XYZ: Matrix3 = [
    [0.638_008, 0.214_704, 0.097_744],
    [0.291_954, 0.823_841, -0.115_795],
    [0.002_798, -0.067_034, 1.153_294],
];

/// ARRI Wide Gamut 4 RGB -> XYZ matrix, ARRI *LogC4 Specification* (2025-01-23)
/// Eq 5a, row-major. Its rows sum to the D65 XYZ white point.
const ARRI_WIDE_GAMUT4_RGB_TO_XYZ: Matrix3 = [
    [0.704_858_3, 0.129_760_3, 0.115_837_31],
    [0.254_524_18, 0.781_477_73, -0.036_001_91],
    [0.0, 0.0, 1.089_057_8],
];

/// ACEScct (ACES S-2016-001) curve constants.
const ACESCCT_LINEAR_SLOPE: f64 = 10.540_237_741_654_5;
const ACESCCT_LINEAR_OFFSET: f64 = 0.072_905_534_195_835_5;
const ACESCCT_LOG_SCALE: f64 = 17.52;
const ACESCCT_LOG_OFFSET: f64 = 9.72;
const ACESCCT_LINEAR_CUT: f64 = 0.007_812_5;
const ACESCCT_CODE_CUT: f64 = 0.155_251_141_552_511;

fn decode_acescct(value: f32) -> f32 {
    let value = f64::from(value);
    let decoded = if value <= ACESCCT_CODE_CUT {
        (value - ACESCCT_LINEAR_OFFSET) / ACESCCT_LINEAR_SLOPE
    } else {
        2.0_f64.powf(value * ACESCCT_LOG_SCALE - ACESCCT_LOG_OFFSET)
    };
    decoded as f32
}

fn encode_acescct(value: f32) -> f32 {
    let value = f64::from(value);
    let encoded = if value <= ACESCCT_LINEAR_CUT {
        ACESCCT_LINEAR_SLOPE * value + ACESCCT_LINEAR_OFFSET
    } else {
        (value.log2() + ACESCCT_LOG_OFFSET) / ACESCCT_LOG_SCALE
    };
    encoded as f32
}

/// DaVinci Intermediate curve constants, BMD *Wide Gamut Intermediate* v1.1
/// (2021-07-31) p.4.
const INTERMEDIATE_A: f64 = 0.0075;
const INTERMEDIATE_B: f64 = 7.0;
const INTERMEDIATE_C: f64 = 0.073_292_48;
const INTERMEDIATE_M: f64 = 10.444_268_55;
const INTERMEDIATE_LINEAR_CUT: f64 = 0.002_624_09;
const INTERMEDIATE_LOG_CUT: f64 = 0.027_406_68;

fn decode_davinci_intermediate(value: f32) -> f32 {
    let value = f64::from(value);
    let decoded = if value <= INTERMEDIATE_LOG_CUT {
        value / INTERMEDIATE_M
    } else {
        2.0_f64.powf(value / INTERMEDIATE_C - INTERMEDIATE_B) - INTERMEDIATE_A
    };
    decoded as f32
}

fn encode_davinci_intermediate(value: f32) -> f32 {
    let value = f64::from(value);
    let encoded = if value <= INTERMEDIATE_LINEAR_CUT {
        value * INTERMEDIATE_M
    } else {
        ((value + INTERMEDIATE_A).log2() + INTERMEDIATE_B) * INTERMEDIATE_C
    };
    encoded as f32
}

/// SMPTE ST 2084 / ITU-R BT.2100 PQ EOTF constants (`1.0 = 10000 nits`).
const ST2084_M1: f64 = 2610.0 / 16384.0;
const ST2084_M2: f64 = 2523.0 / 4096.0 * 128.0;
const ST2084_C1: f64 = 3424.0 / 4096.0;
const ST2084_C2: f64 = 2413.0 / 4096.0 * 32.0;
const ST2084_C3: f64 = 2392.0 / 4096.0 * 32.0;

fn decode_st2084(value: f32) -> f32 {
    let code = f64::from(clamp_code(value));
    let p = code.powf(1.0 / ST2084_M2);
    let numerator = (p - ST2084_C1).max(0.0);
    let denominator = ST2084_C2 - ST2084_C3 * p;
    ((numerator / denominator).powf(1.0 / ST2084_M1)) as f32
}

fn encode_st2084(value: f32) -> f32 {
    let linear = f64::from(value);
    let linear = if linear.is_nan() {
        0.0
    } else {
        linear.clamp(0.0, 1.0)
    };
    let p = linear.powf(ST2084_M1);
    let encoded = ((ST2084_C1 + ST2084_C2 * p) / (1.0 + ST2084_C3 * p)).powf(ST2084_M2);
    encoded as f32
}

/// ITU-R BT.2100 Table 5 Rec.2100 HLG OETF/OOTF constants (1000-nit nominal).
const REC2100_HLG_A: f64 = 0.178_832_77;
const REC2100_HLG_B: f64 = 0.284_668_92;
const REC2100_HLG_C: f64 = 0.559_910_73;
const REC2100_HLG_RED: f64 = 0.2627;
const REC2100_HLG_GREEN: f64 = 0.6780;
const REC2100_HLG_BLUE: f64 = 0.0593;

fn hlg_oetf(value: f64) -> f64 {
    if value <= 1.0 / 12.0 {
        (3.0 * value).sqrt()
    } else {
        REC2100_HLG_A * (12.0 * value - REC2100_HLG_B).ln() + REC2100_HLG_C
    }
}

fn hlg_inverse_oetf(value: f64) -> f64 {
    if value <= 0.5 {
        value * value / 3.0
    } else {
        (((value - REC2100_HLG_C) / REC2100_HLG_A).exp() + REC2100_HLG_B) / 12.0
    }
}

/// Decodes Rec.2100 HLG code to display-linear light: clamp the code to
/// `[0, 1]`, inverse-OETF, then apply the BT.2020-luma OOTF `Ys^0.2` per
/// channel. A zero scene luminance maps to zero display light.
fn decode_rec2100_hlg(rgb: [f32; 3]) -> [f32; 3] {
    let excitation = rgb.map(|value| hlg_inverse_oetf(f64::from(clamp_code(value))));
    let luminance = REC2100_HLG_RED * excitation[0]
        + REC2100_HLG_GREEN * excitation[1]
        + REC2100_HLG_BLUE * excitation[2];
    let scale = if luminance > 0.0 {
        luminance.powf(0.2)
    } else {
        0.0
    };
    excitation.map(|value| (value * scale) as f32)
}

/// Encodes display-linear light to Rec.2100 HLG: negative channels become zero,
/// then the inverse OOTF `L_i / Yd^(1/6)` and the OETF are applied. The code is
/// not clamped here; the limiter clamps the target code to `[0, 1]` explicitly.
/// A zero display luminance maps to zero code, and a non-finite luminance
/// overflow still resolves to a finite lower/upper code.
fn encode_rec2100_hlg(rgb: [f32; 3]) -> [f32; 3] {
    let linear = rgb.map(|value| {
        let value = f64::from(value);
        if value.is_nan() || value < 0.0 {
            0.0
        } else {
            value
        }
    });
    let luminance =
        REC2100_HLG_RED * linear[0] + REC2100_HLG_GREEN * linear[1] + REC2100_HLG_BLUE * linear[2];
    let excitation = if luminance <= 0.0 {
        [0.0; 3]
    } else if luminance.is_infinite() {
        linear.map(|value| if value > 0.0 { f64::INFINITY } else { 0.0 })
    } else {
        let scale = luminance.powf(1.0 / 6.0);
        if scale <= 0.0 {
            [0.0; 3]
        } else {
            linear.map(|value| value / scale)
        }
    };
    excitation.map(|value| {
        let code = hlg_oetf(value);
        if code.is_nan() {
            0.0
        } else {
            code as f32
        }
    })
}

/// ARRI LogC3 (EI 800) curve constants, ARRI *ALEXA LogC Curve – Usage in VFX*
/// (2017-03) p.8–10 exposure-value parameterisation: `cut`, `a`, `b`, `c`, `d`,
/// `e` and `f`. The code value of the linear cut is `e * cut + f`.
const LOGC3_CUT: f64 = 0.010_591;
const LOGC3_A: f64 = 5.555_556;
const LOGC3_B: f64 = 0.052_272;
const LOGC3_C: f64 = 0.247_190;
const LOGC3_D: f64 = 0.385_537;
const LOGC3_E: f64 = 5.367_655;
const LOGC3_F: f64 = 0.092_809;
const LOGC3_CODE_CUT: f64 = LOGC3_E * LOGC3_CUT + LOGC3_F;

/// Decodes an ARRI LogC3 (EI 800) code value to scene-linear light.
fn decode_arri_logc3(value: f32) -> f32 {
    let value = f64::from(value);
    let decoded = if value > LOGC3_CODE_CUT {
        (10.0_f64.powf((value - LOGC3_D) / LOGC3_C) - LOGC3_B) / LOGC3_A
    } else {
        (value - LOGC3_F) / LOGC3_E
    };
    decoded as f32
}

/// Encodes scene-linear light to an ARRI LogC3 (EI 800) code value.
fn encode_arri_logc3(value: f32) -> f32 {
    let value = f64::from(value);
    let encoded = if value > LOGC3_CUT {
        LOGC3_C * (LOGC3_A * value + LOGC3_B).log10() + LOGC3_D
    } else {
        LOGC3_E * value + LOGC3_F
    };
    encoded as f32
}

/// ARRI LogC4 curve constants, ARRI *LogC4 Specification* (2025-01-23)
/// §4.1–4.2, Eqs 2–6: `a = (2^18 − 16) / 117.45`, `b = (1023 − 95) / 1023`,
/// `c = 95 / 1023`; `s` and `t` are the Eq 4/6 formulas evaluated at full f64
/// precision.
const LOGC4_A: f64 = 2_231.826_309_067_688_3;
const LOGC4_B: f64 = 0.907_135_874_877_810_3;
const LOGC4_C: f64 = 0.092_864_125_122_189_64;
const LOGC4_S: f64 = 0.113_597_208_610_589_1;
const LOGC4_T: f64 = -0.018_056_996_119_911_31;

/// Decodes an ARRI LogC4 code value to scene-linear light. Values below code 0
/// extend linearly with slope `s`; code 0 maps to the `t` boundary.
fn decode_arri_logc4(value: f32) -> f32 {
    let encoded = f64::from(value);
    let decoded = if encoded < 0.0 {
        encoded * LOGC4_S + LOGC4_T
    } else {
        (2.0_f64.powf(14.0 * (encoded - LOGC4_C) / LOGC4_B + 6.0) - 64.0) / LOGC4_A
    };
    decoded as f32
}

/// Encodes scene-linear light to an ARRI LogC4 code value. Linear values below
/// `t` extend linearly with slope `s`.
fn encode_arri_logc4(value: f32) -> f32 {
    let linear = f64::from(value);
    let encoded = if linear < LOGC4_T {
        (linear - LOGC4_T) / LOGC4_S
    } else {
        ((LOGC4_A * linear + 64.0).log2() - 6.0) / 14.0 * LOGC4_B + LOGC4_C
    };
    encoded as f32
}

/// The three authored menu selections of a fresh Gamut Limiter node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GamutLimiterParameters {
    /// Input RGB gamut primaries.
    pub current_gamut: GamutLimiterGamut,
    /// Input and output transfer function.
    pub current_gamma: GamutLimiterGamma,
    /// Hard-clip target gamut primaries.
    pub limiting_gamut: GamutLimiterGamut,
}

impl GamutLimiterParameters {
    /// Construct the three menu selections.
    pub const fn new(
        current_gamut: GamutLimiterGamut,
        current_gamma: GamutLimiterGamma,
        limiting_gamut: GamutLimiterGamut,
    ) -> Self {
        Self { current_gamut, current_gamma, limiting_gamut }
    }

    /// The workbook default: `Use timeline` for all three menus.
    pub const fn documented_defaults() -> Self {
        Self {
            current_gamut: GamutLimiterGamut::DEFAULT,
            current_gamma: GamutLimiterGamma::DEFAULT,
            limiting_gamut: GamutLimiterGamut::DEFAULT,
        }
    }
}

impl Default for GamutLimiterParameters {
    fn default() -> Self {
        Self::documented_defaults()
    }
}

/// Legacy/v2 structural classification of a `builtin.gamut_compression` bag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GamutLimiterDialect {
    /// The frozen amount-only bag: old `GamutCompression { grade }` op.
    Legacy,
    /// The complete fresh four-property bag: the additive `GamutLimiter` op.
    Limiter,
}

/// Why Gamut Limiter v2 controls could not be accepted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GamutLimiterError {
    /// Gamut Limiter controls were requested for a different effect type.
    #[error("Gamut Limiter controls may only be evaluated on builtin.gamut_compression")]
    WrongEffectType,
    /// A complete fresh or frozen legacy bag is missing a key.
    #[error("Gamut Limiter bag is missing parameter `{parameter}`")]
    MissingParameter {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The stored bag is not exactly the legacy bag or the complete fresh bag.
    #[error("Gamut Limiter bag must be the legacy amount-only bag or the complete fresh v2 bag")]
    MixedDialect,
    /// The parameter carries a value type other than its declared menu value.
    #[error("Gamut Limiter parameter `{parameter}` has an unsupported value type")]
    WrongType {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The stored enum key is not one of the supported bounded menu options.
    #[error("Gamut Limiter parameter `{parameter}` has unknown menu option `{key}`")]
    UnknownOption {
        /// Parameter identifier.
        parameter: &'static str,
        /// The unrecognized stored menu key.
        key: String,
    },
}

/// Definition-stable identity of one builtin Gamut Compression parameter.
fn gamut_compression_parameter_id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::GamutCompression
        .parameter_id(parameter)
        .expect("builtin Gamut Compression parameter identity")
}

/// Structural presentation predicate: true when the bag stores at least one
/// v2-exclusive key, even when the rest of the bag is malformed. A legacy bag
/// stores none of them. Selection uses the definition-stable parameter
/// identity, so clip placement namespacing the authoring path changes nothing.
#[must_use]
pub fn gamut_compression_uses_limiter_dialect(effect: &EffectNode) -> bool {
    if effect.effect_type != EffectType::GamutCompression {
        return false;
    }
    GAMUT_LIMITER_V2_PARAMETER_IDS.iter().any(|parameter| {
        let expected = gamut_compression_parameter_id(parameter);
        effect
            .properties
            .iter()
            .any(|(_, property)| property.descriptor.parameter_id() == &expected)
    })
}

/// Classifies a Gamut Compression bag and enforces the complete-bag rule.
///
/// The legacy dialect is exactly the frozen `amount`-only bag. Any of the
/// three v2-exclusive keys selects the fresh dialect, which must carry exactly
/// the complete four descriptors (`amount` plus the three v2 keys). Partial or
/// mixed bags fail closed; nothing is defaulted, inferred or migrated here.
///
/// # Errors
///
/// Returns [`GamutLimiterError::WrongEffectType`] for another effect,
/// [`GamutLimiterError::MissingParameter`] for an incomplete bag and
/// [`GamutLimiterError::MixedDialect`] for extra or non-canonical keys.
pub fn gamut_limiter_dialect(
    effect: &EffectNode,
) -> Result<GamutLimiterDialect, GamutLimiterError> {
    if effect.effect_type != EffectType::GamutCompression {
        return Err(GamutLimiterError::WrongEffectType);
    }
    let stored = effect
        .properties
        .iter()
        .map(|(_, property)| property.descriptor.parameter_id().clone())
        .collect::<Vec<_>>();
    let has = |parameter: &str| stored.contains(&gamut_compression_parameter_id(parameter));
    let has_v2 = GAMUT_LIMITER_V2_PARAMETER_IDS.iter().any(|parameter| has(parameter));
    if !has_v2 {
        if !has(GAMUT_COMPRESSION_LEGACY_AMOUNT_PARAMETER) {
            return Err(GamutLimiterError::MissingParameter {
                parameter: GAMUT_COMPRESSION_LEGACY_AMOUNT_PARAMETER,
            });
        }
        if stored.len() != 1 {
            return Err(GamutLimiterError::MixedDialect);
        }
        return Ok(GamutLimiterDialect::Legacy);
    }
    for parameter in GAMUT_LIMITER_V2_PARAMETER_IDS {
        if !has(parameter) {
            return Err(GamutLimiterError::MissingParameter { parameter });
        }
    }
    if !has(GAMUT_COMPRESSION_LEGACY_AMOUNT_PARAMETER) {
        return Err(GamutLimiterError::MissingParameter {
            parameter: GAMUT_COMPRESSION_LEGACY_AMOUNT_PARAMETER,
        });
    }
    if stored.len() != GAMUT_LIMITER_V2_PARAMETER_IDS.len() + 1 {
        return Err(GamutLimiterError::MixedDialect);
    }
    Ok(GamutLimiterDialect::Limiter)
}

/// The compiled, immutable CPU point operator for one working color space.
///
/// All inputs are validated menu values; construction cannot fail. The four
/// primaries matrices are precomposed from the shared CMT-02 primaries/white
/// point constants once for the working space and are skipped when the two
/// resolved spaces are equal (or when current and limiting are equal).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GamutLimiterGrade {
    parameters: GamutLimiterParameters,
    working_color_space: WorkingColorSpace,
    resolved_current_gamut: GamutLimiterResolvedGamut,
    resolved_current_gamma: GamutLimiterResolvedGamma,
    resolved_limiting_gamut: GamutLimiterResolvedGamut,
    clip_bounds: (f32, f32),
    encoded_clamp: bool,
    current_to_working: Option<Matrix3>,
    working_to_limit: Option<Matrix3>,
    limit_to_working: Option<Matrix3>,
    working_to_current: Option<Matrix3>,
}

impl GamutLimiterGrade {
    /// Compiles the three resolved menu selections for one scene-linear
    /// working color space.
    pub fn new(parameters: GamutLimiterParameters, working_color_space: WorkingColorSpace) -> Self {
        let resolved_current_gamut = parameters.current_gamut.resolve(working_color_space);
        let resolved_current_gamma = parameters.current_gamma.resolve();
        let resolved_limiting_gamut = parameters.limiting_gamut.resolve(working_color_space);
        let working = working_color_space_to_gamut_space(working_color_space);
        let clip_bounds = resolved_current_gamma.clip_bounds();
        let encoded_clamp = resolved_current_gamma.uses_code_clamp();
        let same_gamut = resolved_current_gamut == resolved_limiting_gamut;
        let (current_to_working, working_to_limit, limit_to_working, working_to_current) =
            if same_gamut {
                (None, None, None, None)
            } else {
                (
                    gamut_matrix(resolved_current_gamut, working),
                    gamut_matrix(working, resolved_limiting_gamut),
                    gamut_matrix(resolved_limiting_gamut, working),
                    gamut_matrix(working, resolved_current_gamut),
                )
            };
        Self {
            parameters,
            working_color_space,
            resolved_current_gamut,
            resolved_current_gamma,
            resolved_limiting_gamut,
            clip_bounds,
            encoded_clamp,
            current_to_working,
            working_to_limit,
            limit_to_working,
            working_to_current,
        }
    }

    /// The authored menu selections.
    pub const fn parameters(&self) -> &GamutLimiterParameters {
        &self.parameters
    }

    /// The scene-linear working space the matrices were compiled for.
    pub const fn working_color_space(&self) -> WorkingColorSpace {
        self.working_color_space
    }

    /// `current_gamut` resolved to primaries (`timeline` -> working primaries).
    pub const fn resolved_current_gamut(&self) -> GamutLimiterResolvedGamut {
        self.resolved_current_gamut
    }

    /// `current_gamma` resolved to a transfer function (`timeline` -> Linear).
    pub const fn resolved_current_gamma(&self) -> GamutLimiterResolvedGamma {
        self.resolved_current_gamma
    }

    /// `limiting_gamut` resolved to primaries (`timeline` -> working primaries).
    pub const fn resolved_limiting_gamut(&self) -> GamutLimiterResolvedGamut {
        self.resolved_limiting_gamut
    }

    /// Target-linear clamp bounds equivalent to the encoded code domain
    /// `[0, 1]` for a separable gamma. For `encoded_clamp` (Rec.2100 HLG) the
    /// limiter clamps the encoded target code directly instead.
    pub const fn clip_bounds(&self) -> (f32, f32) {
        self.clip_bounds
    }

    /// True when the limiter clamps the encoded target code directly because
    /// the gamma's OOTF is not separable per channel (Rec.2100 HLG only).
    pub const fn encoded_clamp(&self) -> bool {
        self.encoded_clamp
    }

    /// One header and four optional row-major matrices in CPU evaluation order.
    /// Absent transforms are skipped, preserving exact same-gamut paths and
    /// avoiding zero times infinity when an extended code overflows.
    pub fn gpu_controls(&self) -> [[f32; 4]; 13] {
        let mut cells = [[0.; 4]; 13];
        let mut mask = 0_u8;
        for (index, matrix) in [
            self.current_to_working,
            self.working_to_limit,
            self.limit_to_working,
            self.working_to_current,
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(rows) = matrix {
                mask |= 1 << index;
                for (row, coefficients) in rows.into_iter().enumerate() {
                    cells[1 + 3 * index + row][..3].copy_from_slice(&coefficients);
                }
            }
        }
        cells[0] = [
            f32::from(self.parameters.current_gamma.as_u8()),
            f32::from(mask),
            self.clip_bounds.0,
            self.clip_bounds.1,
        ];
        // Unused matrix padding carries five split coefficients. Derive them
        // at grade precision so high-slope transfer branches retain the same
        // rounding at the subsequent Float32 matrix boundary.
        if let Some((coefficients, knees)) = self.transfer_coefficients() {
            for (pair, value) in cells[1..].chunks_exact_mut(2).zip(coefficients) {
                pair[0][3] = value as f32;
                pair[1][3] = (value - f64::from(pair[0][3])) as f32;
            }
            // Preserve the scalar f64 comparison on each f32 side of a knee.
            for (cell, cut) in cells[11..].iter_mut().zip(knees) {
                let nearest = cut as f32;
                cell[3] = if f64::from(nearest) > cut {
                    nearest.next_down()
                } else {
                    nearest
                };
            }
        }
        cells
    }

    // Separable log curves have a linear toe encoded by a*x+b, and decode
    // above the knee as exp2(c*code+d)+e. HLG instead carries its three
    // curve coefficients and two independent luma weights.
    fn transfer_coefficients(&self) -> Option<([f64; 5], [f64; 2])> {
        match self.parameters.current_gamma.as_u8() {
            8 => Some((
                [
                    ACESCCT_LINEAR_SLOPE,
                    ACESCCT_LINEAR_OFFSET,
                    ACESCCT_LOG_SCALE,
                    -ACESCCT_LOG_OFFSET,
                    0.,
                ],
                [ACESCCT_CODE_CUT, ACESCCT_LINEAR_CUT],
            )),
            9 => Some((
                [
                    INTERMEDIATE_M,
                    0.,
                    1. / INTERMEDIATE_C,
                    -INTERMEDIATE_B,
                    -INTERMEDIATE_A,
                ],
                [INTERMEDIATE_LOG_CUT, INTERMEDIATE_LINEAR_CUT],
            )),
            11 => Some((
                [
                    REC2100_HLG_A,
                    REC2100_HLG_B,
                    REC2100_HLG_C,
                    REC2100_HLG_RED,
                    REC2100_HLG_GREEN,
                ],
                [0.; 2],
            )),
            12 => {
                let c = std::f64::consts::LOG2_10 / LOGC3_C;
                Some((
                    [
                        LOGC3_E,
                        LOGC3_F,
                        c,
                        -c * LOGC3_D - LOGC3_A.log2(),
                        -LOGC3_B / LOGC3_A,
                    ],
                    [LOGC3_CODE_CUT, LOGC3_CUT],
                ))
            }
            13 => {
                let c = 14. / LOGC4_B;
                Some((
                    [
                        1. / LOGC4_S,
                        -LOGC4_T / LOGC4_S,
                        c,
                        6. - LOGC4_A.log2() - c * LOGC4_C,
                        -64. / LOGC4_A,
                    ],
                    [0., LOGC4_T],
                ))
            }
            _ => None,
        }
    }

    /// Planner weight: one decode/clamp/encode pass with up to four matrices.
    pub const fn estimated_cost(&self) -> u32 {
        2
    }

    /// Hashes the canonical effective state: the three menu tags followed by
    /// the working space. The inert legacy `amount` and the derived matrices
    /// are absent.
    pub fn hash_state(&self, state: &mut impl Hasher) {
        self.parameters.current_gamut.as_u8().hash(state);
        self.parameters.current_gamma.as_u8().hash(state);
        self.parameters.limiting_gamut.as_u8().hash(state);
        self.working_color_space.hash(state);
    }

    /// Applies the clean-room CPU pipeline to one straight RGB sample.
    ///
    /// Any non-finite input channel returns the sample unchanged. Finite input
    /// channels are decoded, moved to the limiting gamut, hard clamped, moved
    /// back and re-encoded with the same gamma. The six original SDR gammas
    /// clamp target linear light to `[0, 1]`; the Stage A/B1 gammas clamp the
    /// target gamut's encoded code domain to `[0, 1]` instead (`decode(0)` ..
    /// `decode(1)` for separable curves, or encode/clamp/decode for HLG).
    #[inline]
    pub fn apply(self, rgb: [f32; 3]) -> [f32; 3] {
        if rgb.iter().any(|value| !value.is_finite()) {
            return rgb;
        }
        let gamma = self.resolved_current_gamma;
        let same_gamut = self.resolved_current_gamut == self.resolved_limiting_gamut;
        match gamma {
            GamutLimiterResolvedGamma::Rec2100Hlg => {
                // HLG's OOTF is not separable per channel: encode the target
                // linear light, clamp the code to [0, 1], then decode the
                // clamped code again.
                if same_gamut {
                    return rgb.map(clamp_code);
                }
                let mut linear = gamma.decode_rgb(rgb);
                if let Some(matrix) = self.current_to_working {
                    linear = mul3(matrix, linear);
                }
                if let Some(matrix) = self.working_to_limit {
                    linear = mul3(matrix, linear);
                }
                let target_code = gamma.encode_rgb(linear).map(clamp_code);
                linear = gamma.decode_rgb(target_code);
                if let Some(matrix) = self.limit_to_working {
                    linear = mul3(matrix, linear);
                }
                if let Some(matrix) = self.working_to_current {
                    linear = mul3(matrix, linear);
                }
                gamma.encode_rgb(linear)
            }
            GamutLimiterResolvedGamma::Cmt02(cmt_gamma) => {
                // Frozen legacy family: unchanged decode -> clamp target linear
                // `[0, 1]` -> encode path, kept bit-identical to HEAD.
                let decoded = rgb.map(|value| decode_transfer(value, cmt_gamma));
                let limited = if same_gamut {
                    decoded.map(clamp_target)
                } else {
                    let mut linear = decoded;
                    if let Some(matrix) = self.current_to_working {
                        linear = mul3(matrix, linear);
                    }
                    if let Some(matrix) = self.working_to_limit {
                        linear = mul3(matrix, linear);
                    }
                    linear = linear.map(clamp_target);
                    if let Some(matrix) = self.limit_to_working {
                        linear = mul3(matrix, linear);
                    }
                    if let Some(matrix) = self.working_to_current {
                        linear = mul3(matrix, linear);
                    }
                    linear
                };
                limited.map(|value| encode_transfer(value, cmt_gamma))
            }
            _ => {
                // Stage A/B1 separable gammas: clamp the target linear cube to
                // the bounds that are equivalent to encoded code [0, 1].
                let decoded = gamma.decode_rgb(rgb);
                let limited = if same_gamut {
                    decoded.map(|value| clamp_bounds(value, self.clip_bounds))
                } else {
                    let mut linear = decoded;
                    if let Some(matrix) = self.current_to_working {
                        linear = mul3(matrix, linear);
                    }
                    if let Some(matrix) = self.working_to_limit {
                        linear = mul3(matrix, linear);
                    }
                    linear = linear.map(|value| clamp_bounds(value, self.clip_bounds));
                    if let Some(matrix) = self.limit_to_working {
                        linear = mul3(matrix, linear);
                    }
                    if let Some(matrix) = self.working_to_current {
                        linear = mul3(matrix, linear);
                    }
                    linear
                };
                gamma.encode_rgb(limited)
            }
        }
    }
}

/// Maps the scene-linear working space to its primaries/white identity.
const fn working_color_space_to_gamut_space(
    working_color_space: WorkingColorSpace,
) -> GamutLimiterResolvedGamut {
    GamutLimiterResolvedGamut::Cmt02(match working_color_space {
        WorkingColorSpace::LinearRec709 => ColorSpaceTransformSpace::Rec709,
        WorkingColorSpace::LinearRec2020 => ColorSpaceTransformSpace::Rec2020,
        WorkingColorSpace::LinearP3D65 => ColorSpaceTransformSpace::P3D65,
        WorkingColorSpace::AcesCg => ColorSpaceTransformSpace::AcesAp1,
    })
}

/// Composes the row-major `A -> B` primaries matrix exactly like CMT-02:
/// `xyz_to_rgb(B) * [CAT02(A.white, B.white) *] rgb_to_xyz(A)`. `None` when
/// both ends are the same primaries identity.
fn gamut_matrix(from: GamutLimiterResolvedGamut, to: GamutLimiterResolvedGamut) -> Option<Matrix3> {
    if from == to {
        return None;
    }
    let rgb_to_xyz = from.rgb_to_xyz();
    let xyz = if from.white() != to.white() {
        matrix3_mul(cat02_matrix(from.white(), to.white()), rgb_to_xyz)
    } else {
        rgb_to_xyz
    };
    Some(matrix3_mul(to.xyz_to_rgb(), xyz))
}

/// Hard-clips one legacy SDR target linear channel to `[0, 1]`.
///
/// A finite huge input can overflow opposing matrix terms to NaN; mapping that
/// undefined value to the lower boundary keeps finite input finite instead of
/// propagating NaN out of the clamp.
#[inline]
fn clamp_target(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

/// Hard-clips one Stage A/B1 separable target linear channel to the bounds
/// that equal the encoded code domain `[0, 1]`. A NaN from an overflowing
/// finite input maps to the lower boundary, matching the legacy clamp rule.
#[inline]
fn clamp_bounds(value: f32, bounds: (f32, f32)) -> f32 {
    if value.is_nan() {
        bounds.0
    } else {
        value.clamp(bounds.0, bounds.1)
    }
}

/// Clamps one encoded target code channel to `[0, 1]`; NaN maps to the lower
/// boundary so finite inputs can never leak a NaN out of the HLG code clamp.
#[inline]
fn clamp_code(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

/// Row-major 3x3 matrix times a column vector.
#[inline]
fn mul3(matrix: Matrix3, value: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|row| {
        matrix[row][0] * value[0] + matrix[row][1] * value[1] + matrix[row][2] * value[2]
    })
}

/// Evaluates a Gamut Compression node at `time`.
///
/// Returns `Ok(None)` for the frozen legacy amount-only dialect (the caller
/// keeps the old amount path). A v2 node returns the compiled grade; the
/// legacy `amount` is never read in that dialect. Every menu is evaluated at
/// the exact authored time and must be a supported enum option; a missing,
/// mistyped or unknown value is a typed error and never falls back to defaults.
///
/// # Errors
///
/// Propagates structural/dialect errors from [`gamut_limiter_dialect`] and
/// per-menu [`GamutLimiterError::WrongType`] / [`GamutLimiterError::UnknownOption`].
pub fn gamut_limiter_grade_from_node(
    effect: &EffectNode,
    time: TimelineTime,
    working_color_space: WorkingColorSpace,
) -> Result<Option<GamutLimiterGrade>, GamutLimiterError> {
    if gamut_limiter_dialect(effect)? == GamutLimiterDialect::Legacy {
        return Ok(None);
    }
    let menu_key = |parameter: &'static str| match effect
        .evaluate_parameter(&gamut_compression_parameter_id(parameter), time)
    {
        Some(PropertyValue::Enum(key)) => Ok(key),
        Some(_) => Err(GamutLimiterError::WrongType { parameter }),
        None => Err(GamutLimiterError::MissingParameter { parameter }),
    };
    let current_gamut_key = menu_key("current_gamut")?;
    let current_gamut = GamutLimiterGamut::from_key(&current_gamut_key).ok_or(
        GamutLimiterError::UnknownOption { parameter: "current_gamut", key: current_gamut_key },
    )?;
    let current_gamma_key = menu_key("current_gamma")?;
    let current_gamma = GamutLimiterGamma::from_key(&current_gamma_key).ok_or(
        GamutLimiterError::UnknownOption { parameter: "current_gamma", key: current_gamma_key },
    )?;
    let limiting_gamut_key = menu_key("limiting_gamut")?;
    let limiting_gamut = GamutLimiterGamut::from_key(&limiting_gamut_key).ok_or(
        GamutLimiterError::UnknownOption {
            parameter: "limiting_gamut",
            key: limiting_gamut_key,
        },
    )?;
    Ok(Some(GamutLimiterGrade::new(
        GamutLimiterParameters::new(current_gamut, current_gamma, limiting_gamut),
        working_color_space,
    )))
}

/// Keeps Gamut Limiter v2 authoring errors parameter-named when the generic
/// property-schema gate rejects a tampered or reopened node first. Legacy bags
/// return `None` here and keep the generic legacy validation message.
pub(crate) fn authored_validation_reason(effect: &EffectNode) -> Option<String> {
    if effect.effect_type != EffectType::GamutCompression {
        return None;
    }
    if let Some(reason) = frozen_menu_option_violation(effect) {
        return Some(reason);
    }
    gamut_limiter_grade_from_node(effect, TimelineTime::ZERO, WorkingColorSpace::LinearRec709)
        .err()
        .map(|error| error.to_string())
}

/// The accepted frozen CMT-08 menu schema generations, in menu order
/// (`current_gamut`, `current_gamma`, `limiting_gamut`). Each newer fresh menu
/// only appends options, so an older generation is the current enum option
/// list truncated to these counts. `prepared.rs` accepts a complete all-old
/// generation or the complete fresh generation; mixed generations fail closed.
pub(crate) const GAMUT_LIMITER_FROZEN_MENU_GENERATIONS: [(&str, [usize; 3]); 2] =
    [("v2.0", [8, 7, 8]), ("Stage A", [9, 12, 9])];

/// Checks the CMT-08 frozen-schema membership rule for both accepted frozen
/// generations: a bag whose three menu schemas are the v2.0 8/7/8 prefix or
/// the Stage A 9/12/9 prefix may only store option keys from that generation.
/// The generic property-value validation already rejects a new key against its
/// stored old option list; this helper gives the prepared gate a
/// parameter-named frozen-schema reason and keeps the membership rule explicit
/// before the schema-generation checks in `prepared.rs`.
pub(crate) fn frozen_menu_option_violation(effect: &EffectNode) -> Option<String> {
    if effect.effect_type != EffectType::GamutCompression {
        return None;
    }
    let gamut_keys = GamutLimiterGamut::ALL.map(GamutLimiterGamut::as_key);
    let gamma_keys = GamutLimiterGamma::ALL.map(GamutLimiterGamma::as_key);
    let menus = ["current_gamut", "current_gamma", "limiting_gamut"];
    let fresh_keys: [&[&str]; 3] = [&gamut_keys, &gamma_keys, &gamut_keys];
    for (generation, old_counts) in GAMUT_LIMITER_FROZEN_MENU_GENERATIONS {
        for menu_index in 0..menus.len() {
            let parameter = menus[menu_index];
            let old_count = old_counts[menu_index];
            let parameter_id = gamut_compression_parameter_id(parameter);
            let Some((_, property)) = effect
                .properties
                .iter()
                .find(|(_, property)| property.descriptor.parameter_id() == &parameter_id)
            else {
                continue;
            };
            let schema = &property.descriptor.schema;
            if schema.enum_options.len() != old_count
                || !schema
                    .enum_options
                    .iter()
                    .zip(fresh_keys[menu_index])
                    .all(|(option, key)| option.key == *key)
            {
                continue;
            }
            let Some(PropertyValue::Enum(key)) =
                effect.evaluate_parameter(&parameter_id, TimelineTime::ZERO)
            else {
                continue;
            };
            if !schema.enum_options.iter().any(|option| option.key == key) {
                return Some(format!(
                    "Gamut Limiter {generation} menu `{parameter_id}` stores `{key}`, which is an unknown menu option not available in the frozen {generation} menu schema"
                ));
            }
        }
    }
    None
}

/// Independent CPU reference frame entry: applies one compiled grade in place.
///
/// Returns `false` without writing when the dimensions are zero, overflowed or
/// do not match the pixel buffer. Otherwise returns `true`. Pixels whose
/// clamped alpha has positive coverage are processed; transparent hidden RGB
/// and every alpha value are left untouched (straight-alpha discipline).
pub fn gamut_limiter_frame_f32(
    pixels: &mut [[f32; 4]],
    width: u32,
    height: u32,
    grade: &GamutLimiterGrade,
) -> bool {
    let Some(expected) = usize::try_from(width).ok().and_then(|width| {
        usize::try_from(height).ok().and_then(|height| width.checked_mul(height))
    }) else {
        return false;
    };
    if expected == 0 || pixels.len() != expected {
        return false;
    }
    for pixel in pixels.iter_mut() {
        if !has_positive_coverage(pixel[3].clamp(0.0, 1.0)) {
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

    fn grade(parameters: GamutLimiterParameters, working: WorkingColorSpace) -> GamutLimiterGrade {
        GamutLimiterGrade::new(parameters, working)
    }

    fn linear(current: GamutLimiterGamut, limiting: GamutLimiterGamut) -> GamutLimiterParameters {
        GamutLimiterParameters::new(current, GamutLimiterGamma::Linear, limiting)
    }

    fn assert_rgb_near(actual: [f32; 3], expected: [f32; 3], epsilon: f32) {
        for channel in 0..3 {
            assert!(
                (actual[channel] - expected[channel]).abs() <= epsilon,
                "channel {channel}: actual={} expected={}",
                actual[channel],
                expected[channel]
            );
        }
    }

    #[test]
    fn gamut_limiter_uniform_preserves_all_ordered_matrix_rows_and_clamps() {
        for space in [
            WorkingColorSpace::LinearRec709,
            WorkingColorSpace::LinearRec2020,
            WorkingColorSpace::LinearP3D65,
            WorkingColorSpace::AcesCg,
        ] {
            for current in GamutLimiterGamut::ALL {
                for limiting in GamutLimiterGamut::ALL {
                    for (tag, gamma) in GamutLimiterGamma::ALL.into_iter().enumerate() {
                        let grade =
                            grade(GamutLimiterParameters::new(current, gamma, limiting), space);
                        let cells = grade.gpu_controls();
                        let (low, high) = gamma.resolve().clip_bounds();
                        assert_eq!(cells[0][0], tag as f32);
                        assert_eq!(cells[0][2..], [low, high]);
                        let mask = cells[0][1] as u8;
                        for (index, matrix) in [
                            grade.current_to_working,
                            grade.working_to_limit,
                            grade.limit_to_working,
                            grade.working_to_current,
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            assert_eq!(mask & (1 << index) != 0, matrix.is_some());
                            let expected = matrix.unwrap_or([[0.; 3]; 3]);
                            for (row, values) in expected.iter().enumerate() {
                                assert_eq!(&cells[1 + index * 3 + row][..3], values);
                            }
                        }
                        assert_eq!(mask == 0, current.resolve(space) == limiting.resolve(space));
                    }
                }
            }
        }
    }

    #[test]
    fn gamut_limiter_transfer_padding_reconstructs_scalar_curves_at_the_knee() {
        for tag in [8, 9, 12, 13] {
            let gamma = GamutLimiterGamma::ALL[tag];
            let grade = grade(
                GamutLimiterParameters::new(
                    GamutLimiterGamut::Rec709,
                    gamma,
                    GamutLimiterGamut::Rec2020,
                ),
                WorkingColorSpace::AcesCg,
            );
            let cells = grade.gpu_controls();
            let [a, b, c, d, e] = std::array::from_fn(|i| {
                f64::from(cells[1 + 2 * i][3]) + f64::from(cells[2 + 2 * i][3])
            });
            let cut = cells[11][3];
            for sample in [
                -0.125,
                0.,
                cut.next_down(),
                cut,
                cut.next_up(),
                0.5,
                1.,
                2.5,
            ] {
                let v = f64::from(sample);
                let decoded = if sample <= cut {
                    (v - b) / a
                } else {
                    (v * c + d).exp2() + e
                };
                let reference = gamma.resolve().decode_rgb([sample; 3])[0];
                assert_eq!(decoded as f32, reference, "{gamma:?} at {sample}");
            }
        }
    }

    #[test]
    fn menus_restore_their_documented_keys_defaults_and_order() {
        assert_eq!(GamutLimiterGamut::DEFAULT, GamutLimiterGamut::Timeline);
        assert_eq!(GamutLimiterGamma::DEFAULT, GamutLimiterGamma::Timeline);
        assert_eq!(
            GamutLimiterGamut::ALL.map(GamutLimiterGamut::as_key),
            [
                "timeline",
                "rec709",
                "srgb",
                "p3d65",
                "p3dci",
                "rec2020",
                "aces_ap1",
                "aces_ap0",
                "davinci_wide_gamut",
                "arri_wide_gamut3",
                "arri_wide_gamut4",
            ]
        );
        assert_eq!(
            GamutLimiterGamma::ALL.map(GamutLimiterGamma::as_key),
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
                "davinci_intermediate",
                "st2084",
                "rec2100_hlg",
                "arri_logc3",
                "arri_logc4",
            ]
        );
        for (tag, gamut) in GamutLimiterGamut::ALL.into_iter().enumerate() {
            assert_eq!(gamut.as_u8() as usize, tag);
            assert_eq!(GamutLimiterGamut::from_key(gamut.as_key()), Some(gamut));
            assert!(!gamut.caption().is_empty());
        }
        for (tag, gamma) in GamutLimiterGamma::ALL.into_iter().enumerate() {
            assert_eq!(gamma.as_u8() as usize, tag);
            assert_eq!(GamutLimiterGamma::from_key(gamma.as_key()), Some(gamma));
            assert!(!gamma.caption().is_empty());
        }
        assert_eq!(GamutLimiterGamut::from_key("auto"), None);
        assert_eq!(GamutLimiterGamut::from_key("dwg"), None);
        assert_eq!(GamutLimiterGamut::from_key("p3d60"), None);
        assert_eq!(GamutLimiterGamut::from_key("awg3"), None);
        assert_eq!(GamutLimiterGamma::from_key("pq"), None);
        assert_eq!(GamutLimiterGamma::from_key("aces_cc"), None);
        assert_eq!(GamutLimiterGamma::from_key("arib_std_b67"), None);
        assert_eq!(GamutLimiterGamma::from_key("logc3"), None);
        assert_eq!(
            GamutLimiterParameters::default(),
            GamutLimiterParameters::documented_defaults()
        );
        assert_eq!(
            GamutLimiterParameters::default(),
            GamutLimiterParameters::new(
                GamutLimiterGamut::Timeline,
                GamutLimiterGamma::Timeline,
                GamutLimiterGamut::Timeline
            )
        );
    }

    #[test]
    fn timeline_resolves_to_working_primaries_and_linear() {
        for (working, expected) in [
            (
                WorkingColorSpace::LinearRec709,
                GamutLimiterResolvedGamut::Cmt02(ColorSpaceTransformSpace::Rec709),
            ),
            (
                WorkingColorSpace::LinearRec2020,
                GamutLimiterResolvedGamut::Cmt02(ColorSpaceTransformSpace::Rec2020),
            ),
            (
                WorkingColorSpace::LinearP3D65,
                GamutLimiterResolvedGamut::Cmt02(ColorSpaceTransformSpace::P3D65),
            ),
            (
                WorkingColorSpace::AcesCg,
                GamutLimiterResolvedGamut::Cmt02(ColorSpaceTransformSpace::AcesAp1),
            ),
        ] {
            assert_eq!(GamutLimiterGamut::Timeline.resolve(working), expected);
        }
        for gamut in [
            GamutLimiterGamut::Rec709,
            GamutLimiterGamut::Srgb,
            GamutLimiterGamut::P3D65,
            GamutLimiterGamut::P3Dci,
            GamutLimiterGamut::Rec2020,
            GamutLimiterGamut::AcesAp1,
            GamutLimiterGamut::AcesAp0,
        ] {
            assert_eq!(
                gamut.resolve(WorkingColorSpace::LinearRec709),
                GamutLimiterResolvedGamut::Cmt02(
                    ColorSpaceTransformSpace::from_key(gamut.as_key())
                        .expect("existing CMT-02 gamut")
                )
            );
        }
        assert_eq!(
            GamutLimiterGamut::DavinciWideGamut.resolve(WorkingColorSpace::LinearRec709),
            GamutLimiterResolvedGamut::DavinciWideGamut
        );
        assert_eq!(
            GamutLimiterGamut::ArriWideGamut3.resolve(WorkingColorSpace::LinearRec709),
            GamutLimiterResolvedGamut::ArriWideGamut3
        );
        assert_eq!(
            GamutLimiterGamut::ArriWideGamut4.resolve(WorkingColorSpace::LinearRec709),
            GamutLimiterResolvedGamut::ArriWideGamut4
        );
        for gamma in GamutLimiterGamma::ALL {
            let expected = match gamma {
                GamutLimiterGamma::Timeline | GamutLimiterGamma::Linear => {
                    GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Linear)
                }
                GamutLimiterGamma::Srgb => {
                    GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Srgb)
                }
                GamutLimiterGamma::Rec709 => {
                    GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Rec709)
                }
                GamutLimiterGamma::Gamma22 => {
                    GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Gamma22)
                }
                GamutLimiterGamma::Gamma24 => {
                    GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Gamma24)
                }
                GamutLimiterGamma::Gamma26 => {
                    GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Gamma26)
                }
                GamutLimiterGamma::Gamma25 => GamutLimiterResolvedGamma::Gamma25,
                GamutLimiterGamma::Acescct => GamutLimiterResolvedGamma::Acescct,
                GamutLimiterGamma::DavinciIntermediate => {
                    GamutLimiterResolvedGamma::DavinciIntermediate
                }
                GamutLimiterGamma::St2084 => GamutLimiterResolvedGamma::St2084,
                GamutLimiterGamma::Rec2100Hlg => GamutLimiterResolvedGamma::Rec2100Hlg,
                GamutLimiterGamma::ArriLogc3 => GamutLimiterResolvedGamma::ArriLogc3,
                GamutLimiterGamma::ArriLogc4 => GamutLimiterResolvedGamma::ArriLogc4,
            };
            assert_eq!(gamma.resolve(), expected);
        }
        let default = grade(
            GamutLimiterParameters::default(),
            WorkingColorSpace::LinearRec709,
        );
        assert_eq!(
            default.resolved_current_gamut(),
            GamutLimiterResolvedGamut::Cmt02(ColorSpaceTransformSpace::Rec709)
        );
        assert_eq!(
            default.resolved_current_gamma(),
            GamutLimiterResolvedGamma::Cmt02(ColorSpaceTransformGamma::Linear)
        );
        assert_eq!(
            default.resolved_limiting_gamut(),
            GamutLimiterResolvedGamut::Cmt02(ColorSpaceTransformSpace::Rec709)
        );
        assert_eq!(default.clip_bounds(), (0.0, 1.0));
        assert!(!default.encoded_clamp());
        assert_eq!(default.estimated_cost(), 2);
    }

    #[test]
    fn default_working_timeline_is_an_exact_channel_clamp() {
        for working in [
            WorkingColorSpace::LinearRec709,
            WorkingColorSpace::LinearRec2020,
            WorkingColorSpace::LinearP3D65,
            WorkingColorSpace::AcesCg,
        ] {
            let default = grade(GamutLimiterParameters::default(), working);
            assert_eq!(
                default.apply([1.25, -0.1, 0.5]),
                [1.0, 0.0, 0.5],
                "{working:?} clamps out-of-range channels"
            );
            for in_range in [[0.5, 0.25, 0.1], [0.0, 0.0, 0.0], [1.0, 1.0, 1.0]] {
                assert_eq!(
                    default.apply(in_range),
                    in_range,
                    "{working:?} leaves in-range values bit-identical"
                );
            }
        }
    }

    #[test]
    fn rec2020_green_clamped_for_p3d65_matches_the_clean_room_reference() {
        let limiter = grade(
            linear(GamutLimiterGamut::Timeline, GamutLimiterGamut::P3D65),
            WorkingColorSpace::LinearRec2020,
        );
        assert_rgb_near(
            limiter.apply([0.0, 1.0, 0.0]),
            [0.198_597, 0.941_777, 0.017_602],
            1.0e-4,
        );
        // The same pair compiles identically when the working space is Rec.709.
        let explicit = grade(
            linear(GamutLimiterGamut::Rec2020, GamutLimiterGamut::P3D65),
            WorkingColorSpace::LinearRec709,
        );
        assert_rgb_near(
            explicit.apply([0.0, 1.0, 0.0]),
            [0.198_597, 0.941_777, 0.017_602],
            1.0e-4,
        );
    }

    #[test]
    fn in_cube_targets_survive_the_gamut_round_trip() {
        let samples = [
            [0.1, 0.2, 0.3],
            [0.8, 0.2, 0.1],
            [0.0, 1.0, 0.0],
            [0.5, 0.5, 0.5],
            [0.2, 0.8, 0.4],
        ];
        let pairs = [
            (GamutLimiterGamut::P3D65, GamutLimiterGamut::Rec2020),
            (GamutLimiterGamut::Rec709, GamutLimiterGamut::Rec2020),
            (GamutLimiterGamut::P3D65, GamutLimiterGamut::AcesAp1),
            (GamutLimiterGamut::Rec709, GamutLimiterGamut::AcesAp0),
            (GamutLimiterGamut::AcesAp1, GamutLimiterGamut::AcesAp0),
        ];
        for (current, limiting) in pairs {
            let grade = grade(linear(current, limiting), WorkingColorSpace::LinearRec709);
            for sample in samples {
                let output = grade.apply(sample);
                assert_rgb_near(output, sample, 2.0e-5);
            }
        }
    }

    #[test]
    fn white_point_adaptation_keeps_neutrals_neutral() {
        for limiting in [
            GamutLimiterGamut::P3Dci,
            GamutLimiterGamut::AcesAp1,
            GamutLimiterGamut::AcesAp0,
        ] {
            let grade = grade(
                linear(GamutLimiterGamut::Rec709, limiting),
                WorkingColorSpace::LinearRec709,
            );
            for neutral in [[0.18, 0.18, 0.18], [0.5, 0.5, 0.5]] {
                assert_rgb_near(grade.apply(neutral), neutral, 2.0e-5);
            }
        }
        // P3-DCI as the current gamut also keeps a neutral neutral.
        let p3dci = grade(
            linear(GamutLimiterGamut::P3Dci, GamutLimiterGamut::Rec709),
            WorkingColorSpace::LinearRec709,
        );
        assert_rgb_near(p3dci.apply([0.5; 3]), [0.5; 3], 2.0e-5);
    }

    #[test]
    fn transfer_round_trips_in_range_and_clamps_linear_light() {
        for gamma in GamutLimiterGamma::ALL {
            let grade = grade(
                GamutLimiterParameters::new(
                    GamutLimiterGamut::Rec709,
                    gamma,
                    GamutLimiterGamut::Rec709,
                ),
                WorkingColorSpace::LinearRec709,
            );
            for encoded in [0.0, 0.02, 0.18, 0.5, 0.8, 1.0] {
                let output = grade.apply([encoded; 3]);
                for channel in output {
                    assert!(
                        (channel - encoded).abs() <= 1.0e-6,
                        "{gamma:?} round trip of {encoded}: {channel}"
                    );
                }
            }
            // Decode then clamp then re-encode: negatives and >1 land on 0/1.
            let clamped = grade.apply([-0.2, 2.0, 0.5]);
            assert_rgb_near(clamped, [0.0, 1.0, 0.5], 1.0e-6);
        }
    }

    #[test]
    fn non_finite_rgb_is_returned_unchanged() {
        let grade = grade(
            linear(GamutLimiterGamut::Rec2020, GamutLimiterGamut::P3D65),
            WorkingColorSpace::LinearRec709,
        );
        for input in [
            [f32::NAN, 0.2, 0.3],
            [0.2, f32::INFINITY, 0.3],
            [0.2, 0.3, f32::NEG_INFINITY],
        ] {
            let output = grade.apply(input);
            for channel in 0..3 {
                assert_eq!(output[channel].to_bits(), input[channel].to_bits());
            }
        }
    }

    #[test]
    fn frame_entry_gates_alpha_and_rejects_bad_dimensions() {
        let grade = grade(
            GamutLimiterParameters::default(),
            WorkingColorSpace::LinearRec709,
        );
        let mut pixels = vec![
            [1.25, -0.1, 0.5, 0.0],
            [1.25, -0.1, 0.5, -0.25],
            [1.25, -0.1, 0.5, 0.25],
            [0.5, 0.25, 0.1, 1.0],
        ];
        assert!(gamut_limiter_frame_f32(&mut pixels, 2, 2, &grade));
        assert_eq!(pixels[0], [1.25, -0.1, 0.5, 0.0]);
        assert_eq!(pixels[1], [1.25, -0.1, 0.5, -0.25]);
        assert_eq!(pixels[2], [1.0, 0.0, 0.5, 0.25]);
        assert_eq!(pixels[3], [0.5, 0.25, 0.1, 1.0]);

        let untouched = pixels.clone();
        for (width, height) in [(0, 0), (1, 3), (u32::MAX, u32::MAX), (2, 3)] {
            assert!(!gamut_limiter_frame_f32(&mut pixels, width, height, &grade));
            assert_eq!(pixels, untouched);
        }
    }

    #[test]
    fn hash_state_tracks_only_the_effective_menus_and_working_space() {
        use std::collections::BTreeSet;
        use std::hash::Hasher;

        #[derive(Default)]
        struct Recorder {
            bytes: Vec<u8>,
        }
        impl Hasher for Recorder {
            fn finish(&self) -> u64 {
                0
            }
            fn write(&mut self, bytes: &[u8]) {
                self.bytes.extend_from_slice(bytes);
            }
        }
        let digest = |grade: GamutLimiterGrade| {
            let mut hasher = Recorder::default();
            grade.hash_state(&mut hasher);
            hasher.bytes
        };
        let base = grade(
            GamutLimiterParameters::default(),
            WorkingColorSpace::LinearRec709,
        );
        let baseline = digest(base);
        let mut digests = BTreeSet::from([baseline.clone()]);
        for changed in [
            grade(
                linear(GamutLimiterGamut::Rec709, GamutLimiterGamut::Timeline),
                WorkingColorSpace::LinearRec709,
            ),
            grade(
                GamutLimiterParameters::new(
                    GamutLimiterGamut::Timeline,
                    GamutLimiterGamma::Srgb,
                    GamutLimiterGamut::Timeline,
                ),
                WorkingColorSpace::LinearRec709,
            ),
            grade(
                linear(GamutLimiterGamut::Timeline, GamutLimiterGamut::Rec2020),
                WorkingColorSpace::LinearRec709,
            ),
            grade(
                linear(
                    GamutLimiterGamut::ArriWideGamut3,
                    GamutLimiterGamut::Timeline,
                ),
                WorkingColorSpace::LinearRec709,
            ),
            grade(
                linear(
                    GamutLimiterGamut::Timeline,
                    GamutLimiterGamut::ArriWideGamut4,
                ),
                WorkingColorSpace::LinearRec709,
            ),
            grade(
                GamutLimiterParameters::new(
                    GamutLimiterGamut::Timeline,
                    GamutLimiterGamma::ArriLogc3,
                    GamutLimiterGamut::Timeline,
                ),
                WorkingColorSpace::LinearRec709,
            ),
            grade(
                GamutLimiterParameters::new(
                    GamutLimiterGamut::Timeline,
                    GamutLimiterGamma::ArriLogc4,
                    GamutLimiterGamut::Timeline,
                ),
                WorkingColorSpace::LinearRec709,
            ),
            grade(
                GamutLimiterParameters::default(),
                WorkingColorSpace::LinearRec2020,
            ),
        ] {
            let bytes = digest(changed);
            assert!(
                digests.insert(bytes),
                "each effective change must alter the hash bytes"
            );
        }
        assert_eq!(digest(base), baseline, "hash state is deterministic");
    }
}
