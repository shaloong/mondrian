//! Prism Blur v2 additive dialect on `builtin.chromatic_aberration` (STY-17).
//!
//! Fresh `builtin.chromatic_aberration` nodes carry the legacy, inert `amount`
//! row plus six new v2 properties: one canonical `position` Vec2 and five
//! optical scalars (`blur_strength`, `aberration_distance`, `aberration_strength`,
//! `vignette_size`, `vignette_sharpness`). This is **seven effective controls
//! plus one alias/aggregate workbook row**: `position.x` and `position.y` are
//! the two component sliders of the one stored `position` value, and the
//! workbook's `位置` point row is an alias/aggregate presentation of those same
//! two components. No third stored centre exists, and no separate scalar X/Y
//! keys are authored, keyed or stored. A fresh default bag therefore exposes
//! six property rows (one Vec2 row with two component sliders and five scalar
//! rows), charged against seven effective controls.
//!
//! Additive-v2 landing rule (STY-17 brief): any of the six v2-exclusive keys
//! selects the fresh dialect, and that bag must be the **complete fresh bag**
//! (`amount` plus the six v2 keys). The preserved legacy dialect is exactly the
//! frozen amount-only bag. Partial, mixed, missing, wrong-type, non-finite and
//! out-of-range bags fail closed as `InvalidAuthorState`; nothing is defaulted,
//! clamped or auto-upgraded. The legacy `amount` is evaluated/hashed only in the
//! legacy dialect; changing its stored value on a v2 bag is inert.
//!
//! Legacy amount-only bags keep [`crate::adjustment`]'s old
//! `ChromaticAberration { amount }` op (hash 4, shape 5) and pixels untouched;
//! the new [`crate::EffectRenderOp::PrismBlur`] op takes hash/shape tag 195.
//! Both support Float32 CPU and GPU execution. Fresh nodes never map
//! `amount` onto the v2 controls.
//!
//! The radial falloff `r` normalised by the
//! half-diagonal, the reversed red/blue sample signs, the fixed 12 px Gaussian
//! sigma at full blur strength, the clamped bilinear sampler, the frame-centred
//! split-gain vignette, the alpha/HDR policy and every range are self-chosen
//! clean-room formulas. The pipeline order is normative:
//! premultiply -> radial chromatic dispersion -> separable Gaussian blur
//! (horizontal then vertical) -> unpremultiply -> straight-RGB vignette.
//!
//! Alpha discipline follows the engine's shared coverage helper: the active
//! path clamps input alpha to `[0, 1]`, premultiplies once, does not mix alpha
//! from displaced samples and unpremultiplies with
//! [`straight_rgba_from_premultiplied`]. The exact identity path bypasses all of
//! that and preserves every input bit. Finite HDR/negative RGB is never
//! clamped; the vignette is a straight-RGB gain that leaves alpha unchanged.

use std::convert::Infallible;
use std::hash::{Hash, Hasher};

use mondrian_core::TimelineTime;

use crate::coverage::straight_rgba_from_premultiplied;
use crate::{EffectNode, EffectType};

/// Stored key of the preserved legacy amount-only Chromatic Aberration dialect.
pub const CHROMATIC_ABERRATION_LEGACY_AMOUNT_PARAMETER: &str = "amount";

/// The six v2-exclusive stored property IDs, in schema and hash order.
pub const PRISM_BLUR_V2_PARAMETER_IDS: [&str; 6] = [
    "position",
    "blur_strength",
    "aberration_distance",
    "aberration_strength",
    "vignette_size",
    "vignette_sharpness",
];

/// Default normalized optical centre `(0.5, 0.5)` (the geometric frame centre).
pub const PRISM_BLUR_DEFAULT_POSITION: [f32; 2] = [0.5, 0.5];
/// Default primary-image blur strength in `[0, 1]`.
pub const PRISM_BLUR_DEFAULT_BLUR_STRENGTH: f32 = 0.2;
/// Default normalized aberration distance in `[0, 0.25]`.
pub const PRISM_BLUR_DEFAULT_ABERRATION_DISTANCE: f32 = 0.05;
/// Default aberration strength in `[0, 1]`.
pub const PRISM_BLUR_DEFAULT_ABERRATION_STRENGTH: f32 = 0.4;
/// Default vignette size in `[0, 1]`.
pub const PRISM_BLUR_DEFAULT_VIGNETTE_SIZE: f32 = 0.1;
/// Default vignette sharpness in `[0, 16]`.
pub const PRISM_BLUR_DEFAULT_VIGNETTE_SHARPNESS: f32 = 5.0;

/// Upper bound of each normalized `position` component.
pub const PRISM_BLUR_MAX_POSITION: f32 = 1.0;
/// Upper bound of `blur_strength`.
pub const PRISM_BLUR_MAX_BLUR_STRENGTH: f32 = 1.0;
/// Upper bound of `aberration_distance`.
pub const PRISM_BLUR_MAX_ABERRATION_DISTANCE: f32 = 0.25;
/// Upper bound of `aberration_strength`.
pub const PRISM_BLUR_MAX_ABERRATION_STRENGTH: f32 = 1.0;
/// Upper bound of `vignette_size`.
pub const PRISM_BLUR_MAX_VIGNETTE_SIZE: f32 = 1.0;
/// Upper bound of `vignette_sharpness`.
pub const PRISM_BLUR_MAX_VIGNETTE_SHARPNESS: f32 = 16.0;

/// Fixed Gaussian sigma in frame pixels at `blur_strength == 1` (`sigma = 12*b`).
pub const PRISM_BLUR_GAUSSIAN_SIGMA_PIXELS: f64 = 12.0;
/// Largest Gaussian tap radius: `ceil(3 * 12) == 36` (73 taps per axis).
pub const PRISM_BLUR_MAX_GAUSSIAN_RADIUS: usize = 36;

/// Legacy/v2 structural classification of a `builtin.chromatic_aberration` bag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrismBlurDialect {
    /// The frozen amount-only bag: old `ChromaticAberration { amount }` op.
    Legacy,
    /// The complete fresh seven-property bag: the additive Prism Blur v2 op.
    PrismBlur,
}

/// Why Prism Blur v2 controls or a frame could not be accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PrismBlurError {
    /// The parameter is NaN or infinite.
    #[error("Prism Blur parameter `{parameter}` must be finite")]
    NonFinite {
        /// Parameter identifier, including the `.x`/`.y` component for position.
        parameter: &'static str,
    },
    /// The parameter carries a value type other than its declared one.
    #[error("Prism Blur parameter `{parameter}` has an unsupported value type")]
    WrongType {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The validated parameter left its inclusive hard range.
    #[error("Prism Blur parameter `{parameter}` is outside its declared range")]
    OutOfRange {
        /// Parameter identifier, including the `.x`/`.y` component for position.
        parameter: &'static str,
    },
    /// A complete fresh v2 bag (or the frozen legacy bag) is missing a key.
    #[error("Prism Blur bag is missing parameter `{parameter}`")]
    MissingParameter {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The stored bag is not exactly the legacy bag or the complete fresh bag.
    #[error("Prism Blur bag must be the legacy amount-only bag or the complete fresh v2 bag")]
    MixedDialect,
    /// Prism Blur controls were requested for a different effect type.
    #[error("Prism Blur controls may only be evaluated on builtin.chromatic_aberration")]
    WrongEffectType,
    /// Frame dimensions are zero, overflowed, or do not match the pixel buffer.
    #[error(
        "Prism Blur frame dimensions must be positive, non-overflowing and match the pixel buffer"
    )]
    FrameDimensions,
}

/// A validated, canonical Prism Blur v2 grade.
///
/// The seven numeric values are exactly the effective controls: `position.x`,
/// `position.y`, blur strength, aberration distance, aberration strength,
/// vignette size and vignette sharpness. `position` is the single stored centre
/// shared by the X/Y sliders and the aggregate `位置` workbook row; the legacy
/// `amount` is inert in v2 and never enters this grade.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrismBlurGrade {
    position: [f32; 2],
    blur_strength: f32,
    aberration_distance: f32,
    aberration_strength: f32,
    vignette_size: f32,
    vignette_sharpness: f32,
}

/// Normalises a finite value's negative zero to positive zero so the same
/// authored value always compares, hashes and packs identically.
fn canonical_zero(value: f32) -> f32 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

/// Validates finiteness before the inclusive range, so NaN and both infinities
/// are [`PrismBlurError::NonFinite`] and never misreported as out of range.
fn validate_parameter(
    parameter: &'static str,
    value: f32,
    minimum: f32,
    maximum: f32,
) -> Result<(), PrismBlurError> {
    if !value.is_finite() {
        return Err(PrismBlurError::NonFinite { parameter });
    }
    if !(minimum..=maximum).contains(&value) {
        return Err(PrismBlurError::OutOfRange { parameter });
    }
    Ok(())
}

impl PrismBlurGrade {
    /// Validates and constructs the clean-room v2 grade.
    ///
    /// Validation order is fixed: `position.x`, `position.y`, `blur_strength`,
    /// `aberration_distance`, `aberration_strength`, `vignette_size` and
    /// `vignette_sharpness`. Hard ranges are inclusive and there is no tolerance
    /// or silent clamp. Negative zero is canonicalised to positive zero for
    /// every field after validation.
    ///
    /// # Errors
    ///
    /// Returns [`PrismBlurError::NonFinite`] or [`PrismBlurError::OutOfRange`]
    /// naming the failing parameter.
    pub fn new(
        position: [f32; 2],
        blur_strength: f32,
        aberration_distance: f32,
        aberration_strength: f32,
        vignette_size: f32,
        vignette_sharpness: f32,
    ) -> Result<Self, PrismBlurError> {
        validate_parameter("position.x", position[0], 0.0, PRISM_BLUR_MAX_POSITION)?;
        validate_parameter("position.y", position[1], 0.0, PRISM_BLUR_MAX_POSITION)?;
        validate_parameter(
            "blur_strength",
            blur_strength,
            0.0,
            PRISM_BLUR_MAX_BLUR_STRENGTH,
        )?;
        validate_parameter(
            "aberration_distance",
            aberration_distance,
            0.0,
            PRISM_BLUR_MAX_ABERRATION_DISTANCE,
        )?;
        validate_parameter(
            "aberration_strength",
            aberration_strength,
            0.0,
            PRISM_BLUR_MAX_ABERRATION_STRENGTH,
        )?;
        validate_parameter(
            "vignette_size",
            vignette_size,
            0.0,
            PRISM_BLUR_MAX_VIGNETTE_SIZE,
        )?;
        validate_parameter(
            "vignette_sharpness",
            vignette_sharpness,
            0.0,
            PRISM_BLUR_MAX_VIGNETTE_SHARPNESS,
        )?;
        Ok(Self {
            position: [canonical_zero(position[0]), canonical_zero(position[1])],
            blur_strength: canonical_zero(blur_strength),
            aberration_distance: canonical_zero(aberration_distance),
            aberration_strength: canonical_zero(aberration_strength),
            vignette_size: canonical_zero(vignette_size),
            vignette_sharpness: canonical_zero(vignette_sharpness),
        })
    }

    /// The canonical normalized optical centre `(x, y)` in `[0, 1]^2`.
    ///
    /// This is the single centre value serving `position.x`, `position.y` and
    /// the aggregate workbook `位置` row; there is no separate X/Y storage.
    #[must_use]
    pub const fn position(self) -> [f32; 2] {
        self.position
    }

    /// The primary-image Gaussian blur strength in `[0, 1]`.
    #[must_use]
    pub const fn blur_strength(self) -> f32 {
        self.blur_strength
    }

    /// The normalized radial dispersion distance in `[0, 0.25]`.
    #[must_use]
    pub const fn aberration_distance(self) -> f32 {
        self.aberration_distance
    }

    /// The radial dispersion strength in `[0, 1]`.
    #[must_use]
    pub const fn aberration_strength(self) -> f32 {
        self.aberration_strength
    }

    /// The vignette size in `[0, 1]`.
    #[must_use]
    pub const fn vignette_size(self) -> f32 {
        self.vignette_size
    }

