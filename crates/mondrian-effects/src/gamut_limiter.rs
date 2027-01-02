//! The Gamut Limiter decodes the input transfer, changes primaries, clips
//! in the limiting gamut and returns to the input encoding. The three
//! timeline selections default to the working primaries and linear transfer.
//! With these defaults the operator clips scene RGB to the unit cube.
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
//! the pixel pipeline, matrices and op storage stay f32. Gamma 2.5 decodes
//! using a signed square times a square root with an f64 intermediate.

use std::hash::{Hash, Hasher};

use mondrian_core::{PropertyValue, TimelineTime, WorkingColorSpace};

#[cfg(test)]
use crate::color_space_transform::ColorSpaceTransformGamma;
use crate::color_space_transform::{
    cat02_matrix, matrix3_inverse, matrix3_mul, space_rgb_to_xyz, space_xyz_to_rgb,
    ColorSpaceTransformSpace, Matrix3,
};
use crate::coverage::has_positive_coverage;
use crate::gamut_transfer::{clamp_code, floor_f32, GamutTransfer, ResolvedGamutTransfer};
use crate::{EffectNode, EffectType};

/// The stored control names in display and hash order.
pub const GAMUT_LIMITER_PARAMETER_IDS: [&str; 3] =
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

/// The three authored menu selections of a fresh Gamut Limiter node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GamutLimiterParameters {
    /// Input RGB gamut primaries.
    pub current_gamut: GamutLimiterGamut,
    /// Input and output transfer function.
    pub current_gamma: GamutTransfer,
    /// Hard-clip target gamut primaries.
    pub limiting_gamut: GamutLimiterGamut,
}

impl GamutLimiterParameters {
    /// Construct the three menu selections.
    pub const fn new(
        current_gamut: GamutLimiterGamut,
        current_gamma: GamutTransfer,
        limiting_gamut: GamutLimiterGamut,
    ) -> Self {
        Self { current_gamut, current_gamma, limiting_gamut }
    }

    /// The workbook default: `Use timeline` for all three menus.
    pub const fn documented_defaults() -> Self {
        Self {
            current_gamut: GamutLimiterGamut::DEFAULT,
            current_gamma: GamutTransfer::DEFAULT,
            limiting_gamut: GamutLimiterGamut::DEFAULT,
        }
    }
}

impl Default for GamutLimiterParameters {
    fn default() -> Self {
        Self::documented_defaults()
    }
}

/// Why the three Gamut Limiter controls could not be accepted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GamutLimiterError {
    /// Gamut Limiter controls were requested for a different effect type.
    #[error("Gamut Limiter controls may only be evaluated on builtin.gamut_compression")]
    WrongEffectType,
    /// A required menu is absent.
    #[error("Gamut Limiter bag is missing parameter `{parameter}`")]
    MissingParameter {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// Additional properties would be invisible to the grade.
    #[error("Gamut Limiter requires exactly three menu parameters")]
    UnexpectedParameters,
    /// A stored menu must describe the complete current set of options.
    #[error("Gamut Limiter parameter `{parameter}` has an invalid option list")]
    InvalidMenu {
        /// Parameter identifier.
        parameter: &'static str,
    },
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
    resolved_current_gamma: ResolvedGamutTransfer,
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
    pub const fn resolved_current_gamma(&self) -> ResolvedGamutTransfer {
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
        if let Some((coefficients, knees)) = self.parameters.current_gamma.transfer_coefficients() {
            for (pair, value) in cells[1..].chunks_exact_mut(2).zip(coefficients) {
                pair[0][3] = value as f32;
                pair[1][3] = (value - f64::from(pair[0][3])) as f32;
            }
            // Preserve the scalar f64 comparison on each f32 side of a knee.
            for (cell, cut) in cells[11..].iter_mut().zip(knees) {
                cell[3] = floor_f32(cut);
            }
        }
        cells
    }

    /// Planner weight: one decode/clamp/encode pass with up to four matrices.
    pub const fn estimated_cost(&self) -> u32 {
        2
    }

    /// Hashes the canonical effective state: the three menu tags followed by
    /// the working space. Matrices are derived from these choices.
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
        // HLG has a coupled OOTF. In the same gamut its code already is
        // the quantity to clamp, without a lossy decode/encode round trip.
        if same_gamut && self.encoded_clamp {
            return rgb.map(clamp_code);
        }
        let mut linear = gamma.decode_rgb(rgb);
        if !same_gamut {
            if let Some(matrix) = self.current_to_working {
                linear = mul3(matrix, linear);
            }
            if let Some(matrix) = self.working_to_limit {
                linear = mul3(matrix, linear);
            }
        }
        linear = if self.encoded_clamp {
            gamma.decode_rgb(gamma.encode_rgb(linear).map(clamp_code))
        } else {
            linear.map(|value| clamp_bounds(value, self.clip_bounds))
        };
        if !same_gamut {
            if let Some(matrix) = self.limit_to_working {
                linear = mul3(matrix, linear);
            }
            if let Some(matrix) = self.working_to_current {
                linear = mul3(matrix, linear);
            }
        }
        gamma.encode_rgb(linear)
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

/// Overflow from opposing matrix terms maps to the lower channel bound.
#[inline]
fn clamp_bounds(value: f32, bounds: (f32, f32)) -> f32 {
    if value.is_nan() {
        bounds.0
    } else {
        value.clamp(bounds.0, bounds.1)
    }
}

/// Row-major 3x3 matrix times a column vector.
#[inline]
fn mul3(matrix: Matrix3, value: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|row| {
        matrix[row][0] * value[0] + matrix[row][1] * value[1] + matrix[row][2] * value[2]
    })
}

