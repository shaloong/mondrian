//! Shared scene-linear working transfer and explicit source encodings for gamut operators.
use crate::color_space_transform::{
    decode_transfer, encode_transfer, signed_pow, ColorSpaceTransformGamma,
};

#[inline]
pub(crate) fn clamp_code(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

/// Timeline selects linear light because the working buffer precedes display encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GamutTransfer {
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
    /// A pure 2.5 power curve.
    Gamma25,
    /// The ACEScct log transfer function.
    Acescct,
    /// The DaVinci Intermediate log transfer function.
    DavinciIntermediate,
    /// The SMPTE ST 2084 Perceptual Quantizer EOTF.
    St2084,
    /// The ITU-R BT.2100 Rec.2100 HLG OETF/OOTF.
    Rec2100Hlg,
    /// The ARRI LogC3 (EI 800) log transfer function.
    ArriLogc3,
    /// The ARRI LogC4 log transfer function.
    ArriLogc4,
}

impl GamutTransfer {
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
    pub const fn resolve(self) -> ResolvedGamutTransfer {
        match self {
            Self::Timeline | Self::Linear => {
                ResolvedGamutTransfer::Cmt02(ColorSpaceTransformGamma::Linear)
            }
            Self::Srgb => ResolvedGamutTransfer::Cmt02(ColorSpaceTransformGamma::Srgb),
            Self::Rec709 => ResolvedGamutTransfer::Cmt02(ColorSpaceTransformGamma::Rec709),
            Self::Gamma22 => ResolvedGamutTransfer::Cmt02(ColorSpaceTransformGamma::Gamma22),
            Self::Gamma24 => ResolvedGamutTransfer::Cmt02(ColorSpaceTransformGamma::Gamma24),
            Self::Gamma26 => ResolvedGamutTransfer::Cmt02(ColorSpaceTransformGamma::Gamma26),
            Self::Gamma25 => ResolvedGamutTransfer::Gamma25,
            Self::Acescct => ResolvedGamutTransfer::Acescct,
            Self::DavinciIntermediate => ResolvedGamutTransfer::DavinciIntermediate,
            Self::St2084 => ResolvedGamutTransfer::St2084,
            Self::Rec2100Hlg => ResolvedGamutTransfer::Rec2100Hlg,
            Self::ArriLogc3 => ResolvedGamutTransfer::ArriLogc3,
            Self::ArriLogc4 => ResolvedGamutTransfer::ArriLogc4,
        }
    }
}

/// A `current_gamma` selection resolved to its transfer function, including the
/// five Stage A clean-room curves and the two Stage B1 ARRI log curves that are
/// not part of the CMT-02 gamma enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResolvedGamutTransfer {
    /// One of the existing CMT-02 transfer functions (the frozen SDR set).
    Cmt02(ColorSpaceTransformGamma),
    /// A pure 2.5 power curve with signed extension.
    Gamma25,
    /// The ACEScct log transfer function.
    Acescct,
    /// The DaVinci Intermediate log transfer function.
    DavinciIntermediate,
    /// The SMPTE ST 2084 Perceptual Quantizer EOTF.
    St2084,
    /// The ITU-R BT.2100 Rec.2100 HLG OETF/OOTF.
    Rec2100Hlg,
    /// The ARRI LogC3 (EI 800) log transfer function.
    ArriLogc3,
    /// The ARRI LogC4 log transfer function.
    ArriLogc4,
}

impl ResolvedGamutTransfer {
    /// Decodes one RGB sample from the current gamma into scene-linear light.
    pub(crate) fn decode_rgb(self, rgb: [f32; 3]) -> [f32; 3] {
        match self {
            Self::Cmt02(gamma) => rgb.map(|value| decode_transfer(value, gamma)),
            // powf can round x^(5/2) differently across libm implementations.
            // Preserve the exact f32 square in f64 and round only after the
            // root factor. A one-ulp deviation survives gamut cancellation.
            Self::Gamma25 => rgb.map(|value| {
                let x = f64::from(value);
                ((x * x * x.abs().sqrt()) as f32).copysign(value)
            }),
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
            Self::Gamma25 => (0.0, 1.0),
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

impl GamutTransfer {
    pub(crate) const fn gpu_tag(self) -> u8 {
        match self.resolve() {
            ResolvedGamutTransfer::Cmt02(curve) => curve.as_u8(),
            _ => self.as_u8(),
        }
    }

    /// Linear toe (a,b), exponential branch (c,d,e) and code/linear cutoffs.
    /// Only separable log encodings require this point-pass payload.
    pub fn gpu_log_curve(self) -> Option<([f32; 4], [f32; 3])> {
        if self == Self::Rec2100Hlg {
            return None;
        }
        let ([a, b, c, d, e], [code, linear]) = self.transfer_coefficients()?;
        Some((
            [a, b, c, d].map(|x| x as f32),
            [e as f32, floor_f32(code), floor_f32(linear)],
        ))
    }
    // Separable log curves have a linear toe encoded by a*x+b, and decode
    // above the knee as exp2(c*code+d)+e. HLG instead carries its three
    // curve coefficients and two independent luma weights.
    pub(crate) fn transfer_coefficients(self) -> Option<([f64; 5], [f64; 2])> {
        match self {
            Self::Acescct => Some((
                [
                    ACESCCT_LINEAR_SLOPE,
                    ACESCCT_LINEAR_OFFSET,
                    ACESCCT_LOG_SCALE,
                    -ACESCCT_LOG_OFFSET,
                    0.,
                ],
                [ACESCCT_CODE_CUT, ACESCCT_LINEAR_CUT],
            )),
            Self::DavinciIntermediate => Some((
                [
                    INTERMEDIATE_M,
                    0.,
                    1. / INTERMEDIATE_C,
                    -INTERMEDIATE_B,
                    -INTERMEDIATE_A,
                ],
                [INTERMEDIATE_LOG_CUT, INTERMEDIATE_LINEAR_CUT],
            )),
            Self::Rec2100Hlg => Some((
                [
                    REC2100_HLG_A,
                    REC2100_HLG_B,
                    REC2100_HLG_C,
                    REC2100_HLG_RED,
                    REC2100_HLG_GREEN,
                ],
                [0.; 2],
            )),
            Self::ArriLogc3 => {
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
            Self::ArriLogc4 => {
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
}
pub(crate) fn floor_f32(value: f64) -> f32 {
    let nearest = value as f32;
    if f64::from(nearest) > value {
        nearest.next_down()
    } else {
        nearest
    }
}
