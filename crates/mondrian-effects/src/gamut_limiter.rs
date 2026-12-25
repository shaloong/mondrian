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
//! parity claim. The supported menus are deliberately bounded to the seven
//! existing colour-space primaries (plus `Use timeline`) and the six existing
//! SDR transfer functions (plus `Use timeline`). PQ, HLG, log, camera gamuts,
//! DaVinci Wide Gamut, ACEScc/cct and GPU execution are not provided.
//!
//! CPU Float32 pipeline, per pixel:
//! decode `current_gamma` -> current gamut primaries -> working linear RGB ->
//! limiting gamut primaries -> hard clamp target linear RGB to `[0, 1]` ->
//! back through working primaries -> current primaries -> encode
//! `current_gamma`. White-point differences always use the shared CAT02
//! adaptation. Alpha is straight and never changed; RGB with a non-finite
//! channel is returned unchanged. When current and limiting gamuts resolve to
//! the same primaries the current-gamut matrices are skipped and the decoded
//! channels are clamped directly, so the linear default timeline is an exact
//! per-channel clamp.

use std::hash::{Hash, Hasher};

use mondrian_core::{PropertyValue, TimelineTime, WorkingColorSpace};

use crate::color_space_transform::{
    cat02_matrix, decode_transfer, encode_transfer, matrix3_mul, space_rgb_to_xyz,
    space_xyz_to_rgb, ColorSpaceTransformGamma, ColorSpaceTransformSpace, Matrix3,
};
use crate::coverage::has_positive_coverage;
use crate::{EffectNode, EffectType};

/// Stored key of the preserved legacy amount-only Gamut Compression dialect.
pub const GAMUT_COMPRESSION_LEGACY_AMOUNT_PARAMETER: &str = "amount";

/// The three v2-exclusive stored property IDs, in schema and hash order.
pub const GAMUT_LIMITER_V2_PARAMETER_IDS: [&str; 3] =
    ["current_gamut", "current_gamma", "limiting_gamut"];

/// Current-gamut menu: `Use timeline` plus the seven existing primaries.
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
}

impl GamutLimiterGamut {
    /// The documented default: `Use timeline`.
    pub const DEFAULT: Self = Self::Timeline;

    /// Every gamut menu entry, in workbook order.
    pub const ALL: [Self; 8] = [
        Self::Timeline,
        Self::Rec709,
        Self::Srgb,
        Self::P3D65,
        Self::P3Dci,
        Self::Rec2020,
        Self::AcesAp1,
        Self::AcesAp0,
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
        }
    }

    /// Resolves a stored menu key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|gamut| gamut.as_key() == key)
    }

    /// Resolves `Use timeline` to the working-space primaries; explicit entries
    /// map straight to the existing CMT-02 primaries.
    pub const fn resolve(self, working_color_space: WorkingColorSpace) -> ColorSpaceTransformSpace {
        match self {
            Self::Timeline => match working_color_space {
                WorkingColorSpace::LinearRec709 => ColorSpaceTransformSpace::Rec709,
                WorkingColorSpace::LinearRec2020 => ColorSpaceTransformSpace::Rec2020,
                WorkingColorSpace::LinearP3D65 => ColorSpaceTransformSpace::P3D65,
                WorkingColorSpace::AcesCg => ColorSpaceTransformSpace::AcesAp1,
            },
            Self::Rec709 => ColorSpaceTransformSpace::Rec709,
            Self::Srgb => ColorSpaceTransformSpace::Srgb,
            Self::P3D65 => ColorSpaceTransformSpace::P3D65,
            Self::P3Dci => ColorSpaceTransformSpace::P3Dci,
            Self::Rec2020 => ColorSpaceTransformSpace::Rec2020,
            Self::AcesAp1 => ColorSpaceTransformSpace::AcesAp1,
            Self::AcesAp0 => ColorSpaceTransformSpace::AcesAp0,
        }
    }
}

/// Current-gamma menu: `Use timeline` plus the six existing SDR transfer
/// functions. `Use timeline` resolves to Linear because the Mondrian working
/// buffer is scene-linear and carries no timeline transfer function.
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
}

impl GamutLimiterGamma {
    /// The documented default: `Use timeline`.
    pub const DEFAULT: Self = Self::Timeline;