/// Resolve and validate the three required menus at the given time.
///
/// # Errors
///
/// Returns a typed error for missing, additional or malformed controls.
pub fn gamut_limiter_grade_from_node(
    effect: &EffectNode,
    time: TimelineTime,
    working_color_space: WorkingColorSpace,
) -> Result<GamutLimiterGrade, GamutLimiterError> {
    if effect.effect_type != EffectType::GamutCompression {
        return Err(GamutLimiterError::WrongEffectType);
    }
    if effect.properties.iter().count() > GAMUT_LIMITER_PARAMETER_IDS.len() {
        return Err(GamutLimiterError::UnexpectedParameters);
    }
    let menu_key = |parameter: &'static str| {
        let id = gamut_compression_parameter_id(parameter);
        let property = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.parameter_id() == &id)
            .map(|(_, property)| property)
            .ok_or(GamutLimiterError::MissingParameter { parameter })?;
        let options =
            property.descriptor.schema.enum_options.iter().map(|option| option.key.as_str());
        let valid = if parameter == "current_gamma" {
            options.eq(GamutTransfer::ALL.map(GamutTransfer::as_key))
        } else {
            options.eq(GamutLimiterGamut::ALL.map(GamutLimiterGamut::as_key))
        };
        if !valid {
            return Err(GamutLimiterError::InvalidMenu { parameter });
        }
        match property.evaluate(time) {
            PropertyValue::Enum(key) => Ok(key),
            _ => Err(GamutLimiterError::WrongType { parameter }),
        }
    };
    let current_gamut_key = menu_key("current_gamut")?;
    let current_gamut = GamutLimiterGamut::from_key(&current_gamut_key).ok_or(
        GamutLimiterError::UnknownOption { parameter: "current_gamut", key: current_gamut_key },
    )?;
    let current_gamma_key = menu_key("current_gamma")?;
    let current_gamma =
        GamutTransfer::from_key(&current_gamma_key).ok_or(GamutLimiterError::UnknownOption {
            parameter: "current_gamma",
            key: current_gamma_key,
        })?;
    let limiting_gamut_key = menu_key("limiting_gamut")?;
    let limiting_gamut = GamutLimiterGamut::from_key(&limiting_gamut_key).ok_or(
        GamutLimiterError::UnknownOption {
            parameter: "limiting_gamut",
            key: limiting_gamut_key,
        },
    )?;
    Ok(GamutLimiterGrade::new(
        GamutLimiterParameters::new(current_gamut, current_gamma, limiting_gamut),
        working_color_space,
    ))
}