    /// The vignette sharpness in `[0, 16]`.
    #[must_use]
    pub const fn vignette_sharpness(self) -> f32 {
        self.vignette_sharpness
    }

    /// Radius of each Gaussian pass in raster pixels.
    pub fn gaussian_radius(self) -> usize {
        gaussian_radius(PRISM_BLUR_GAUSSIAN_SIGMA_PIXELS * f64::from(self.blur_strength))
    }

    /// Normalized taps in increasing offset order, common to both backends.
    pub fn gaussian_weights(self) -> Vec<f32> {
        gaussian_kernel(self.blur_strength).0
    }

    /// Whether radial dispersion is active (both distance and strength > 0).
    #[must_use]
    pub fn is_dispersion_active(self) -> bool {
        self.aberration_distance > 0.0 && self.aberration_strength > 0.0
    }

    /// Whether the primary-image Gaussian blur is active.
    #[must_use]
    pub fn is_blur_active(self) -> bool {
        self.blur_strength > 0.0
    }

    /// Whether the straight-RGB vignette is active.
    #[must_use]
    pub fn is_vignette_active(self) -> bool {
        self.vignette_size > 0.0
    }

    /// Exact mechanism neutrality with no tolerance or near-zero shortcut.
    ///
    /// `position` and `vignette_sharpness` are validated but irrelevant to
    /// identity. A tiny positive mechanism value is active, never identity.
    #[must_use]
    pub fn is_identity(self) -> bool {
        self.blur_strength == 0.0
            && (self.aberration_distance == 0.0 || self.aberration_strength == 0.0)
            && self.vignette_size == 0.0
    }

    /// Hashes all seven canonical v2 values as f32 bits in schema order.
    ///
    /// The legacy `amount` is deliberately absent: editing it on a v2 bag never
    /// changes the op hash. Every numeric control is hashed even when its
    /// mechanism is inactive, so changing `position` or `vignette_sharpness`
    /// with their mechanism off is still a distinct cache key. No frame
    /// dimension enters this hash: the Gaussian sigma is fixed in pixels.
    pub fn hash_controls(self, state: &mut impl Hasher) {
        for value in self.effective_controls() {
            value.to_bits().hash(state);
        }
    }

    /// The seven effective numeric controls in canonical hash order.
    #[must_use]
    pub const fn effective_controls(self) -> [f32; 7] {
        [
            self.position[0],
            self.position[1],
            self.blur_strength,
            self.aberration_distance,
            self.aberration_strength,
            self.vignette_size,
            self.vignette_sharpness,
        ]
    }
}

impl Default for PrismBlurGrade {
    /// The workbook default grade: `position=(.5,.5)`, `b=.2`, `d=.05`, `s=.4`,
    /// `v=.1`, `q=5`. All three optical mechanisms are active.
    fn default() -> Self {
        Self {
            position: PRISM_BLUR_DEFAULT_POSITION,
            blur_strength: PRISM_BLUR_DEFAULT_BLUR_STRENGTH,
            aberration_distance: PRISM_BLUR_DEFAULT_ABERRATION_DISTANCE,
            aberration_strength: PRISM_BLUR_DEFAULT_ABERRATION_STRENGTH,
            vignette_size: PRISM_BLUR_DEFAULT_VIGNETTE_SIZE,
            vignette_sharpness: PRISM_BLUR_DEFAULT_VIGNETTE_SHARPNESS,
        }
    }
}

/// Whether a Chromatic Aberration bag stores any v2-exclusive property key.
///
/// Structural presentation predicate only: it never inspects magnitudes, so a
/// malformed v2 bag with any new key stays v2 instead of falling back to the
/// editable legacy `amount` row. A legacy bag stores none of the six keys.
/// Selection uses the definition-stable parameter identity, not the instance
/// authoring path: once an effect is placed on a clip its paths are namespaced,
/// while the schema identity (and therefore the dialect) stays stable.
#[must_use]
pub fn chromatic_aberration_uses_prism_dialect(effect: &EffectNode) -> bool {
    if effect.effect_type != EffectType::ChromaticAberration {
        return false;
    }
    PRISM_BLUR_V2_PARAMETER_IDS
        .iter()
        .any(|parameter| has_chromatic_aberration_parameter(effect, parameter))
}

/// Definition-stable identity of one builtin Chromatic Aberration parameter.
fn chromatic_aberration_parameter_id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::ChromaticAberration
        .parameter_id(parameter)
        .expect("builtin Chromatic Aberration parameter identity")
}

/// Whether the bag stores the stable parameter identity, regardless of the
/// instance-scoped authoring path (`effect.chromatic_aberration.*` before a
/// clip placement, `effect.<instance>.*` afterwards).
fn has_chromatic_aberration_parameter(effect: &EffectNode, parameter: &str) -> bool {
    let expected = chromatic_aberration_parameter_id(parameter);
    effect
        .properties
        .iter()
        .any(|(_, property)| property.descriptor.parameter_id() == &expected)
}

/// Classifies a Chromatic Aberration bag and enforces the complete-bag rule.
///
/// The legacy dialect is exactly the frozen `amount`-only bag. Any of the six
/// v2-exclusive keys selects the fresh dialect, which must carry exactly the
/// complete seven descriptors (`amount` plus the six v2 keys). Partial or mixed
/// bags fail closed; nothing is defaulted, inferred or silently migrated here.
///
/// # Errors
///
/// Returns [`PrismBlurError::WrongEffectType`] for another effect,
/// [`PrismBlurError::MissingParameter`] for an incomplete bag and
/// [`PrismBlurError::MixedDialect`] for extra or non-canonical keys.
pub fn prism_blur_dialect(effect: &EffectNode) -> Result<PrismBlurDialect, PrismBlurError> {
    if effect.effect_type != EffectType::ChromaticAberration {
        return Err(PrismBlurError::WrongEffectType);
    }
    let stored = effect
        .properties
        .iter()
        .map(|(_, property)| property.descriptor.parameter_id())
        .collect::<Vec<&mondrian_core::ParameterId>>();
    let has = |parameter: &str| {
        let expected = chromatic_aberration_parameter_id(parameter);
        stored.contains(&&expected)
    };
    let has_v2 = PRISM_BLUR_V2_PARAMETER_IDS.iter().any(|parameter| has(parameter));
    if !has_v2 {
        if !has(CHROMATIC_ABERRATION_LEGACY_AMOUNT_PARAMETER) {
            return Err(PrismBlurError::MissingParameter {
                parameter: CHROMATIC_ABERRATION_LEGACY_AMOUNT_PARAMETER,
            });
        }
        if stored.len() != 1 {
            return Err(PrismBlurError::MixedDialect);
        }
        return Ok(PrismBlurDialect::Legacy);
    }
    for parameter in PRISM_BLUR_V2_PARAMETER_IDS {
        if !has(parameter) {
            return Err(PrismBlurError::MissingParameter { parameter });
        }
    }
    if !has(CHROMATIC_ABERRATION_LEGACY_AMOUNT_PARAMETER) {
        return Err(PrismBlurError::MissingParameter {
            parameter: CHROMATIC_ABERRATION_LEGACY_AMOUNT_PARAMETER,
        });
    }
    if stored.len() != PRISM_BLUR_V2_PARAMETER_IDS.len() + 1 {
        return Err(PrismBlurError::MixedDialect);
    }
    Ok(PrismBlurDialect::PrismBlur)
}

/// Evaluates a Chromatic Aberration node at `time`.
///
/// Returns `Ok(None)` for the frozen legacy amount-only dialect (the caller
/// keeps the old amount path). A v2 node returns the validated canonical grade;
/// the legacy `amount` is never read in that dialect. Every v2 property is
/// evaluated at the exact authored time and validated, so animated values are
/// checked per frame. Any failure is a typed error naming the parameter; the
/// caller must fail closed as `InvalidAuthorState` and never fall back to legacy.
///
/// # Errors
///
/// Propagates the structural/dialect and per-parameter validation errors from
/// [`prism_blur_dialect`] and [`PrismBlurGrade::new`].
pub fn prism_blur_grade_from_node(
    effect: &EffectNode,
    time: TimelineTime,
) -> Result<Option<PrismBlurGrade>, PrismBlurError> {
    if prism_blur_dialect(effect)? == PrismBlurDialect::Legacy {
        return Ok(None);
    }
    let value = |parameter: &'static str| {
        effect
            .evaluate_parameter(&chromatic_aberration_parameter_id(parameter), time)
            .ok_or(PrismBlurError::MissingParameter { parameter })
    };
    let position = match value("position")? {
        mondrian_core::PropertyValue::Vec2(point) => [point.x, point.y],
        _ => return Err(PrismBlurError::WrongType { parameter: "position" }),
    };
    let number = |parameter: &'static str| match value(parameter)? {
        mondrian_core::PropertyValue::Float(number) => Ok(number),
        _ => Err(PrismBlurError::WrongType { parameter }),
    };
    Ok(Some(PrismBlurGrade::new(
        position,
        number("blur_strength")?,
        number("aberration_distance")?,
        number("aberration_strength")?,
        number("vignette_size")?,
        number("vignette_sharpness")?,
    )?))
}

/// Keeps Prism Blur v2 authoring errors parameter-named when the generic
/// property-schema gate rejects a tampered or reopened node first. Legacy bags
/// return `None` here and keep the generic legacy validation message.
pub(crate) fn authored_validation_reason(effect: &EffectNode) -> Option<String> {
    if effect.effect_type != EffectType::ChromaticAberration {
        return None;
    }
    prism_blur_grade_from_node(effect, TimelineTime::ZERO)
        .err()
        .map(|error| error.to_string())
}

/// Radial dispersion sample geometry at one output pixel centre.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DispersionGeometry {
    /// Capped radial coordinate `min(distance / half_diagonal, 1)`.
    r: f64,
    /// Per-channel shift magnitude in pixels, `strength * a_px * r`.
    k: f64,
    /// Unclamped red source coordinate (pixel-centre grid, top-left origin).
    red_source: [f64; 2],
    /// Unclamped blue source coordinate (pixel-centre grid, top-left origin).
    blue_source: [f64; 2],
}

/// Clean-room dispersion geometry in f64. `q = (x + 0.5, y + 0.5)` is the
/// output pixel centre, the optical centre is `(position.x * W, position.y * H)`
/// and `a_px = distance * 0.5 * min(W, H)`. Red samples `q - k * unit` (toward
/// the optical centre) and blue samples `q + k * unit` (away from it).
fn dispersion_geometry(
    width: usize,
    height: usize,
    position: [f32; 2],
    aberration_distance: f32,
    aberration_strength: f32,
    column: usize,
    row: usize,
) -> DispersionGeometry {
    let w = width as f64;
    let h = height as f64;
    let qx = column as f64 + 0.5;
    let qy = row as f64 + 0.5;
    let center_x = f64::from(position[0]) * w;
    let center_y = f64::from(position[1]) * h;
    let dx = qx - center_x;
    let dy = qy - center_y;
    let radial_distance = dx.hypot(dy);
    let half_diagonal = 0.5 * w.hypot(h);
    let r = if radial_distance > 0.0 {
        (radial_distance / half_diagonal).min(1.0)
    } else {
        0.0
    };
    let (unit_x, unit_y) = if radial_distance > 0.0 {
        (dx / radial_distance, dy / radial_distance)
    } else {
        (0.0, 0.0)
    };
    let a_px = f64::from(aberration_distance) * 0.5 * w.min(h);
    let k = f64::from(aberration_strength) * a_px * r;
    let shift_x = k * unit_x;
    let shift_y = k * unit_y;
    DispersionGeometry {
        r,
        k,
        red_source: [qx - shift_x, qy - shift_y],
        blue_source: [qx + shift_x, qy + shift_y],
    }
}

fn gaussian_radius(sigma: f64) -> usize {
    (3.0 * sigma).ceil() as usize
}