    /// Every gamma menu entry, in workbook order.
    pub const ALL: [Self; 7] = [
        Self::Timeline,
        Self::Linear,
        Self::Srgb,
        Self::Rec709,
        Self::Gamma22,
        Self::Gamma24,
        Self::Gamma26,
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
        }
    }

    /// Resolves a stored menu key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|gamma| gamma.as_key() == key)
    }

    /// Resolves `Use timeline` to Linear; explicit entries map to the existing
    /// CMT-02 transfer functions.
    pub const fn resolve(self) -> ColorSpaceTransformGamma {
        match self {
            Self::Timeline | Self::Linear => ColorSpaceTransformGamma::Linear,
            Self::Srgb => ColorSpaceTransformGamma::Srgb,
            Self::Rec709 => ColorSpaceTransformGamma::Rec709,
            Self::Gamma22 => ColorSpaceTransformGamma::Gamma22,
            Self::Gamma24 => ColorSpaceTransformGamma::Gamma24,
            Self::Gamma26 => ColorSpaceTransformGamma::Gamma26,
        }
    }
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
    resolved_current_gamut: ColorSpaceTransformSpace,
    resolved_current_gamma: ColorSpaceTransformGamma,
    resolved_limiting_gamut: ColorSpaceTransformSpace,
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
    pub const fn resolved_current_gamut(&self) -> ColorSpaceTransformSpace {
        self.resolved_current_gamut
    }

    /// `current_gamma` resolved to a transfer function (`timeline` -> Linear).
    pub const fn resolved_current_gamma(&self) -> ColorSpaceTransformGamma {
        self.resolved_current_gamma
    }

    /// `limiting_gamut` resolved to primaries (`timeline` -> working primaries).
    pub const fn resolved_limiting_gamut(&self) -> ColorSpaceTransformSpace {
        self.resolved_limiting_gamut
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

    /// Applies the clean-room CPU f32 pipeline to one straight RGB sample.
    ///
    /// Any non-finite input channel returns the sample unchanged. Finite input
    /// channels are decoded, moved to the limiting gamut's linear RGB, hard
    /// clamped to `[0, 1]`, moved back and re-encoded with the same gamma.
    #[inline]
    pub fn apply(self, rgb: [f32; 3]) -> [f32; 3] {
        if rgb.iter().any(|value| !value.is_finite()) {
            return rgb;
        }
        let gamma = self.resolved_current_gamma;
        let decoded = rgb.map(|value| decode_transfer(value, gamma));
        let limited = if self.resolved_current_gamut == self.resolved_limiting_gamut {
            // Same gamut on both sides: no primaries change, so the target cube
            // is simply the decoded cube. This is the exact default timeline
            // clamp and avoids a pointless working-space round trip.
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
        limited.map(|value| encode_transfer(value, gamma))
    }
}

/// Maps the scene-linear working space to its primaries/white identity.
const fn working_color_space_to_gamut_space(
    working_color_space: WorkingColorSpace,
) -> ColorSpaceTransformSpace {
    match working_color_space {
        WorkingColorSpace::LinearRec709 => ColorSpaceTransformSpace::Rec709,
        WorkingColorSpace::LinearRec2020 => ColorSpaceTransformSpace::Rec2020,
        WorkingColorSpace::LinearP3D65 => ColorSpaceTransformSpace::P3D65,
        WorkingColorSpace::AcesCg => ColorSpaceTransformSpace::AcesAp1,
    }
}

/// Composes the row-major `A -> B` primaries matrix exactly like CMT-02:
/// `xyz_to_rgb(B) * [CAT02(A.white, B.white) *] rgb_to_xyz(A)`. `None` when
/// both ends are the same primaries identity.
fn gamut_matrix(from: ColorSpaceTransformSpace, to: ColorSpaceTransformSpace) -> Option<Matrix3> {
    if from == to {
        return None;
    }
    let rgb_to_xyz = space_rgb_to_xyz(from);
    let xyz = if from.white() != to.white() {
        matrix3_mul(cat02_matrix(from.white(), to.white()), rgb_to_xyz)
    } else {
        rgb_to_xyz
    };
    Some(matrix3_mul(space_xyz_to_rgb(to), xyz))
}

/// Hard-clips one target linear channel to `[0, 1]`.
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
    fn menus_restore_their_documented_keys_defaults_and_order() {
        assert_eq!(GamutLimiterGamut::DEFAULT, GamutLimiterGamut::Timeline);
        assert_eq!(GamutLimiterGamma::DEFAULT, GamutLimiterGamma::Timeline);
        assert_eq!(
            GamutLimiterGamut::ALL.map(GamutLimiterGamut::as_key),
            ["timeline", "rec709", "srgb", "p3d65", "p3dci", "rec2020", "aces_ap1", "aces_ap0"]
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
                "gamma_2_6"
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
        assert_eq!(GamutLimiterGamma::from_key("pq"), None);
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
                ColorSpaceTransformSpace::Rec709,
            ),
            (
                WorkingColorSpace::LinearRec2020,
                ColorSpaceTransformSpace::Rec2020,
            ),
            (
                WorkingColorSpace::LinearP3D65,
                ColorSpaceTransformSpace::P3D65,
            ),
            (WorkingColorSpace::AcesCg, ColorSpaceTransformSpace::AcesAp1),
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
                ColorSpaceTransformSpace::from_key(gamut.as_key()).expect("existing CMT-02 gamut")
            );
        }
        for gamma in GamutLimiterGamma::ALL {
            let expected = match gamma {
                GamutLimiterGamma::Timeline | GamutLimiterGamma::Linear => {
                    ColorSpaceTransformGamma::Linear
                }
                GamutLimiterGamma::Srgb => ColorSpaceTransformGamma::Srgb,
                GamutLimiterGamma::Rec709 => ColorSpaceTransformGamma::Rec709,
                GamutLimiterGamma::Gamma22 => ColorSpaceTransformGamma::Gamma22,
                GamutLimiterGamma::Gamma24 => ColorSpaceTransformGamma::Gamma24,
                GamutLimiterGamma::Gamma26 => ColorSpaceTransformGamma::Gamma26,
            };
            assert_eq!(gamma.resolve(), expected);
        }
        let default = grade(
            GamutLimiterParameters::default(),
            WorkingColorSpace::LinearRec709,
        );
        assert_eq!(
            default.resolved_current_gamut(),
            ColorSpaceTransformSpace::Rec709
        );
        assert_eq!(
            default.resolved_current_gamma(),
            ColorSpaceTransformGamma::Linear
        );
        assert_eq!(
            default.resolved_limiting_gamut(),
            ColorSpaceTransformSpace::Rec709
        );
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