/// Keep validation failures parameter-specific when a stored value is invalid.
pub(crate) fn authored_validation_reason(effect: &EffectNode) -> Option<String> {
    if effect.effect_type != EffectType::GamutCompression {
        return None;
    }
    gamut_limiter_grade_from_node(effect, TimelineTime::ZERO, WorkingColorSpace::LinearRec709)
        .err()
        .map(|error| error.to_string())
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
        GamutLimiterParameters::new(current, GamutTransfer::Linear, limiting)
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
                    for (tag, gamma) in GamutTransfer::ALL.into_iter().enumerate() {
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
            let gamma = GamutTransfer::ALL[tag];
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
        assert_eq!(GamutTransfer::DEFAULT, GamutTransfer::Timeline);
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
            GamutTransfer::ALL.map(GamutTransfer::as_key),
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
        for (tag, gamma) in GamutTransfer::ALL.into_iter().enumerate() {
            assert_eq!(gamma.as_u8() as usize, tag);
            assert_eq!(GamutTransfer::from_key(gamma.as_key()), Some(gamma));
            assert!(!gamma.caption().is_empty());
        }
        assert_eq!(GamutLimiterGamut::from_key("auto"), None);
        assert_eq!(GamutLimiterGamut::from_key("dwg"), None);
        assert_eq!(GamutLimiterGamut::from_key("p3d60"), None);
        assert_eq!(GamutLimiterGamut::from_key("awg3"), None);
        assert_eq!(GamutTransfer::from_key("pq"), None);
        assert_eq!(GamutTransfer::from_key("aces_cc"), None);
        assert_eq!(GamutTransfer::from_key("arib_std_b67"), None);
        assert_eq!(GamutTransfer::from_key("logc3"), None);
        assert_eq!(
            GamutLimiterParameters::default(),
            GamutLimiterParameters::documented_defaults()
        );
        assert_eq!(
            GamutLimiterParameters::default(),
            GamutLimiterParameters::new(
                GamutLimiterGamut::Timeline,
                GamutTransfer::Timeline,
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
        for gamma in GamutTransfer::ALL {
            let expected = match gamma {
                GamutTransfer::Timeline | GamutTransfer::Linear => {
                    ResolvedGamutTransfer::Cmt02(ColorSpaceTransformGamma::Linear)
                }
                GamutTransfer::Srgb => ResolvedGamutTransfer::Cmt02(ColorSpaceTransformGamma::Srgb),
                GamutTransfer::Rec709 => {
                    ResolvedGamutTransfer::Cmt02(ColorSpaceTransformGamma::Rec709)
                }
                GamutTransfer::Gamma22 => {
                    ResolvedGamutTransfer::Cmt02(ColorSpaceTransformGamma::Gamma22)
                }
                GamutTransfer::Gamma24 => {
                    ResolvedGamutTransfer::Cmt02(ColorSpaceTransformGamma::Gamma24)
                }
                GamutTransfer::Gamma26 => {
                    ResolvedGamutTransfer::Cmt02(ColorSpaceTransformGamma::Gamma26)
                }
                GamutTransfer::Gamma25 => ResolvedGamutTransfer::Gamma25,
                GamutTransfer::Acescct => ResolvedGamutTransfer::Acescct,
                GamutTransfer::DavinciIntermediate => ResolvedGamutTransfer::DavinciIntermediate,
                GamutTransfer::St2084 => ResolvedGamutTransfer::St2084,
                GamutTransfer::Rec2100Hlg => ResolvedGamutTransfer::Rec2100Hlg,
                GamutTransfer::ArriLogc3 => ResolvedGamutTransfer::ArriLogc3,
                GamutTransfer::ArriLogc4 => ResolvedGamutTransfer::ArriLogc4,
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
            ResolvedGamutTransfer::Cmt02(ColorSpaceTransformGamma::Linear)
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
        for gamma in GamutTransfer::ALL {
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
                    GamutTransfer::Srgb,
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
                    GamutTransfer::ArriLogc3,
                    GamutLimiterGamut::Timeline,
                ),
                WorkingColorSpace::LinearRec709,
            ),
            grade(
                GamutLimiterParameters::new(
                    GamutLimiterGamut::Timeline,
                    GamutTransfer::ArriLogc4,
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