/// Normalized separable Gaussian weights and tap radius for a positive blur
/// strength. `sigma = 12 * b` is fixed in frame pixels; `radius = ceil(3*sigma)`
/// and `radius <= 36` for `b <= 1`. Weights are derived in f64 and stored as
/// normalized f32 values once per op.
fn gaussian_kernel(blur_strength: f32) -> (Vec<f32>, usize) {
    let sigma = PRISM_BLUR_GAUSSIAN_SIGMA_PIXELS * f64::from(blur_strength);
    if sigma <= 0.0 || !sigma.is_finite() {
        return (vec![1.0], 0);
    }
    let radius = gaussian_radius(sigma);
    let mut raw = Vec::with_capacity(radius * 2 + 1);
    let mut sum = 0.0_f64;
    for tap in -(radius as isize)..=(radius as isize) {
        let scaled = tap as f64 / sigma;
        let weight = (-0.5 * scaled * scaled).exp();
        raw.push(weight);
        sum += weight;
    }
    let weights = raw.into_iter().map(|weight| (weight / sum) as f32).collect();
    (weights, radius)
}

/// Frame-centred vignette straight-RGB gain at one output pixel.
///
/// `ux`/`uy` span `[-1, 1]` across the frame edges of the normalized output;
/// `t` is the radial coordinate normalized so the corners reach 1. The smoothstep
/// transition has width `1/(q+1)`, which is positive for every finite `q >= 0`.
/// This is a clean-room frame-centred vignette; `position` never moves it.
fn vignette_mask(
    width: usize,
    height: usize,
    column: usize,
    row: usize,
    size: f32,
    sharpness: f32,
) -> f32 {
    let w = width as f64;
    let h = height as f64;
    let ux = ((column as f64 + 0.5) / w - 0.5) * 2.0;
    let uy = ((row as f64 + 0.5) / h - 0.5) * 2.0;
    let t = ((ux * ux + uy * uy).sqrt() / std::f64::consts::SQRT_2).min(1.0);
    let foreground = f64::from(size);
    let onset = 1.0 - foreground;
    let transition_width = 1.0 / (f64::from(sharpness) + 1.0);
    let z = ((t - onset) / transition_width).clamp(0.0, 1.0);
    let smoothstep = z * z * (3.0 - 2.0 * z);
    (1.0 - foreground * smoothstep) as f32
}

/// Premultiplies straight RGBA once, clamping alpha into `[0, 1]`.
fn premultiply_rgba(pixel: [f32; 4]) -> [f32; 4] {
    let alpha = pixel[3].clamp(0.0, 1.0);
    [pixel[0] * alpha, pixel[1] * alpha, pixel[2] * alpha, alpha]
}

/// Clamped bilinear read of one channel of the premultiplied `P` plane.
///
/// Source coordinates are clamped to `[0.5, W - 0.5] x [0.5, H - 0.5]`;
/// interpolation is the f32 x-then-y lerp of the four premultiplied neighbours.
/// Only the requested channel is read, and the sampler never premultiplies
/// again (the plane it reads is already premultiplied).
fn bilinear_channel(
    premultiplied: &[[f32; 4]],
    width: usize,
    height: usize,
    source: [f32; 2],
    channel: usize,
) -> f32 {
    let sample_x = source[0].clamp(0.5, width as f32 - 0.5);
    let sample_y = source[1].clamp(0.5, height as f32 - 0.5);
    let fx = sample_x - 0.5;
    let fy = sample_y - 0.5;
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(width - 1);
    let y1 = (y0 + 1).min(height - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let top_left = premultiplied[y0 * width + x0][channel];
    let top_right = premultiplied[y0 * width + x1][channel];
    let bottom_left = premultiplied[y1 * width + x0][channel];
    let bottom_right = premultiplied[y1 * width + x1][channel];
    let top = top_left * (1.0 - tx) + top_right * tx;
    let bottom = bottom_left * (1.0 - tx) + bottom_right * tx;
    top * (1.0 - ty) + bottom * ty
}

/// Clamps an integer tap index into a non-empty axis.
#[inline]
fn clamp_tap(index: isize, length: usize) -> usize {
    index.clamp(0, length as isize - 1) as usize
}

/// Unpremultiplies one premultiplied sample and applies the straight-RGB
/// vignette alpha-neutrally. The shared coverage helper canonicalizes zero
/// alpha to transparent black and clamps alpha into `[0, 1]`.
fn finish_premultiplied(
    premultiplied: [f32; 4],
    width: usize,
    height: usize,
    column: usize,
    row: usize,
    grade: PrismBlurGrade,
) -> [f32; 4] {
    let straight = straight_rgba_from_premultiplied(premultiplied);
    if grade.vignette_size == 0.0 {
        return straight;
    }
    let mask = vignette_mask(
        width,
        height,
        column,
        row,
        grade.vignette_size,
        grade.vignette_sharpness,
    );
    [
        straight[0] * mask,
        straight[1] * mask,
        straight[2] * mask,
        straight[3],
    ]
}

// Process one tap across a contiguous run, keeping the original summation
// order per pixel. The same loop handles both axes without strided reads.
#[inline]
fn accumulate(sample: [f32; 4], output: &mut [f32; 4], weight: f32) {
    for channel in 0..4 {
        output[channel] += weight * sample[channel];
    }
}

fn accumulate_row(input: &[[f32; 4]], output: &mut [[f32; 4]], weight: f32, offset: isize) {
    let width = input.len();
    let left = offset.saturating_neg().max(0) as usize;
    let right = offset.max(0) as usize;
    let (head, body) = output.split_at_mut(left.min(width));
    let (body, tail) = body.split_at_mut(body.len().saturating_sub(right));
    for dst in head {
        accumulate(input[0], dst, weight);
    }
    for (dst, &src) in body.iter_mut().zip(&input[right.min(width)..]) {
        accumulate(src, dst, weight);
    }
    for dst in tail {
        accumulate(input[width - 1], dst, weight);
    }
}

/// Applies the Prism Blur v2 CPU Float32 pipeline to one whole straight-alpha
/// frame. The grade is validated at construction and canonicalized.
///
/// Returns [`PrismBlurError::FrameDimensions`] for zero/overflowed dimensions or
/// a buffer length that does not match `width * height`. The identity grade
/// returns `Ok(())` without reading or rewriting any pixel value.
///
/// # Errors
///
/// Returns [`PrismBlurError::FrameDimensions`] for an invalid frame grid.
pub fn prism_blur_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &PrismBlurGrade,
) -> Result<(), PrismBlurError> {
    if width == 0 || height == 0 || width.checked_mul(height) != Some(pixels.len()) {
        return Err(PrismBlurError::FrameDimensions);
    }
    if grade.is_identity() {
        return Ok(());
    }
    let mut checkpoint = || Ok::<(), Infallible>(());
    let _ = apply_prism_blur_f32_controlled(pixels, width, height, *grade, &mut checkpoint);
    Ok(())
}

/// Applies the v2 pipeline in place to one full-frame CPU Float32 buffer with
/// cooperative cancellation.
///
/// Scratch discipline: at most two full-frame RGBA f32 working planes. `a` holds
/// the premultiplied `P` (or `T = P` without dispersion); the horizontal blur
/// writes `b`; the vertical blur writes back into `a`; the final
/// unpremultiply/vignette pass writes the caller's buffer. When dispersion is
/// active its `T` plane temporarily reuses the caller-owned (private) working
/// buffer. With blur inactive only plane `a` is allocated, and an identity grade
/// (never emitted into a graph) allocates none.
///
/// Checkpoints fire once before work, once per row in every pass, and once after
/// the final pass. A checkpoint error is propagated immediately; as with every
/// controlled kernel, the caller owns the partially written private buffer and
/// must not publish it. Returns `Ok(false)` for zero-sized or mismatched buffers
/// without touching them.
///
/// # Errors
///
/// Propagates the first error returned by `checkpoint`.
pub(crate) fn apply_prism_blur_f32_controlled<E>(
    working: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: PrismBlurGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    checkpoint()?;
    let Some(pixel_count) = width.checked_mul(height) else {
        return Ok(false);
    };
    if pixel_count == 0 || working.len() != pixel_count {
        return Ok(false);
    }
    if grade.is_identity() {
        return Ok(true);
    }

    let dispersion = grade.is_dispersion_active();
    let blur = grade.is_blur_active();

    // Pass 1: premultiply straight input once into plane A (`P`).
    let mut a = vec![[0.0_f32; 4]; pixel_count];
    for row in 0..height {
        checkpoint()?;
        let row_start = row * width;
        for column in 0..width {
            let index = row_start + column;
            a[index] = premultiply_rgba(working[index]);
        }
    }

    // Pass 2: radial dispersion from `P` into `T`. Without dispersion A already
    // holds `T = P`; with dispersion the private working buffer temporarily
    // holds the premultiplied `T` plane so only two full-frame planes exist.
    if dispersion {
        let position = grade.position();
        let aberration_distance = grade.aberration_distance();
        let aberration_strength = grade.aberration_strength();
        for row in 0..height {
            checkpoint()?;
            let row_start = row * width;
            for column in 0..width {
                let index = row_start + column;
                let geometry = dispersion_geometry(
                    width,
                    height,
                    position,
                    aberration_distance,
                    aberration_strength,
                    column,
                    row,
                );
                let red_source = [geometry.red_source[0] as f32, geometry.red_source[1] as f32];
                let blue_source = [
                    geometry.blue_source[0] as f32,
                    geometry.blue_source[1] as f32,
                ];
                let center = a[index];
                working[index] = [
                    bilinear_channel(&a, width, height, red_source, 0),
                    center[1],
                    bilinear_channel(&a, width, height, blue_source, 2),
                    center[3],
                ];
            }
        }
    }

    // Passes 3 and 4: separable Gaussian blur, horizontal then vertical. The
    // horizontal read comes from `T` (working when dispersion ran, else A); the
    // vertical read comes only from B, so it can safely write the result into A.
    if blur {
        let (weights, radius) = gaussian_kernel(grade.blur_strength());
        let mut b = vec![[0.0_f32; 4]; pixel_count];
        let source = if dispersion { &*working } else { &a };
        for (src, dst) in source.chunks_exact(width).zip(b.chunks_exact_mut(width)) {
            checkpoint()?;
            for (tap, &weight) in weights.iter().enumerate() {
                accumulate_row(src, dst, weight, tap as isize - radius as isize);
            }
        }
        for (row, dst) in a.chunks_exact_mut(width).enumerate() {
            checkpoint()?;
            dst.fill([0.0; 4]);
            for (tap, &weight) in weights.iter().enumerate() {
                let source_row = clamp_tap(row as isize + tap as isize - radius as isize, height);
                let start = source_row * width;
                accumulate_row(&b[start..start + width], dst, weight, 0);
            }
        }
    }

    // Final pass: unpremultiply and apply the straight-RGB vignette. With
    // dispersion but no blur, `T` is still in the private working buffer and is
    // finished in place; otherwise the premultiplied `B1` (or `T = P`) is in A.
    if dispersion && !blur {
        for row in 0..height {
            checkpoint()?;
            let row_start = row * width;
            for column in 0..width {
                let index = row_start + column;
                let sample = working[index];
                working[index] = finish_premultiplied(sample, width, height, column, row, grade);
            }
        }
    } else {
        for row in 0..height {
            checkpoint()?;
            let row_start = row * width;
            for column in 0..width {
                let index = row_start + column;
                working[index] = finish_premultiplied(a[index], width, height, column, row, grade);
            }
        }
    }
    checkpoint()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT_POSITION: [f32; 2] = PRISM_BLUR_DEFAULT_POSITION;

    fn make_grade(
        blur_strength: f32,
        aberration_distance: f32,
        aberration_strength: f32,
        vignette_size: f32,
        vignette_sharpness: f32,
    ) -> PrismBlurGrade {
        PrismBlurGrade::new(
            DEFAULT_POSITION,
            blur_strength,
            aberration_distance,
            aberration_strength,
            vignette_size,
            vignette_sharpness,
        )
        .expect("valid test grade")
    }

    fn apply(frame: &mut [[f32; 4]], width: usize, height: usize, grade: PrismBlurGrade) {
        prism_blur_frame_f32(frame, width, height, &grade).expect("valid frame");
    }

    fn assert_close(actual: &[[f32; 4]], expected: &[[f32; 4]], tolerance: f32, label: &str) {
        assert_eq!(actual.len(), expected.len(), "{label}: length");
        for (index, (a, e)) in actual.iter().zip(expected).enumerate() {
            for channel in 0..4 {
                assert!(
                    (a[channel] - e[channel]).abs() <= tolerance,
                    "{label}: pixel {index} channel {channel}: expected {e:?}, got {a:?}"
                );
            }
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

    fn hash_bytes(grade: PrismBlurGrade) -> Vec<u8> {
        let mut hasher = RecordingHasher::default();
        grade.hash_controls(&mut hasher);
        hasher.bytes
    }

    // ---------------------------------------------------------------------
    // Grade validation, canonical zero, hash and identity.
    // ---------------------------------------------------------------------

    #[test]
    fn grade_defaults_ranges_and_validation_order_are_exact() {
        let default = PrismBlurGrade::default();
        assert_eq!(default.position(), [0.5, 0.5]);
        assert_eq!(default.blur_strength(), 0.2);
        assert_eq!(default.aberration_distance(), 0.05);
        assert_eq!(default.aberration_strength(), 0.4);
        assert_eq!(default.vignette_size(), 0.1);
        assert_eq!(default.vignette_sharpness(), 5.0);
        assert_eq!(
            default.effective_controls(),
            [0.5, 0.5, 0.2, 0.05, 0.4, 0.1, 5.0]
        );
        assert!(!default.is_identity(), "workbook default must be active");

        // Inclusive hard-range boundaries are accepted.
        let boundaries = [
            ([0.0, 0.0], 0.0, 0.0, 0.0, 0.0, 0.0),
            ([1.0, 1.0], 1.0, 0.25, 1.0, 1.0, 16.0),
        ];
        for (position, b, d, s, v, q) in boundaries {
            let grade = PrismBlurGrade::new(position, b, d, s, v, q).expect("boundary grade");
            assert_eq!(grade.position(), position);
            assert_eq!(grade.aberration_distance(), d);
            assert_eq!(grade.vignette_sharpness(), q);
        }

        // Just-over and just-under values are rejected with the parameter name.
        for (position, b, d, s, v, q, name) in [
            ([1.0001, 0.5], 0.0, 0.0, 0.0, 0.0, 0.0, "position.x"),
            ([0.5, -0.0001], 0.0, 0.0, 0.0, 0.0, 0.0, "position.y"),
            ([0.5, 0.5], 1.0001, 0.0, 0.0, 0.0, 0.0, "blur_strength"),
            ([0.5, 0.5], -0.0001, 0.0, 0.0, 0.0, 0.0, "blur_strength"),
            (
                [0.5, 0.5],
                0.0,
                0.2501,
                0.0,
                0.0,
                0.0,
                "aberration_distance",
            ),
            (
                [0.5, 0.5],
                0.0,
                -0.0001,
                0.0,
                0.0,
                0.0,
                "aberration_distance",
            ),
            (
                [0.5, 0.5],
                0.0,
                0.0,
                1.0001,
                0.0,
                0.0,
                "aberration_strength",
            ),
            ([0.5, 0.5], 0.0, 0.0, 0.0, 1.0001, 0.0, "vignette_size"),
            (
                [0.5, 0.5],
                0.0,
                0.0,
                0.0,
                0.0,
                16.0001,
                "vignette_sharpness",
            ),
        ] {
            assert_eq!(
                PrismBlurGrade::new(position, b, d, s, v, q),
                Err(PrismBlurError::OutOfRange { parameter: name }),
                "{name}"
            );
        }

        // Non-finite values are NonFinite, not OutOfRange, for every component.
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                PrismBlurGrade::new([value, 0.5], 0.0, 0.0, 0.0, 0.0, 0.0),
                Err(PrismBlurError::NonFinite { parameter: "position.x" })
            );
            assert_eq!(
                PrismBlurGrade::new([0.5, value], 0.0, 0.0, 0.0, 0.0, 0.0),
                Err(PrismBlurError::NonFinite { parameter: "position.y" })
            );
            for (name, b, d, s, v, q) in [
                ("blur_strength", value, 0.0, 0.0, 0.0, 0.0),
                ("aberration_distance", 0.0, value, 0.0, 0.0, 0.0),
                ("aberration_strength", 0.0, 0.0, value, 0.0, 0.0),
                ("vignette_size", 0.0, 0.0, 0.0, value, 0.0),
                ("vignette_sharpness", 0.0, 0.0, 0.0, 0.0, value),
            ] {
                assert_eq!(
                    PrismBlurGrade::new(DEFAULT_POSITION, b, d, s, v, q),
                    Err(PrismBlurError::NonFinite { parameter: name }),
                    "{name}"
                );
            }
        }

        // Fixed validation order: position.x before position.y before blur...
        assert_eq!(
            PrismBlurGrade::new([f32::NAN, 2.0], 2.0, 2.0, 2.0, 2.0, 2.0),
            Err(PrismBlurError::NonFinite { parameter: "position.x" })
        );

        // Negative zero is canonicalised for every component, so == and hash
        // agree with the positive-zero grade.
        let negative_zero = PrismBlurGrade::new([-0.0, -0.0], -0.0, -0.0, -0.0, -0.0, -0.0)
            .expect("negative zero is in range");
        for value in negative_zero.effective_controls() {
            assert_eq!(value.to_bits(), 0);
            assert_eq!(value, 0.0);
        }
        let zero_grade =
            PrismBlurGrade::new([0.0, 0.0], 0.0, 0.0, 0.0, 0.0, 0.0).expect("positive-zero grade");
        assert_eq!(negative_zero, zero_grade);
        assert_eq!(hash_bytes(negative_zero), hash_bytes(zero_grade));
    }

    #[test]
    fn hash_hashes_all_seven_values_in_order_and_changes_with_each() {
        let default = PrismBlurGrade::default();
        let bytes = hash_bytes(default);
        assert_eq!(
            bytes.len(),
            28,
            "seven f32 bits, no tag inside hash_controls"
        );
        let expected: Vec<u8> = default
            .effective_controls()
            .into_iter()
            .flat_map(|value| value.to_bits().to_le_bytes())
            .collect();
        assert_eq!(bytes, expected);

        // Every one of the seven values changes the hash bits.
        let variants = [
            PrismBlurGrade { position: [0.51, 0.5], ..default },
            PrismBlurGrade { position: [0.5, 0.51], ..default },
            PrismBlurGrade { blur_strength: 0.21, ..default },
            PrismBlurGrade { aberration_distance: 0.051, ..default },
            PrismBlurGrade { aberration_strength: 0.41, ..default },
            PrismBlurGrade { vignette_size: 0.11, ..default },
            PrismBlurGrade { vignette_sharpness: 5.1, ..default },
        ];
        for (index, variant) in variants.into_iter().enumerate() {
            assert_ne!(
                hash_bytes(variant),
                bytes,
                "variant {index} must change hash"
            );
        }

        // Inactive mechanism fields are still hashed: position with dispersion
        // off and sharpness with vignette off are distinct keys.
        let idle = make_grade(0.0, 0.0, 0.0, 0.0, 5.0);
        assert_ne!(
            hash_bytes(idle),
            hash_bytes(PrismBlurGrade { position: [0.25, 0.75], ..idle })
        );
        assert_ne!(
            hash_bytes(idle),
            hash_bytes(PrismBlurGrade { vignette_sharpness: 6.0, ..idle })
        );
    }

    #[test]
    fn identity_is_exact_mechanism_neutrality_only() {
        assert!(!PrismBlurGrade::default().is_identity());
        assert!(make_grade(0.0, 0.0, 0.0, 0.0, 0.0).is_identity());
        assert!(make_grade(0.0, 0.25, 0.0, 0.0, 0.0).is_identity());
        assert!(make_grade(0.0, 0.0, 1.0, 0.0, 0.0).is_identity());
        assert!(!make_grade(0.0, 0.25, 1.0, 0.0, 0.0).is_identity());
        assert!(!make_grade(0.2, 0.0, 0.0, 0.0, 0.0).is_identity());
        assert!(!make_grade(0.0, 0.0, 0.0, 0.1, 0.0).is_identity());
        assert!(!make_grade(0.0, 0.0, 0.0, 0.99, 16.0).is_identity());

        // Position and sharpness never make an otherwise neutral grade active.
        assert!(PrismBlurGrade::new([0.0, 1.0], 0.0, 0.25, 0.0, 0.0, 16.0)
            .expect("valid")
            .is_identity());
        // q=0 and v=0 are valid and neutral; b=0,d=0,s=0 boundaries are valid.
        assert!(make_grade(0.0, 0.0, 0.0, 0.0, 0.0).is_identity());

        // Tiny positive values are active (no epsilon shortcut).
        let tiny = make_grade(1.0e-12, 1.0e-12, 1.0e-12, 1.0e-12, 5.0);
        assert!(!tiny.is_identity());
        assert!(!make_grade(1.0e-12, 0.0, 0.0, 0.0, 0.0).is_identity());
        assert!(!make_grade(0.0, 0.25, 1.0e-12, 0.0, 0.0).is_identity());
        assert!(!make_grade(0.0, 0.0, 0.0, 1.0e-12, 0.0).is_identity());
    }

    // ---------------------------------------------------------------------
    // Pinned clean-room reference values.
    // ---------------------------------------------------------------------

    #[test]
    fn dispersion_geometry_matches_pinned_clean_room_reference() {
        let default = PrismBlurGrade::default();
        let at = |width, height, column, row| {
            dispersion_geometry(
                width,
                height,
                default.position(),
                default.aberration_distance(),
                default.aberration_strength(),
                column,
                row,
            )
        };

        // 1920x1080 default corner: r≈.999382, k≈10.793 px.
        let corner = at(1920, 1080, 0, 0);
        assert!((corner.r - 0.999_381_8).abs() < 1.0e-6, "r: {}", corner.r);
        assert!((corner.k - 10.793_324).abs() < 1.0e-4, "k: {}", corner.k);
        assert!((corner.red_source[0] - 9.908_113).abs() < 1.0e-3);
        assert!((corner.red_source[1] - 5.789_919).abs() < 1.0e-3);
        assert!((corner.blue_source[0] + 8.908_113).abs() < 1.0e-3);
        assert!((corner.blue_source[1] + 4.789_919).abs() < 1.0e-3);
        let side = at(1920, 1080, 0, 540);
        assert!((side.r - 0.871_121_7).abs() < 1.0e-6);
        assert!((side.k - 9.408_114).abs() < 1.0e-4);

        // 256x144 default corner: r≈.995364, k≈1.4333 px, red in / blue clamped.
        let small = at(256, 144, 0, 0);
        assert!((small.r - 0.995_364_35).abs() < 1.0e-6);
        assert!((small.k - 1.433_324_7).abs() < 1.0e-4);
        assert!((small.red_source[0] - 1.750_166).abs() < 1.0e-4);
        assert!((small.red_source[1] - 1.201_073_6).abs() < 1.0e-4);
        assert!((small.blue_source[0] + 0.750_166).abs() < 1.0e-4);
        assert!((small.blue_source[1] + 0.201_073_6).abs() < 1.0e-4);
        let near_center = at(256, 144, 127, 72);
        assert!((near_center.r - 0.004_814_82).abs() < 1.0e-6);
        assert!((near_center.k - 0.006_933_34).abs() < 1.0e-6);
        // a_px = .05 * .5 * 144 = 3.6 px at 256x144; at s=.4, k <= 1.44 px.
        assert!(small.k <= 0.4 * 3.6);

        // Exact centre has no 0/0: unit vector and shifts are zero.
        let centre = at(9, 9, 4, 4);
        assert_eq!(centre.k, 0.0);
        assert_eq!(centre.r, 0.0);
        assert_eq!(centre.red_source, [4.5, 4.5]);
        assert_eq!(centre.blue_source, [4.5, 4.5]);

        // r saturates at the half-diagonal; a_px uses the short side.
        let saturated = dispersion_geometry(5, 5, [0.0, 0.0], 0.25, 1.0, 4, 4);
        assert_eq!(saturated.r, 1.0);
        assert!((saturated.k - 0.625).abs() < 1.0e-12, "0.25*0.5*5 = 0.625");
        let landscape = dispersion_geometry(200, 100, [0.0, 0.0], 0.25, 1.0, 0, 0);
        let portrait = dispersion_geometry(100, 200, [0.0, 0.0], 0.25, 1.0, 0, 0);
        assert_eq!(landscape.r, portrait.r);
        assert_eq!(landscape.k, portrait.k);
        let expected_k = 0.25 * 0.5 * 100.0 * landscape.r;
        assert!((landscape.k - expected_k).abs() < 1.0e-12);

        // Moving the position moves the radial origin without translating q.
        let moved = dispersion_geometry(256, 144, [0.25, 0.5], 0.05, 0.4, 0, 0);
        assert_ne!(moved.red_source, small.red_source);
        assert_ne!(moved.blue_source, small.blue_source);
    }

    #[test]
    fn gaussian_kernel_has_design_taps_weights_and_tiny_sigma_behavior() {
        let default = make_grade(0.2, 0.0, 0.0, 0.0, 0.0);
        let (weights, radius) = gaussian_kernel(default.blur_strength());
        assert_eq!(radius, 8, "ceil(3 * 12 * .2) = 8");
        assert_eq!(weights.len(), 17);
        let sum: f64 = weights.iter().map(|weight| f64::from(*weight)).sum();
        assert!(
            (sum - 1.0).abs() < 2.0e-7,
            "f32-normalized weights sum to 1: {sum}"
        );
        assert!(weights.iter().all(|weight| weight.is_finite() && *weight > 0.0));
        for tap in 0..weights.len() {
            assert_eq!(
                weights[tap].to_bits(),
                weights[weights.len() - 1 - tap].to_bits(),
                "kernel is symmetric at tap {tap}"
            );
        }
        // k=0 is the largest weight, and weights decrease monotonically outward.
        for tap in (weights.len() / 2 + 1)..weights.len() {
            assert!(
                weights[tap] <= weights[tap - 1],
                "monotone tail at tap {tap}"
            );
        }

        // b=1 gives sigma=12, N=36 and 73 taps per axis.
        let (max_weights, max_radius) = gaussian_kernel(1.0);
        assert_eq!(max_radius, 36);
        assert_eq!(max_weights.len(), 73);
        assert_eq!(max_radius, PRISM_BLUR_MAX_GAUSSIAN_RADIUS);
        let max_sum: f64 = max_weights.iter().map(|weight| f64::from(*weight)).sum();
        assert!((max_sum - 1.0).abs() < 2.0e-7);
        assert!(max_weights.iter().all(|weight| weight.is_finite() && *weight > 0.0));
        assert!((0.5 * 12.0f64.powi(2)).exp() > 0.0);
        // Fixed sigma in pixels: sigma(0.2)=2.4 and sigma(1)=12, independent of
        // frame size; N at .5 is ceil(18)=18.
        let (half_weights, half_radius) = gaussian_kernel(0.5);
        assert_eq!(half_radius, 18);
        assert_eq!(half_weights.len(), 37);

        // A tiny positive strength derives at least one tap and never divides by
        // zero; the center tap gets all the normalized mass at this scale.
        let (tiny_weights, tiny_radius) = gaussian_kernel(1.0e-12);
        assert_eq!(tiny_radius, 1);
        assert_eq!(tiny_weights, vec![0.0, 1.0, 0.0]);
        assert_eq!(tiny_radius, 1, "ceil of a positive number is at least one");
    }

    #[test]
    fn vignette_mask_matches_pinned_values_and_is_frame_centred() {
        // Default v=.1, q=5: corner masks from the clean-room formula.
        let corner_256 = vignette_mask(256, 144, 0, 0, 0.1, 5.0);
        assert!((corner_256 - 0.939_943_15).abs() < 2.0e-6, "{corner_256}");
        let corner_hd = vignette_mask(1920, 1080, 0, 0, 0.1, 5.0);
        assert!((corner_hd - 0.935_826_1).abs() < 2.0e-6, "{corner_hd}");
        // Side midpoint and centre are untouched at the default onset .9.
        assert_eq!(vignette_mask(256, 144, 0, 72, 0.1, 5.0), 1.0);
        assert_eq!(vignette_mask(256, 144, 128, 72, 0.1, 5.0), 1.0);
        assert_eq!(vignette_mask(9, 9, 4, 4, 0.1, 5.0), 1.0);

        // v=0 removes the vignette for every q; q=0 is a valid soft ramp.
        for q in [0.0_f32, 1.0, 5.0, 16.0] {
            for (x, y) in [(0, 0), (0, 72), (128, 72)] {
                assert_eq!(vignette_mask(256, 144, x, y, 0.0, q), 1.0);
            }
        }
        assert!(vignette_mask(256, 144, 0, 0, 1.0, 0.0) > 0.0);

        // Higher q narrows the transition and never brightens a dark corner.
        // (The extreme corner is saturated at both q=5 and q=16; the difference
        // is visible inside the transition band, e.g. at x=50, y=35.)
        let mid = vignette_mask(256, 144, 50, 35, 0.5, 5.0);
        let hard = vignette_mask(256, 144, 50, 35, 0.5, 16.0);
        assert!(hard < mid, "q=16 narrows the ramp: {hard} vs {mid}");
        assert!(vignette_mask(256, 144, 0, 0, 0.5, 5.0) < vignette_mask(256, 144, 0, 0, 0.5, 0.0));
        for (x, y) in [(0, 0), (30, 20), (60, 40)] {
            let mut previous = f32::INFINITY;
            for q in [0.0_f32, 1.0, 5.0, 16.0] {
                let mask = vignette_mask(256, 144, x, y, 0.5, q);
                assert!(mask <= previous, "q monotone at ({x},{y})");
                previous = mask;
            }
        }

        // Larger v moves the onset inward and darkens corners more.
        assert!(vignette_mask(256, 144, 0, 0, 0.3, 5.0) < vignette_mask(256, 144, 0, 0, 0.1, 5.0));
        // A 9x9 frame's corner is at t=.889, inside the default onset .9, so the
        // default vignette is a no-op there; a 19x13 corner is past onset.
        assert_eq!(vignette_mask(9, 9, 0, 0, 0.1, 5.0), 1.0);
        assert!(vignette_mask(19, 13, 0, 0, 0.1, 5.0) < 1.0);
        assert_eq!(
            vignette_mask(9, 9, 0, 0, 1.0, 5.0),
            0.0,
            "v=1 corner reaches black"
        );
        assert_eq!(
            vignette_mask(9, 9, 4, 4, 1.0, 5.0),
            1.0,
            "v=1 centre stays clear"
        );

        // Frame-centred: position is not an input to the mask at all; corners of
        // a landscape frame are at t≈.9946, so mask is position-invariant.
        assert!(vignette_mask(256, 144, 0, 0, 1.0, 16.0).abs() < 1.0e-6);
    }

    // ---------------------------------------------------------------------
    // Frame API, alpha/HDR discipline, degenerate frames.
    // ---------------------------------------------------------------------

    #[test]
    fn identity_frame_api_preserves_every_bit_and_rejects_bad_grids() {
        let mut frame = vec![
            [0.25, -3.0, 42.0, 0.0],
            [1.0, 2.0, 3.0, 2.5],
            [-8.0, 0.125, 0.0, 0.25],
            [0.5, 0.5, 0.5, 1.0],
        ];
        let original = frame.clone();
        // d=.25 with s=0, and d=0 with s=.9, are both neutral when b=v=0.
        for neutral in [
            make_grade(0.0, 0.25, 0.0, 0.0, 16.0),
            make_grade(0.0, 0.0, 0.9, 0.0, 0.0),
        ] {
            assert!(neutral.is_identity());
            prism_blur_frame_f32(&mut frame, 2, 2, &neutral).expect("identity frame");
            for (before, after) in original.iter().zip(&frame) {
                for channel in 0..4 {
                    assert_eq!(before[channel].to_bits(), after[channel].to_bits());
                }
            }
        }

        // Invalid grids return the typed dimensions error without touching data.
        for (width, height) in [(0, 4), (4, 0), (0, 0), (3, 2), (usize::MAX, 2)] {
            let before = frame.clone();
            assert_eq!(
                prism_blur_frame_f32(&mut frame, width, height, &PrismBlurGrade::default()),
                Err(PrismBlurError::FrameDimensions)
            );
            assert_eq!(frame, before);
        }
        assert_eq!(
            prism_blur_frame_f32(&mut [], 0, 0, &PrismBlurGrade::default()),
            Err(PrismBlurError::FrameDimensions)
        );
    }

    #[test]
    fn active_path_canonicalizes_alpha_and_preserves_hdr_and_negative_rgb() {
        // v>0 makes the active path run; at 1x1 the centre mask is exactly 1.
        let pure_vignette = make_grade(0.0, 0.0, 0.0, 0.5, 5.0);
        // 1x1: centre pixel mask is exactly 1, so only active canonicalisation
        // remains. alpha=2 clamps to 1 and straight RGB is retained.
        let mut frame = [[1.5_f32, -2.0, 8.0, 2.0]];
        apply(&mut frame, 1, 1, pure_vignette);
        assert_eq!(frame[0], [1.5, -2.0, 8.0, 1.0]);
        // Hidden RGB under zero/negative alpha is zeroed by the shared helper.
        let mut frame = [[9.0_f32, 9.0, 9.0, 0.0]];
        apply(&mut frame, 1, 1, pure_vignette);
        assert_eq!(frame[0], [0.0; 4]);
        let mut frame = [[9.0_f32, 9.0, 9.0, -1.0]];
        apply(&mut frame, 1, 1, pure_vignette);
        assert_eq!(frame[0], [0.0; 4]);

        // Active path preserves finite negative/HDR RGB without clamping: a
        // constant opaque HDR field stays constant under pure blur.
        let mut frame = vec![[-2.0_f32, 8.0, 0.25, 1.0]; 49];
        let blurred = frame.clone();
        apply(&mut frame, 7, 7, make_grade(0.5, 0.0, 0.0, 0.0, 0.0));
        assert_close(&frame, &blurred, 2.0e-5, "HDR constant field");

        // Vignette multiplies straight RGB by a nonnegative mask and leaves
        // alpha unchanged (including half alpha): 9x9 corner mask < 1.
        let mut frame = vec![[0.8_f32, -0.4, 2.0, 0.5]; 81];
        apply(&mut frame, 9, 9, make_grade(0.0, 0.0, 0.0, 0.5, 5.0));
        let corner = frame[0];
        let mask = vignette_mask(9, 9, 0, 0, 0.5, 5.0);
        assert!((corner[0] - 0.8 * mask).abs() < 1.0e-6, "{corner:?}");
        assert!(
            (corner[1] + 0.4 * mask).abs() < 1.0e-6,
            "negative RGB is not clamped"
        );
        assert_eq!(corner[3], 0.5, "vignette must not fade alpha");
        // The centre pixel is outside the onset and stays bit-identical.
        assert_eq!(frame[40], [0.8, -0.4, 2.0, 0.5]);
    }

    // ---------------------------------------------------------------------
    // Independent stage-by-stage oracle used by the formula/composition tests.
    // ---------------------------------------------------------------------

    fn oracle(
        frame: &[[f32; 4]],
        width: usize,
        height: usize,
        grade: PrismBlurGrade,
    ) -> Vec<[f32; 4]> {
        // 1. Premultiply straight input once.
        let mut p = frame
            .iter()
            .map(|pixel| {
                let a = pixel[3].clamp(0.0, 1.0);
                [pixel[0] * a, pixel[1] * a, pixel[2] * a, a]
            })
            .collect::<Vec<[f32; 4]>>();

        // 2. Dispersion: red/blue independent bilinear reads, green/alpha central.
        if grade.aberration_distance() > 0.0 && grade.aberration_strength() > 0.0 {
            let w = width as f64;
            let h = height as f64;
            let cx = f64::from(grade.position()[0]) * w;
            let cy = f64::from(grade.position()[1]) * h;
            let half_diag = 0.5 * (w * w + h * h).sqrt();
            let a_px = f64::from(grade.aberration_distance()) * 0.5 * w.min(h);
            let strength = f64::from(grade.aberration_strength());
            let mut t = vec![[0.0_f32; 4]; p.len()];
            for y in 0..height {
                for x in 0..width {
                    let index = y * width + x;
                    let qx = x as f64 + 0.5;
                    let qy = y as f64 + 0.5;
                    let dx = qx - cx;
                    let dy = qy - cy;
                    let dist = (dx * dx + dy * dy).sqrt();
                    let r = if dist > 0.0 {
                        (dist / half_diag).min(1.0)
                    } else {
                        0.0
                    };
                    let (ux, uy) = if dist > 0.0 {
                        (dx / dist, dy / dist)
                    } else {
                        (0.0, 0.0)
                    };
                    let k = strength * a_px * r;
                    let sample = |source: [f64; 2], channel: usize| -> f32 {
                        let sx = (source[0] as f32).clamp(0.5, width as f32 - 0.5);
                        let sy = (source[1] as f32).clamp(0.5, height as f32 - 0.5);
                        let fx = sx - 0.5;
                        let fy = sy - 0.5;
                        let x0 = fx.floor() as usize;
                        let y0 = fy.floor() as usize;
                        let x1 = (x0 + 1).min(width - 1);
                        let y1 = (y0 + 1).min(height - 1);
                        let tx = fx - x0 as f32;
                        let ty = fy - y0 as f32;
                        let top = p[y0 * width + x0][channel] * (1.0 - tx)
                            + p[y0 * width + x1][channel] * tx;
                        let bottom = p[y1 * width + x0][channel] * (1.0 - tx)
                            + p[y1 * width + x1][channel] * tx;
                        top * (1.0 - ty) + bottom * ty
                    };
                    t[index] = [
                        sample([qx - k * ux, qy - k * uy], 0),
                        p[index][1],
                        sample([qx + k * ux, qy + k * uy], 2),
                        p[index][3],
                    ];
                }
            }
            p = t;
        }

        // 3. Separable Gaussian blur, horizontal then vertical.
        if grade.blur_strength() > 0.0 {
            let sigma = 12.0_f64 * f64::from(grade.blur_strength());
            let radius = (3.0 * sigma).ceil() as usize;
            let mut raw = Vec::new();
            let mut sum = 0.0_f64;
            for k in -(radius as isize)..=(radius as isize) {
                let scaled = k as f64 / sigma;
                let weight = (-0.5 * scaled * scaled).exp();
                raw.push(weight);
                sum += weight;
            }
            let weights = raw.into_iter().map(|weight| (weight / sum) as f32).collect::<Vec<f32>>();
            let clamp = |value: isize, limit: usize| value.clamp(0, limit as isize - 1) as usize;
            let mut horizontal = vec![[0.0_f32; 4]; p.len()];
            for y in 0..height {
                for x in 0..width {
                    let mut acc = [0.0_f32; 4];
                    for (tap, &weight) in weights.iter().enumerate() {
                        let k = tap as isize - radius as isize;
                        let sample = p[y * width + clamp(x as isize + k, width)];
                        for channel in 0..4 {
                            acc[channel] += weight * sample[channel];
                        }
                    }
                    horizontal[y * width + x] = acc;
                }
            }
            let mut blurred = vec![[0.0_f32; 4]; p.len()];
            for y in 0..height {
                for x in 0..width {
                    let mut acc = [0.0_f32; 4];
                    for (tap, &weight) in weights.iter().enumerate() {
                        let k = tap as isize - radius as isize;
                        let sample = horizontal[clamp(y as isize + k, height) * width + x];
                        for channel in 0..4 {
                            acc[channel] += weight * sample[channel];
                        }
                    }
                    blurred[y * width + x] = acc;
                }
            }
            p = blurred;
        }

        // 4. Unpremultiply with the shared helper, then 5. straight-RGB vignette.
        let mut out = Vec::with_capacity(p.len());
        for y in 0..height {
            for x in 0..width {
                let straight = straight_rgba_from_premultiplied(p[y * width + x]);
                let mut pixel = straight;
                if grade.vignette_size() > 0.0 {
                    let w = width as f64;
                    let h = height as f64;
                    let ux = ((x as f64 + 0.5) / w - 0.5) * 2.0;
                    let uy = ((y as f64 + 0.5) / h - 0.5) * 2.0;
                    let t = ((ux * ux + uy * uy).sqrt() / std::f64::consts::SQRT_2).min(1.0);
                    let v = f64::from(grade.vignette_size());
                    let onset = 1.0 - v;
                    let transition = 1.0 / (f64::from(grade.vignette_sharpness()) + 1.0);
                    let z = ((t - onset) / transition).clamp(0.0, 1.0);
                    let smooth = z * z * (3.0 - 2.0 * z);
                    let mask = (1.0 - v * smooth) as f32;
                    pixel[0] = straight[0] * mask;
                    pixel[1] = straight[1] * mask;
                    pixel[2] = straight[2] * mask;
                }
                out.push(pixel);
            }
        }
        out
    }

    fn mixed_frame(width: usize, height: usize) -> Vec<[f32; 4]> {
        let mut frame = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let u = x as f32 / (width - 1).max(1) as f32;
                let v = y as f32 / (height - 1).max(1) as f32;
                let alpha = match (x + 2 * y) % 7 {
                    0 => 0.0,
                    1 => 0.25,
                    2 => 0.5,
                    3 => 1.0,
                    4 => 0.75,
                    5 => 0.0,
                    _ => 1.0,
                };
                // Include extended-range and negative straight RGB values.
                frame.push([
                    -0.4 + 2.2 * u + 0.3 * v,
                    0.1 + 1.7 * v - 0.2 * u,
                    -0.25 + 0.9 * (u * v) + 0.5 * (1.0 - v),
                    alpha,
                ]);
            }
        }
        frame
    }

    #[test]
    fn stage_by_stage_oracle_matches_each_mechanism_and_combined_default() {
        let width = 29usize;
        let height = 23usize;
        let input = mixed_frame(width, height);
        let cases = [
            ("blur only b=.2", make_grade(0.2, 0.0, 0.0, 0.0, 0.0)),
            ("blur only b=1", make_grade(1.0, 0.0, 0.0, 0.0, 0.0)),
            ("dispersion only", make_grade(0.0, 0.25, 1.0, 0.0, 5.0)),
            ("vignette only", make_grade(0.0, 0.0, 0.0, 0.35, 5.0)),
            ("default all active", PrismBlurGrade::default()),
            ("all max", make_grade(1.0, 0.25, 1.0, 1.0, 16.0)),
            (
                "mixed",
                PrismBlurGrade::new([0.2, 0.8], 0.37, 0.13, 0.6, 0.45, 2.5).expect("mixed grade"),
            ),
            (
                "moved centre",
                PrismBlurGrade::new([0.75, 0.25], 0.2, 0.05, 0.4, 0.1, 5.0).expect("moved"),
            ),
        ];
        for (label, grade) in cases {
            let mut actual = input.clone();
            apply(&mut actual, width, height, grade);
            let expected = oracle(&input, width, height, grade);
            assert_close(&actual, &expected, 2.0e-5, label);
        }

        // Ordering matters: swapping dispersion and blur changes the result on a
        // non-uniform picture, so the passing oracle above is meaningful.
        let grade = make_grade(0.2, 0.25, 1.0, 0.2, 5.0);
        let mut blurred_first = input.clone();
        apply(
            &mut blurred_first,
            width,
            height,
            make_grade(0.2, 0.0, 0.0, 0.0, 0.0),
        );
        apply(
            &mut blurred_first,
            width,
            height,
            make_grade(0.0, 0.25, 1.0, 0.2, 5.0),
        );
        let mut ordered = input.clone();
        apply(&mut ordered, width, height, grade);
        assert_ne!(
            ordered, blurred_first,
            "dispersion -> blur is not blur -> dispersion"
        );
    }

    #[test]
    fn pure_blur_is_constant_preserving_symmetric_and_fixed_in_pixels() {
        // Constant opaque image stays constant at every border (clamped taps).
        for b in [0.2_f32, 1.0] {
            let mut frame = vec![[0.37_f32, 0.63, 1.1, 1.0]; 25 * 17];
            let original = frame.clone();
            apply(&mut frame, 25, 17, make_grade(b, 0.0, 0.0, 0.0, 0.0));
            assert_close(&frame, &original, 2.0e-5, "constant opaque field");
            assert!(
                frame.iter().all(|pixel| (pixel[3] - 1.0).abs() < 2.0e-5),
                "normalized weights keep opaque coverage within f32 roundoff"
            );
        }

        // Impulse in an opaque black 1D-ish frame: red profile equals the
        // normalized Gaussian weights, symmetric about the impulse.
        let width = 65usize;
        let mut frame = vec![[0.0_f32, 0.0, 0.0, 1.0]; width];
        frame[32] = [1.0, 0.0, 0.0, 1.0];
        apply(&mut frame, width, 1, make_grade(0.2, 0.0, 0.0, 0.0, 0.0));
        let (weights, radius) = gaussian_kernel(0.2);
        for offset in -(radius as isize)..=(radius as isize) {
            let index = (32isize + offset) as usize;
            let expected = weights[(offset + radius as isize) as usize];
            assert!(
                (frame[index][0] - expected).abs() < 2.0e-5,
                "profile at offset {offset}: expected {expected}, got {}",
                frame[index][0]
            );
            assert!(
                (frame[index][3] - 1.0).abs() < 2.0e-5,
                "opaque coverage stays within f32 weight roundoff"
            );
            assert_eq!(frame[index][1], 0.0);
            assert_eq!(frame[index][2], 0.0);
        }
        for offset in 1..=radius {
            assert_eq!(
                frame[32 - offset][0].to_bits(),
                frame[32 + offset][0].to_bits(),
                "symmetric impulse at offset {offset}"
            );
        }
        assert!(frame[0][0] == 0.0 && frame[width - 1][0] == 0.0);

        // 2D symmetry and clamp-to-edge spread: 33x33 impulse at the centre.
        let mut frame = vec![[0.0_f32, 0.0, 0.0, 1.0]; 33 * 33];
        frame[16 * 33 + 16] = [1.0, 0.0, 0.0, 1.0];
        apply(&mut frame, 33, 33, make_grade(0.5, 0.0, 0.0, 0.0, 0.0));
        assert!(frame[16 * 33 + 16][0] > 0.0);
        // The 33x33 frame spans +/-16 around the centre; the tap radius 18
        // clamps those outer taps to the edge, which the oracle covers.
        for offset in 1..=16usize {
            assert_eq!(
                frame[16 * 33 + (16 - offset)][0].to_bits(),
                frame[16 * 33 + (16 + offset)][0].to_bits(),
                "horizontal symmetry at {offset}"
            );
            assert_eq!(
                frame[(16 - offset) * 33 + 16][0].to_bits(),
                frame[(16 + offset) * 33 + 16][0].to_bits(),
                "vertical symmetry at {offset}"
            );
            assert_eq!(
                frame[16 * 33 + (16 - offset)][0].to_bits(),
                frame[(16 - offset) * 33 + 16][0].to_bits(),
                "isotropy at {offset}"
            );
        }
        // Kernel sigma is fixed in pixels, not relative to frame size: the
        // central 65x65 crop of a 129x129 impulse is bit-identical.
        let mut small = vec![[0.0_f32; 4]; 65 * 65];
        small[32 * 65 + 32] = [0.0, 1.0, 0.0, 1.0];
        apply(&mut small, 65, 65, make_grade(0.2, 0.0, 0.0, 0.0, 0.0));
        let mut large = vec![[0.0_f32; 4]; 129 * 129];
        large[64 * 129 + 64] = [0.0, 1.0, 0.0, 1.0];
        apply(&mut large, 129, 129, make_grade(0.2, 0.0, 0.0, 0.0, 0.0));
        for y in 0..65 {
            for x in 0..65 {
                assert_eq!(
                    small[y * 65 + x],
                    large[(y + 32) * 129 + (x + 32)],
                    "fixed-pixel sigma at ({x},{y})"
                );
            }
        }

        // Position is irrelevant to pure blur: same bits for any centre.
        let mut moved = vec![[0.0_f32; 4]; 33 * 33];
        moved[16 * 33 + 16] = [1.0, 0.0, 0.0, 1.0];
        let moved_grade = PrismBlurGrade::new([0.1, 0.9], 0.5, 0.0, 0.0, 0.0, 5.0).expect("valid");
        apply(&mut moved, 33, 33, moved_grade);
        let mut centred = vec![[0.0_f32; 4]; 33 * 33];
        centred[16 * 33 + 16] = [1.0, 0.0, 0.0, 1.0];
        apply(&mut centred, 33, 33, make_grade(0.5, 0.0, 0.0, 0.0, 0.0));
        // 0.5*0.5 + 0.5*0.5 = 0.5 exactly; the weight array is identical and no
        // geometry enters pure blur, so outputs are bit-equal.
        assert_eq!(moved, centred);
    }

    #[test]
    fn pure_dispersion_has_red_outward_blue_inward_green_and_alpha_central() {
        let width = 129usize;
        let height = 129usize;
        let mut frame = vec![[0.0_f32, 0.0, 0.0, 1.0]; width * height];
        // Impulse at (x=72, y=64): 8 px to the right of the geometric centre.
        frame[64 * width + 72] = [1.0, 0.5, 1.0, 1.0];
        let grade = make_grade(0.0, 0.25, 1.0, 0.0, 5.0);
        apply(&mut frame, width, height, grade);
        let row = |x: usize| frame[64 * width + x];
        // a_px = .25 * .5 * 129 = 16.125; k at t=8 is ~1.414 px.
        // Red is sampled from q - k*unit: content moves outward (x=73,74).
        assert!(
            row(74)[0] > 0.2,
            "red shifted outward to x=74: {:?}",
            row(74)
        );
        assert!(
            row(73)[0] > 0.3,
            "red shifted outward to x=73: {:?}",
            row(73)
        );
        assert_eq!(row(72)[0], 0.0, "red centre not at source x=72");
        assert_eq!(row(71)[0], 0.0);
        assert_eq!(row(70)[0], 0.0);
        // Blue is sampled from q + k*unit: content moves inward (x=70,71).
        assert!(
            row(71)[2] > 0.2,
            "blue shifted inward to x=71: {:?}",
            row(71)
        );
        assert!(
            row(70)[2] > 0.05,
            "blue shifted inward to x=70: {:?}",
            row(70)
        );
        assert_eq!(row(72)[2], 0.0, "blue centre not at source x=72");
        assert_eq!(row(73)[2], 0.0);
        assert_eq!(row(74)[2], 0.0);
        // Green is the central pixel only; alpha is central and opaque.
        assert_eq!(row(72)[1], 0.5);
        assert_eq!(row(71)[1], 0.0);
        assert_eq!(row(73)[1], 0.0);
        assert!(frame.iter().all(|pixel| pixel[3] == 1.0));
        // The directional profile matches the stage-by-stage oracle.
        let mut reference = vec![[0.0_f32, 0.0, 0.0, 1.0]; width * height];
        reference[64 * width + 72] = [1.0, 0.5, 1.0, 1.0];
        assert_close(
            &frame,
            &oracle(&reference, width, height, grade),
            2.0e-5,
            "dispersion",
        );
        // Approximate bilinear weights computed from the pinned geometry.
        assert!(
            (row(73)[0] - 0.409).abs() < 0.02,
            "red weight at x=73: {:?}",
            row(73)
        );
        assert!(
            (row(74)[0] - 0.768).abs() < 0.02,
            "red weight at x=74: {:?}",
            row(74)
        );
        assert!(
            (row(71)[2] - 0.763).abs() < 0.02,
            "blue weight at x=71: {:?}",
            row(71)
        );
        assert!(
            (row(70)[2] - 0.061).abs() < 0.02,
            "blue weight at x=70: {:?}",
            row(70)
        );
    }

    #[test]
    fn dispersion_clamps_at_edges_and_handles_zero_distance_or_strength() {
        // Edge clamp: at a 9x9 frame, the default top-left corner samples red
        // and blue beyond the frame; the clamped bilinear result must equal the
        // oracle with clamped coordinates and never wrap or zero-pad.
        let input = mixed_frame(9, 9);
        let mut actual = input.clone();
        apply(&mut actual, 9, 9, make_grade(0.0, 0.25, 1.0, 0.0, 0.0));
        assert_close(
            &actual,
            &oracle(&input, 9, 9, make_grade(0.0, 0.25, 1.0, 0.0, 0.0)),
            2.0e-5,
            "edge clamp",
        );
        // The corner blue sample clamps to (0.5, 0.5) and is finite.
        assert!(actual[0].iter().all(|value| value.is_finite()));
        // Moving the position changes pure-dispersion pixels.
        let mut moved = input.clone();
        let moved_grade =
            PrismBlurGrade::new([0.25, 0.75], 0.0, 0.25, 1.0, 0.0, 5.0).expect("valid");
        apply(&mut moved, 9, 9, moved_grade);
        assert_ne!(actual, moved, "position moves the radial origin");
        assert_close(
            &moved,
            &oracle(&input, 9, 9, moved_grade),
            2.0e-5,
            "moved position",
        );

        // d=0 or s=0 bypasses dispersion exactly: pure blur is bit-identical.
        let input = mixed_frame(17, 13);
        let mut baseline = input.clone();
        apply(&mut baseline, 17, 13, make_grade(0.2, 0.0, 0.0, 0.0, 0.0));
        for bypass in [
            make_grade(0.2, 0.25, 0.0, 0.0, 5.0),
            make_grade(0.2, 0.0, 1.0, 0.0, 5.0),
            PrismBlurGrade::new([0.9, 0.1], 0.2, 0.25, 0.0, 0.0, 16.0).expect("valid"),
        ] {
            let mut frame = input.clone();
            apply(&mut frame, 17, 13, bypass);
            assert_eq!(
                frame, baseline,
                "zero distance or strength must bypass dispersion"
            );
        }
        // With everything else off, d>0 & s=0 and d=0 & s>0 are neutral.
        for neutral in [
            make_grade(0.0, 0.25, 0.0, 0.0, 5.0),
            make_grade(0.0, 0.0, 1.0, 0.0, 5.0),
        ] {
            let mut frame = input.clone();
            apply(&mut frame, 17, 13, neutral);
            assert_eq!(frame, input);
        }

        // `vignette_sharpness` is inactive at v=0; the output is bit-identical.
        let mut first = input.clone();
        apply(&mut first, 17, 13, make_grade(0.0, 0.0, 0.0, 0.0, 0.0));
        let mut second = input.clone();
        apply(&mut second, 17, 13, make_grade(0.0, 0.0, 0.0, 0.0, 16.0));
        assert_eq!(first, second);
        assert_eq!(first, input);
    }

    fn pure_vignette_frame(width: usize, height: usize) -> Vec<[f32; 4]> {
        let mut frame = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let u = x as f32 / width as f32;
                let v = y as f32 / height as f32;
                frame.push([0.2 + 0.8 * u, 0.1 + 0.9 * v, -0.3 + 0.6 * (u + v), 0.75]);
            }
        }
        frame
    }

    #[test]
    fn pure_vignette_matches_oracle_pins_and_is_position_invariant() {
        let width = 19usize;
        let height = 13usize;
        let input = pure_vignette_frame(width, height);
        let vignette = make_grade(0.0, 0.0, 0.0, 0.5, 5.0);
        let mut actual = input.clone();
        apply(&mut actual, width, height, vignette);
        let expected = oracle(&input, width, height, vignette);
        assert_close(&actual, &expected, 1.0e-6, "pure vignette oracle");
        // Alpha is never changed by the straight-RGB gain.
        assert!(actual.iter().all(|pixel| pixel[3] == 0.75));
        // Centre is untouched (t=0 -> mask 1); corners are visibly darker.
        let centre = (height / 2) * width + width / 2;
        assert_close(
            &actual[centre..=centre],
            &input[centre..=centre],
            1.0e-6,
            "vignette centre",
        );
        assert!(
            actual[0][0] < input[0][0] && actual[0][2] > input[0][2],
            "negative RGB scaled toward zero"
        );

        // Frame-centred: any position yields bit-identical pure-vignette pixels.
        let moved = PrismBlurGrade::new([0.0, 1.0], 0.0, 0.0, 0.0, 0.5, 5.0).expect("valid");
        let mut moved_out = input.clone();
        apply(&mut moved_out, width, height, moved);
        assert_eq!(moved_out, actual);

        // Increasing v moves the onset inward: onset .5's affected region is a
        // superset of onset .9's. q=16 hardens the corner further.
        let mut more = input.clone();
        apply(
            &mut more,
            width,
            height,
            make_grade(0.0, 0.0, 0.0, 0.6, 5.0),
        );
        let mut sharper = input.clone();
        apply(
            &mut sharper,
            width,
            height,
            make_grade(0.0, 0.0, 0.0, 0.5, 16.0),
        );
        assert!(more[0][0] < actual[0][0]);
        // At (x=3,y=2) the pixel sits inside the transition (not saturated at
        // both sharpnesses), so q=16 gives a narrower, darker ramp than q=5.
        let probe = 2 * width + 3;
        assert!(
            sharper[probe][0] < actual[probe][0],
            "q=16 must sharpen the transition: {} vs {}",
            sharper[probe][0],
            actual[probe][0]
        );
        // v=1 reaches black at the corner but leaves the centre and alpha alone.
        let mut black = input.clone();
        apply(
            &mut black,
            width,
            height,
            make_grade(0.0, 0.0, 0.0, 1.0, 5.0),
        );
        assert_eq!(black[0][0], 0.0);
        assert_eq!(black[0][1], 0.0);
        assert_eq!(black[0][2], 0.0);
        assert_eq!(black[0][3], 0.75);
        assert_close(
            &black[centre..=centre],
            &input[centre..=centre],
            1.0e-6,
            "v=1 centre",
        );

        // A full 256x144 pure-vignette corner equals the pinned mask; side
        // midpoint at the default onset is untouched.
        let mut wide = pure_vignette_frame(256, 144);
        let original = wide.clone();
        apply(&mut wide, 256, 144, make_grade(0.0, 0.0, 0.0, 0.1, 5.0));
        let corner_mask = 0.939_943_15_f32;
        for channel in 0..3 {
            assert!(
                (wide[0][channel] - original[0][channel] * corner_mask).abs() < 2.0e-6,
                "256x144 corner channel {channel}"
            );
        }
        assert_close(
            &wide[72 * 256..=72 * 256],
            &original[72 * 256..=72 * 256],
            1.0e-6,
            "side midpoint untouched",
        );
        assert_close(
            &wide[72 * 256 + 255..=72 * 256 + 255],
            &original[72 * 256 + 255..=72 * 256 + 255],
            1.0e-6,
            "mirrored side midpoint untouched",
        );
    }

    #[test]
    fn default_grade_is_nonidentity_at_each_mechanism_and_corner() {
        let width = 65usize;
        let height = 65usize;
        // Non-uniform opaque picture with a sharp edge and centre content.
        let mut input = vec![[0.0_f32, 0.0, 0.0, 1.0]; width * height];
        for y in 0..height {
            for x in 0..width {
                input[y * width + x] = if x > 32 {
                    [0.9, 0.3, 0.1, 1.0]
                } else {
                    [0.05, 0.2, 0.8, 1.0]
                };
            }
        }
        let mut default = input.clone();
        apply(&mut default, width, height, PrismBlurGrade::default());
        assert_close(
            &default,
            &oracle(&input, width, height, PrismBlurGrade::default()),
            2.0e-5,
            "default",
        );

        // Each default mechanism is active on its own.
        let mut blur_only = input.clone();
        apply(
            &mut blur_only,
            width,
            height,
            make_grade(0.2, 0.0, 0.0, 0.0, 0.0),
        );
        assert_ne!(blur_only, input, "default blur strength is active");
        let mut dispersion_only = input.clone();
        apply(
            &mut dispersion_only,
            width,
            height,
            make_grade(0.0, 0.05, 0.4, 0.0, 0.0),
        );
        assert_ne!(dispersion_only, input, "default dispersion is active");
        let mut vignette_only = input.clone();
        apply(
            &mut vignette_only,
            width,
            height,
            make_grade(0.0, 0.0, 0.0, 0.1, 5.0),
        );
        assert_ne!(vignette_only, input, "default vignette is active");
        // Default vignette only changes the frame's outer corner region, not the
        // centre: the centre pixel's default difference comes from blur/dispersion.
        assert_ne!(default[32 * width + 32], input[32 * width + 32]);
        // A corner probe changes under the default; and its pure-vignette delta
        // matches the pinned corner mask times the pure-blur output at that corner.
        assert_ne!(default[0], input[0]);
        assert!((default[0][3] - 1.0).abs() < 2.0e-5);
        let mut blur_then_vignette = input.clone();
        apply(
            &mut blur_then_vignette,
            width,
            height,
            make_grade(0.2, 0.0, 0.0, 0.1, 5.0),
        );
        let mut blur = input.clone();
        apply(
            &mut blur,
            width,
            height,
            make_grade(0.2, 0.0, 0.0, 0.0, 0.0),
        );
        let mask = vignette_mask(width, height, 0, 0, 0.1, 5.0);
        for channel in 0..3 {
            assert!(
                (blur_then_vignette[0][channel] - blur[0][channel] * mask).abs() < 2.0e-6,
                "vignette is the final straight gain on channel {channel}"
            );
        }
        // Blur softens the dispersion fringes: the peak red/blue separation
        // decreases when blur follows dispersion.
        let mut fringe = vec![[0.0_f32, 0.0, 0.0, 1.0]; width * height];
        fringe[32 * width + 32] = [1.0, 0.5, 1.0, 1.0];
        let mut fringes_only = fringe.clone();
        apply(
            &mut fringes_only,
            width,
            height,
            make_grade(0.0, 0.05, 0.4, 0.0, 0.0),
        );
        let mut fringes_blurred = fringe.clone();
        apply(
            &mut fringes_blurred,
            width,
            height,
            PrismBlurGrade::default(),
        );
        let peak = |frame: &[[f32; 4]]| {
            frame.iter().map(|pixel| (pixel[0] - pixel[2]).abs()).fold(0.0_f32, f32::max)
        };
        assert!(
            peak(&fringes_blurred) < peak(&fringes_only),
            "blur should soften the fringes: {} vs {}",
            peak(&fringes_blurred),
            peak(&fringes_only)
        );
    }

    #[test]
    fn premultiplied_alpha_prevents_hidden_rgb_leak_and_keeps_half_alpha_straight() {
        let width = 65usize;
        let height = 65usize;
        // Pure blur: one transparent pixel with hidden red inside an opaque
        // black field must not tint any neighbour.
        let mut frame = vec![[0.0_f32, 0.0, 0.0, 1.0]; width * height];
        frame[32 * width + 32] = [9.0, 8.0, 7.0, 0.0];
        apply(
            &mut frame,
            width,
            height,
            make_grade(0.2, 0.0, 0.0, 0.0, 0.0),
        );
        assert!(frame.iter().all(|pixel| pixel[0] == 0.0 && pixel[1] == 0.0 && pixel[2] == 0.0));
        // Far from the hole the opaque field keeps full coverage; the hole
        // itself only reduces coverage (it contributed no hidden colour).
        assert!((frame[0][3] - 1.0).abs() < 2.0e-5);
        assert!(frame[32 * width + 32][3] < 1.0);

        // Pure dispersion: hidden red under alpha=0 is not sampled into red
        // fringes; alpha remains the central output's alpha.
        let mut frame = vec![[0.0_f32, 0.0, 0.0, 1.0]; 129 * 129];
        frame[64 * 129 + 72] = [1.0, 0.0, 0.0, 0.0];
        apply(&mut frame, 129, 129, make_grade(0.0, 0.25, 1.0, 0.0, 0.0));
        assert!(
            frame.iter().all(|pixel| pixel[0] == 0.0),
            "hidden red must not leak through dispersion"
        );
        assert_eq!(
            frame[64 * 129 + 72][3],
            0.0,
            "alpha stays the central alpha"
        );
        assert!((frame[0][3] - 1.0).abs() < 1.0e-6);
        assert!((frame[64 * 129 + 71][3] - 1.0).abs() < 1.0e-6);

        // A half-alpha pixel blurred into transparent neighbourhood: straight RGB
        // stays the authored colour where alpha is positive, and alpha is the
        // normalized blur of the premultiplied coverage.
        let mut frame = vec![[0.0_f32, 0.0, 0.0, 0.0]; 21];
        frame[10] = [0.8, 0.4, 0.2, 0.5];
        frame[9] = [9.0, 9.0, 9.0, 0.0];
        apply(&mut frame, 21, 1, make_grade(0.2, 0.0, 0.0, 0.0, 0.0));
        let (weights, _) = gaussian_kernel(0.2);
        for offset in -8isize..=8 {
            let index = (10 + offset) as usize;
            let alpha = frame[index][3];
            let expected_alpha = 0.5 * weights[(offset + 8) as usize];
            if expected_alpha > 1.0e-5 && alpha > 0.0 {
                assert!(
                    (alpha - expected_alpha).abs() < 2.0e-5,
                    "half-alpha spread at offset {offset}: expected {expected_alpha}, got {alpha}"
                );
                assert!(
                    (frame[index][0] - 0.8).abs() < 2.0e-5,
                    "straight red preserved at {offset}"
                );
                assert!(
                    (frame[index][1] - 0.4).abs() < 2.0e-5,
                    "straight green preserved"
                );
                assert!(
                    (frame[index][2] - 0.2).abs() < 2.0e-5,
                    "straight blue preserved"
                );
            } else {
                assert_eq!(
                    frame[index], [0.0; 4],
                    "zero alpha canonicalizes hidden RGB at {offset}"
                );
            }
        }
        // alpha=0 output pixels never carry hidden RGB.
        assert_eq!(frame[0], [0.0; 4]);
        assert_eq!(frame[20], [0.0; 4]);
    }

    #[test]
    fn tiny_positive_and_tiny_frames_are_active_and_safe() {
        // Tiny positive blur strength is not identity and takes the active
        // canonicalisation path; it is not a threshold shortcut.
        let mut hdr = vec![[0.5_f32, 0.25, 1.0, 2.0]; 9];
        let minimal = make_grade(1.0e-12, 0.0, 0.0, 0.0, 0.0);
        assert!(!minimal.is_identity());
        apply(&mut hdr, 3, 3, minimal);
        assert!(hdr.iter().all(|pixel| pixel[3] == 1.0));
        let canonical = hdr.clone();
        let mut identity = vec![[0.5_f32, 0.25, 1.0, 2.0]; 9];
        apply(&mut identity, 3, 3, make_grade(0.0, 0.0, 0.0, 0.0, 0.0));
        assert_eq!(
            identity[0],
            [0.5, 0.25, 1.0, 2.0],
            "identity leaves alpha>1 bits alone"
        );
        assert_ne!(canonical, identity);

        // 1x1, 1xN, Nx1, 2x2 and odd grids are all finite and panic-free for
        // each mechanism and the default grade.
        for (width, height) in [(1, 1), (1, 7), (7, 1), (2, 2), (3, 2), (2, 3), (5, 7)] {
            for grade in [
                PrismBlurGrade::default(),
                make_grade(0.0, 0.25, 1.0, 0.0, 0.0),
                make_grade(1.0, 0.0, 0.0, 0.0, 0.0),
                make_grade(0.0, 0.0, 0.0, 0.5, 5.0),
            ] {
                let mut frame = vec![[0.25_f32, 0.5, 0.75, 1.0]; width * height];
                frame[0] = [1.5, -0.25, 0.1, 0.5];
                apply(&mut frame, width, height, grade);
                assert!(
                    frame.iter().all(|pixel| pixel.iter().all(|channel| channel.is_finite())),
                    "{width}x{height} {grade:?} produced a non-finite pixel"
                );
            }
        }
        // 1x1 default keeps the only pixel (centre, no dispersion, constant blur,
        // centre mask 1) within f32 weight roundoff.
        let mut one = [[0.75_f32, 0.125, 0.5, 1.0]];
        apply(&mut one, 1, 1, PrismBlurGrade::default());
        assert_close(&one, &[[0.75, 0.125, 0.5, 1.0]], 2.0e-5, "1x1 default");
    }

    #[test]
    fn checkpoints_fire_before_work_per_row_and_after_and_cancel_cleanly() {
        let width = 4usize;
        let height = 2usize;
        let mut frame = vec![[0.25_f32, 0.5, 0.75, 1.0]; width * height];
        let original = frame.clone();

        // Default (all three mechanisms): premultiply, dispersion, horizontal,
        // vertical and final rows each checkpoint -> 2 + 5*height calls.
        let mut calls = 0usize;
        let mut checkpoint = || {
            calls += 1;
            Ok::<(), ()>(())
        };
        assert!(apply_prism_blur_f32_controlled(
            &mut frame,
            width,
            height,
            PrismBlurGrade::default(),
            &mut checkpoint
        )
        .expect("checkpoint never fails"));
        assert_eq!(calls, 2 + 5 * height);
        assert_ne!(frame, original);

        // Cancellation before work leaves the buffer untouched and runs exactly
        // one checkpoint.
        let mut frame = original.clone();
        let mut calls = 0usize;
        let mut checkpoint = || {
            calls += 1;
            if calls == 1 {
                Err(())
            } else {
                Ok(())
            }
        };
        let result = apply_prism_blur_f32_controlled(
            &mut frame,
            width,
            height,
            PrismBlurGrade::default(),
            &mut checkpoint,
        );
        assert_eq!(result, Err(()));
        assert_eq!(calls, 1);
        assert_eq!(frame, original);

        // Cancellation at the start of the second premultiply row aborts without
        // touching the caller's straight input (only private scratch was used).
        let mut frame = original.clone();
        let mut calls = 0usize;
        let mut checkpoint = || {
            calls += 1;
            if calls == 1 + height {
                Err(())
            } else {
                Ok(())
            }
        };
        let result = apply_prism_blur_f32_controlled(
            &mut frame,
            width,
            height,
            PrismBlurGrade::default(),
            &mut checkpoint,
        );
        assert_eq!(result, Err(()));
        assert_eq!(calls, 1 + height);
        assert_eq!(frame, original);

        // Blur-only (no dispersion) allocates one intermediate path: premultiply,
        // horizontal, vertical and final rows -> 2 + 4*height calls.
        let mut frame = original.clone();
        let mut calls = 0usize;
        let mut checkpoint = || {
            calls += 1;
            Ok::<(), ()>(())
        };
        assert!(apply_prism_blur_f32_controlled(
            &mut frame,
            width,
            height,
            make_grade(0.2, 0.0, 0.0, 0.0, 0.0),
            &mut checkpoint
        )
        .expect("blur checkpoint"));
        assert_eq!(calls, 2 + 4 * height);

        // Zero-sized and mismatched buffers return Ok(false) without work.
        let mut calls = 0usize;
        let mut checkpoint = || {
            calls += 1;
            Ok::<(), ()>(())
        };
        let empty: &mut [[f32; 4]] = &mut [];
        assert_eq!(
            apply_prism_blur_f32_controlled(
                empty,
                0,
                3,
                PrismBlurGrade::default(),
                &mut checkpoint
            ),
            Ok(false)
        );
        assert_eq!(calls, 1);
        let mut short = vec![[0.0_f32; 4]; 3];
        let mut checkpoint = || Ok::<(), ()>(());
        assert_eq!(
            apply_prism_blur_f32_controlled(
                &mut short,
                2,
                2,
                PrismBlurGrade::default(),
                &mut checkpoint
            ),
            Ok(false)
        );
        assert_eq!(short, vec![[0.0; 4]; 3]);
    }
}
