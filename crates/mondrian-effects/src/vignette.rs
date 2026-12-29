//! Builtin Vignette (FLM-04) controlled Float32 grade.
//!
//! The legacy `intensity` / `feather` Vignette keeps using
//! [`crate::EffectRenderOp::Vignette`] and its old CPU/GPU kernels. This
//! module owns the **controlled** dialect, selected structurally by the
//! presence of at least one of the five FLM-04 properties (`amount`,
//! `angle_of_view`, `center_x`, `center_y`, `pin_highlights`).
//!
//! The controlled grade is one deterministic full-frame point operator in
//! scene-linear straight RGBA Float32. It owns an opt-in focal falloff
//! field (normalized at a 45 degree shape reference), a signed
//! optical-density-like Amount in stops per 100 units, a 0..256 Center box and
//! a luminance highlight-protection weight. It is a Mondrian contract, not a
//! claim of vendor parity.

use std::hash::{Hash, Hasher};

use mondrian_core::{automation::PropertyValue, TimelineTime};

use crate::adjustment::EffectRasterRegion;
use crate::{EffectNode, EffectType};

/// Minimum accepted Amount (`amount`, unitless dial).
pub const VIGNETTE_AUTHOR_MIN_AMOUNT: f32 = -1000.0;
/// Maximum accepted Amount (`amount`, unitless dial).
pub const VIGNETTE_AUTHOR_MAX_AMOUNT: f32 = 1000.0;
/// Maximum accepted Angle of View, in degrees.
pub const VIGNETTE_AUTHOR_MAX_ANGLE_OF_VIEW: f32 = 120.0;
/// Maximum accepted Center component, in 256-reference-box units.
pub const VIGNETTE_AUTHOR_MAX_CENTER: f32 = 256.0;
/// Maximum accepted Pin Highlights weight.
pub const VIGNETTE_AUTHOR_MAX_PIN_HIGHLIGHTS: f32 = 100.0;

/// Rejected Vignette authoring or prepared geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VignetteError {
    /// Amount was non-finite or outside `-1000..=1000`.
    #[error("vignette amount must be finite and within -1000..=1000")]
    Amount,
    /// Angle of View was non-finite or outside `0..=120` degrees.
    #[error("vignette angle of view must be finite and within 0..=120 degrees")]
    AngleOfView,
    /// Center X was non-finite or outside `0..=256`.
    #[error("vignette center x must be finite and within 0..=256")]
    CenterX,
    /// Center Y was non-finite or outside `0..=256`.
    #[error("vignette center y must be finite and within 0..=256")]
    CenterY,
    /// Pin Highlights was non-finite or outside `0..=100`.
    #[error("vignette pin highlights must be finite and within 0..=100")]
    PinHighlights,
    /// A controlled op needs a positive frame width and height.
    #[error("vignette frame width and height must be positive")]
    FrameDimensions,
}

/// Evaluated, validated controls of one controlled builtin Vignette.
///
/// Center components are in the 0..256 author box (not frame pixels); the
/// prepared geometry converts them for one frame. The legacy
/// `intensity`/`feather` values are intentionally not represented here: they
/// are inert for a controlled node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VignetteGrade {
    amount: f32,
    angle_of_view: f32,
    center_x: f32,
    center_y: f32,
    pin_highlights: f32,
    tan_half_angle: f32,
}

impl VignetteGrade {
    /// Validates one authored five-control Vignette setup.
    ///
    /// Every number must be finite and inside its inclusive closed range.
    /// Logical zero is normalized to positive zero so hashing treats `-0.0`
    /// and `0.0` as the same control value.
    pub fn new(
        amount: f32,
        angle_of_view: f32,
        center_x: f32,
        center_y: f32,
        pin_highlights: f32,
    ) -> Result<Self, VignetteError> {
        if !in_range(
            amount,
            VIGNETTE_AUTHOR_MIN_AMOUNT,
            VIGNETTE_AUTHOR_MAX_AMOUNT,
        ) {
            return Err(VignetteError::Amount);
        }
        if !in_range(angle_of_view, 0.0, VIGNETTE_AUTHOR_MAX_ANGLE_OF_VIEW) {
            return Err(VignetteError::AngleOfView);
        }
        if !in_range(center_x, 0.0, VIGNETTE_AUTHOR_MAX_CENTER) {
            return Err(VignetteError::CenterX);
        }
        if !in_range(center_y, 0.0, VIGNETTE_AUTHOR_MAX_CENTER) {
            return Err(VignetteError::CenterY);
        }
        if !in_range(pin_highlights, 0.0, VIGNETTE_AUTHOR_MAX_PIN_HIGHLIGHTS) {
            return Err(VignetteError::PinHighlights);
        }
        Ok(Self {
            amount: normalize_zero(amount),
            angle_of_view: normalize_zero(angle_of_view),
            center_x: normalize_zero(center_x),
            center_y: normalize_zero(center_y),
            pin_highlights: normalize_zero(pin_highlights),
            tan_half_angle: (angle_of_view.to_radians() * 0.5).tan(),
        })
    }

    /// Signed optical-density-like Amount, `-1000..=1000`.
    pub const fn amount(self) -> f32 {
        self.amount
    }

    /// Angle of View, in degrees, `0..=120`.
    pub const fn angle_of_view(self) -> f32 {
        self.angle_of_view
    }

    /// Center X in the 0..256 author box.
    pub const fn center_x(self) -> f32 {
        self.center_x
    }

    /// Center Y in the 0..256 author box.
    pub const fn center_y(self) -> f32 {
        self.center_y
    }

    /// Pin Highlights weight, `0..=100`.
    pub const fn pin_highlights(self) -> f32 {
        self.pin_highlights
    }

    /// Precomputed `tan(radians(angle_of_view) / 2)`.
    pub const fn tan_half_angle(self) -> f32 {
        self.tan_half_angle
    }

    /// Exact controlled identity: zero Amount or zero Angle of View.
    ///
    /// Pin and Center never make an otherwise identity grade non-identity.
    pub fn is_identity(self) -> bool {
        self.amount == 0.0 || self.angle_of_view == 0.0
    }

    /// Geometry is resolved on the actual point-pass grid, including when
    /// the authored frame differs from the current preview dimensions.
    pub fn gpu_controls(self) -> [[f32; 4]; 2] {
        [
            [
                self.center_x / 256.,
                self.center_y / 256.,
                self.tan_half_angle,
                focal_reference(),
            ],
            [-self.amount / 100., self.pin_highlights / 100., 0., 0.],
        ]
    }

    /// Hashes every evaluated control by its stabilized exact value bits.
    pub(crate) fn hash_controls(self, state: &mut impl Hasher) {
        self.amount.to_bits().hash(state);
        self.angle_of_view.to_bits().hash(state);
        self.center_x.to_bits().hash(state);
        self.center_y.to_bits().hash(state);
        self.pin_highlights.to_bits().hash(state);
    }

    /// Derives constant-sized prepared geometry for one positive frame.
    pub fn for_frame(
        self,
        frame_width: u32,
        frame_height: u32,
    ) -> Result<VignettePrepared, VignetteError> {
        if frame_width == 0 || frame_height == 0 {
            return Err(VignetteError::FrameDimensions);
        }
        Ok(VignettePrepared::derive(self, frame_width, frame_height))
    }
}

/// Validated controls plus the constant-sized geometry prepared for a frame.
///
/// A builder without an explicit frame context records a deferred geometry
/// (`frame_width == frame_height == 0`); the CPU kernel then derives the same
/// canonical prepared geometry from the actual raster region. A builder with
/// frame context records that geometry directly.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VignettePrepared {
    grade: VignetteGrade,
    frame_width: u32,
    frame_height: u32,
    inverse_half_diagonal: f32,
    center_x_px: f32,
    center_y_px: f32,
}

impl VignettePrepared {
    /// Validates and prepares one controlled grade for a positive frame.
    pub fn new(
        grade: VignetteGrade,
        frame_width: u32,
        frame_height: u32,
    ) -> Result<Self, VignetteError> {
        grade.for_frame(frame_width, frame_height)
    }

    /// Records a deferred geometry to be derived from the rendered raster.
    pub(crate) fn deferred(grade: VignetteGrade) -> Self {
        Self::derive(grade, 0, 0)
    }

    fn derive(grade: VignetteGrade, frame_width: u32, frame_height: u32) -> Self {
        if frame_width == 0 || frame_height == 0 {
            return Self {
                grade,
                frame_width: 0,
                frame_height: 0,
                inverse_half_diagonal: 0.0,
                center_x_px: 0.0,
                center_y_px: 0.0,
            };
        }
        let width = frame_width as f32;
        let height = frame_height as f32;
        let half_diagonal = 0.5 * (width * width + height * height).sqrt();
        Self {
            grade,
            frame_width,
            frame_height,
            inverse_half_diagonal: 1.0 / half_diagonal,
            center_x_px: (grade.center_x / 256.0) * width,
            center_y_px: (grade.center_y / 256.0) * height,
        }
    }

    fn resolved_for_frame(self, frame_width: u32, frame_height: u32) -> Self {
        if self.frame_width == frame_width && self.frame_height == frame_height {
            self
        } else {
            Self::derive(self.grade, frame_width, frame_height)
        }
    }

    /// The validated evaluated controls.
    pub const fn grade(self) -> VignetteGrade {
        self.grade
    }

    /// Frame width this geometry was prepared for, or zero when deferred.
    pub const fn frame_width(self) -> u32 {
        self.frame_width
    }

    /// Frame height this geometry was prepared for, or zero when deferred.
    pub const fn frame_height(self) -> u32 {
        self.frame_height
    }

    /// Reciprocal half-diagonal `1 / D`, with `D = 0.5 * sqrt(W^2 + H^2)`.
    pub const fn inverse_half_diagonal(self) -> f32 {
        self.inverse_half_diagonal
    }

    /// Center X in frame pixels, `(center_x / 256) * W`.
    pub const fn center_x_px(self) -> f32 {
        self.center_x_px
    }

    /// Center Y in frame pixels, `(center_y / 256) * H`.
    pub const fn center_y_px(self) -> f32 {
        self.center_y_px
    }

    /// Hashes the op discriminant's controls plus the recorded frame size.
    ///
    /// Derived-only values are not hashed separately; they are a pure function
    /// of the controls and frame size. Deferred geometry hashes its zero size.
    pub(crate) fn hash_controls(self, state: &mut impl Hasher) {
        self.grade.hash_controls(state);
        self.frame_width.hash(state);
        self.frame_height.hash(state);
    }

    /// Bounded focal falloff weight `V` at pixel-space coordinates `(x, y)`.
    pub fn falloff_at(self, x: f32, y: f32) -> f32 {
        let grade = self.grade;
        if self.inverse_half_diagonal == 0.0 {
            return 0.0;
        }
        let dx = x - self.center_x_px;
        let dy = y - self.center_y_px;
        let s = (dx * dx + dy * dy).sqrt() * self.inverse_half_diagonal;
        focal_falloff(grade.tan_half_angle, s)
    }
}

fn in_range(value: f32, minimum: f32, maximum: f32) -> bool {
    value.is_finite() && (minimum..=maximum).contains(&value)
}

fn normalize_zero(value: f32) -> f32 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

/// Shape reference: `F_REF = 1 - 1 / (1 + tan(radians(45) / 2)^2)^2`.
fn focal_reference() -> f32 {
    let reference = (45.0_f64.to_radians() * 0.5).tan();
    (1.0 - 1.0 / (1.0 + reference * reference).powi(2)) as f32
}

/// Focal falloff `F / F_REF` clamped to `[0, 1]` for `t >= 0` and `s >= 0`.
fn focal_falloff(tan_half_angle: f32, normalized_radius: f32) -> f32 {
    let x = tan_half_angle * tan_half_angle * normalized_radius * normalized_radius;
    let denominator = 1.0 + x;
    let focal = 1.0 - 1.0 / (denominator * denominator);
    (focal / focal_reference()).clamp(0.0, 1.0)
}

/// Straight-RGB Rec.709 scene-linear luminance smoothstep over `[0.5, 1.0]`.
fn highlight_weight(straight_rgb: [f32; 3]) -> f32 {
    let luminance = 0.2126 * straight_rgb[0] + 0.7152 * straight_rgb[1] + 0.0722 * straight_rgb[2];
    if !luminance.is_finite() || luminance <= 0.5 {
        0.0
    } else if luminance >= 1.0 {
        1.0
    } else {
        let q = (luminance - 0.5) / 0.5;
        q * q * (3.0 - 2.0 * q)
    }
}

/// One scalar sample of the controlled Vignette contract.
///
/// `falloff` is `V` (`0..=1`) and `straight_rgb` is the unpremultiplied
/// scene-linear color used only for highlight classification. The returned
/// positive gain multiplies straight RGB; alpha is not part of the gain.
pub fn vignette_gain_for(grade: VignetteGrade, falloff: f32, straight_rgb: [f32; 3]) -> f32 {
    let amount = grade.amount.clamp(VIGNETTE_AUTHOR_MIN_AMOUNT, VIGNETTE_AUTHOR_MAX_AMOUNT);
    let pin = grade.pin_highlights.clamp(0.0, VIGNETTE_AUTHOR_MAX_PIN_HIGHLIGHTS);
    let falloff = falloff.clamp(0.0, 1.0);
    let pin_weight = if amount > 0.0 && pin > 0.0 {
        (pin / 100.0) * highlight_weight(straight_rgb)
    } else {
        0.0
    };
    (-(amount / 100.0) * falloff * (1.0 - pin_weight)).exp2()
}

/// Reads the controlled grade only when at least one of the five controlled
/// properties is present in the node's authored property bag.
///
/// Presence is structural: legacy projects carry only `intensity`/`feather`,
/// while a fresh builtin schema carries all seven properties. Controlled
/// defaults apply only to missing individual controlled keys after the dialect
/// has been selected; the legacy `intensity`/`feather` values are ignored in
/// that dialect. Returns `Ok(None)` when the node is legacy.
/// Whether a Vignette node stores any controlled (FLM-04) property key.
///
/// This is a structural presentation predicate: it never inspects values, so
/// a controlled node whose Amount is zero stays controlled and a legacy node
/// whose Intensity is non-default stays legacy.
pub fn vignette_is_controlled(effect: &EffectNode) -> bool {
    const CONTROLLED_KEYS: [&str; 5] = [
        "amount",
        "angle_of_view",
        "center_x",
        "center_y",
        "pin_highlights",
    ];
    CONTROLLED_KEYS
        .iter()
        .any(|key| effect.properties.property(&EffectType::Vignette.property_path(key)).is_some())
}

pub(crate) fn controlled_grade_if_present(
    effect: &EffectNode,
    time: TimelineTime,
) -> Result<Option<VignetteGrade>, String> {
    let path = |parameter: &str| EffectType::Vignette.property_path(parameter);
    if !vignette_is_controlled(effect) {
        return Ok(None);
    }
    let amount = match effect.evaluate_property(&path("amount"), time) {
        Some(PropertyValue::Float(value)) => value,
        Some(_) => return Err("vignette amount must be a number".to_owned()),
        None => 100.0,
    };
    let angle_of_view = match effect.evaluate_property(&path("angle_of_view"), time) {
        Some(PropertyValue::Float(value)) => value,
        Some(_) => return Err("vignette angle of view must be a number".to_owned()),
        None => 45.0,
    };
    let center_x = match effect.evaluate_property(&path("center_x"), time) {
        Some(PropertyValue::Float(value)) => value,
        Some(_) => return Err("vignette center x must be a number".to_owned()),
        None => 128.0,
    };
    let center_y = match effect.evaluate_property(&path("center_y"), time) {
        Some(PropertyValue::Float(value)) => value,
        Some(_) => return Err("vignette center y must be a number".to_owned()),
        None => 128.0,
    };
    let pin_highlights = match effect.evaluate_property(&path("pin_highlights"), time) {
        Some(PropertyValue::Float(value)) => value,
        Some(_) => return Err("vignette pin highlights must be a number".to_owned()),
        None => 0.0,
    };
    VignetteGrade::new(amount, angle_of_view, center_x, center_y, pin_highlights)
        .map(Some)
        .map_err(|error| error.to_string())
}

/// Keeps the Vignette authoring errors identifiable when the generic
/// property-schema gate rejects a tampered or reopened node first.
pub(crate) fn authored_validation_reason(effect: &EffectNode) -> Option<String> {
    controlled_grade_if_present(effect, TimelineTime::ZERO).err()
}

/// Applies the controlled Vignette in place to one CPU Float32 region.
///
/// Checkpoints are honored once before work and once per output row. Invalid
/// or zero-sized regions return without touching pixels after the initial
/// checkpoint. Alpha-zero stored RGB and alpha itself are never modified. The
/// op is single-input/single-output with no scratch frame; rows are independent
/// and processed sequentially.
pub(crate) fn apply_vignette_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    region: EffectRasterRegion,
    prepared: VignettePrepared,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    checkpoint()?;
    if !region.is_valid_for(pixels.len()) {
        return Ok(());
    }
    if region.width() == 0 || region.height() == 0 {
        return Ok(());
    }
    let grade = prepared.grade();
    if grade.is_identity() {
        return Ok(());
    }
    let geometry = prepared.resolved_for_frame(region.frame_width(), region.frame_height());
    let row_width = region.width() as usize;
    let region_x = region.x() as f32;
    let region_y = region.y() as f32;
    for local_y in 0..region.height() as usize {
        checkpoint()?;
        let y = region_y + local_y as f32 + 0.5;
        let row_start = local_y * row_width;
        for local_x in 0..row_width {
            let index = row_start + local_x;
            let pixel = &mut pixels[index];
            let alpha = pixel[3];
            if !alpha.is_finite() || alpha <= 0.0 {
                continue;
            }
            let x = region_x + local_x as f32 + 0.5;
            let falloff = geometry.falloff_at(x, y);
            if falloff == 0.0 {
                continue;
            }
            // The region dispatcher supplies straight RGB. Dividing by coverage
            // here would turn translucent shadows into protected highlights.
            let gain = vignette_gain_for(grade, falloff, [pixel[0], pixel[1], pixel[2]]);
            pixel[0] *= gain;
            pixel[1] *= gain;
            pixel[2] *= gain;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    use mondrian_core::automation::{ParameterUnit, PropertyValue};
    use mondrian_core::types::WorkingColorSpace;
    use mondrian_core::TimelineTime;

    use super::*;
    use crate::{
        build_effect_render_graph, instantiate_effect_node, EffectGraphNodeKind,
        EffectProcessingBackend, EffectRenderGraph, EffectRenderOp, EffectRoiPropagation,
        EffectWorkingPrecision,
    };

    fn grade(
        amount: f32,
        angle_of_view: f32,
        center_x: f32,
        center_y: f32,
        pin_highlights: f32,
    ) -> VignetteGrade {
        VignetteGrade::new(amount, angle_of_view, center_x, center_y, pin_highlights)
            .expect("valid grade")
    }

    fn default_grade() -> VignetteGrade {
        grade(100.0, 45.0, 128.0, 128.0, 0.0)
    }

    fn assert_close(actual: f32, expected: f32, tolerance: f32) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "{actual} != {expected} within {tolerance}"
        );
    }

    fn path(key: &str) -> String {
        EffectType::Vignette.property_path(key)
    }

    fn fresh() -> EffectNode {
        instantiate_effect_node(EffectType::Vignette).expect("Vignette builtin")
    }

    fn legacy() -> EffectNode {
        let mut effect = fresh();
        for key in [
            "amount",
            "angle_of_view",
            "center_x",
            "center_y",
            "pin_highlights",
        ] {
            assert!(effect.properties.remove_property(&path(key)).is_some());
        }
        assert!(effect.properties.property(&path("intensity")).is_some());
        assert!(effect.properties.property(&path("feather")).is_some());
        effect
    }

    fn set_f32(effect: &mut EffectNode, key: &str, value: f32) {
        effect
            .properties
            .set_static_value(&path(key), PropertyValue::Float(value))
            .expect("valid static value");
    }

    fn graph(effect: &EffectNode) -> EffectRenderGraph {
        build_effect_render_graph(
            std::slice::from_ref(effect),
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .expect("graph")
    }

    fn controlled_op(effect: &EffectNode) -> Option<VignettePrepared> {
        graph(effect).nodes.iter().find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::VignetteControlled { grade },
                ..
            } => Some(*grade),
            _ => None,
        })
    }

    fn legacy_op(effect: &EffectNode) -> Option<EffectRenderOp> {
        graph(effect).nodes.iter().find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect { op, .. }
                if matches!(op, EffectRenderOp::Vignette { .. }) =>
            {
                Some(op.clone())
            }
            _ => None,
        })
    }

    #[test]
    fn schema_keeps_two_legacy_and_adds_five_controlled_controls() {
        let effect = fresh();
        let namespace = EffectType::Vignette.property_path("");
        assert_eq!(
            effect.properties.iter().filter(|(key, _)| key.starts_with(&namespace)).count(),
            7
        );
        let expected = [
            (
                "amount",
                100.0_f32,
                -1000.0_f64,
                1000.0_f64,
                1.0_f64,
                ParameterUnit::Unitless,
            ),
            (
                "angle_of_view",
                45.0,
                0.0,
                120.0,
                1.0,
                ParameterUnit::Degrees,
            ),
            ("center_x", 128.0, 0.0, 256.0, 1.0, ParameterUnit::Unitless),
            ("center_y", 128.0, 0.0, 256.0, 1.0, ParameterUnit::Unitless),
            (
                "pin_highlights",
                0.0,
                0.0,
                100.0,
                1.0,
                ParameterUnit::Percent,
            ),
        ];
        for (key, default, minimum, maximum, step, unit) in expected {
            let property = effect.properties.property(&path(key)).expect("parameter");
            let schema = &property.descriptor.schema;
            assert_eq!(schema.default_value, PropertyValue::Float(default), "{key}");
            assert_eq!(schema.unit, unit, "{key}");
            let contract = schema.numeric.as_ref().expect("numeric").first().expect("first");
            assert_eq!(contract.hard_range.min, minimum, "{key}");
            assert_eq!(contract.hard_range.max, maximum, "{key}");
            assert_eq!(contract.step, Some(step), "{key}");
        }
        let legacy_intensity = effect.properties.property(&path("intensity")).expect("intensity");
        assert_eq!(
            legacy_intensity.descriptor.schema.default_value,
            PropertyValue::Float(0.35)
        );
        let legacy_feather = effect.properties.property(&path("feather")).expect("feather");
        assert_eq!(
            legacy_feather.descriptor.schema.default_value,
            PropertyValue::Float(0.6)
        );
        assert_eq!(
            legacy_intensity.descriptor.schema.parameter_id.as_str(),
            "mondrian.effect.builtin.vignette.intensity"
        );
        assert_eq!(
            legacy_feather.descriptor.schema.parameter_id.as_str(),
            "mondrian.effect.builtin.vignette.feather"
        );
    }

    #[test]
    fn author_validation_accepts_closed_bounds_and_rejects_bad_values() {
        assert!(VignetteGrade::new(-1000.0, 0.0, 0.0, 0.0, 0.0).is_ok());
        assert!(VignetteGrade::new(1000.0, 120.0, 256.0, 256.0, 100.0).is_ok());
        let zero = VignetteGrade::new(-0.0, -0.0, -0.0, -0.0, -0.0).expect("zeros");
        assert_eq!(zero.amount().to_bits(), 0.0_f32.to_bits());
        assert_eq!(zero.pin_highlights().to_bits(), 0.0_f32.to_bits());
        for (value, expected) in [
            (f32::NAN, VignetteError::Amount),
            (f32::INFINITY, VignetteError::Amount),
            (-1000.001, VignetteError::Amount),
            (1000.001, VignetteError::Amount),
        ] {
            assert_eq!(
                VignetteGrade::new(value, 45.0, 128.0, 128.0, 0.0),
                Err(expected)
            );
        }
        for value in [f32::NAN, f32::INFINITY, -0.001, 120.001] {
            assert_eq!(
                VignetteGrade::new(0.0, value, 128.0, 128.0, 0.0),
                Err(VignetteError::AngleOfView)
            );
        }
        for value in [f32::NAN, f32::NEG_INFINITY, -0.001, 256.001] {
            assert_eq!(
                VignetteGrade::new(0.0, 45.0, value, 128.0, 0.0),
                Err(VignetteError::CenterX)
            );
            assert_eq!(
                VignetteGrade::new(0.0, 45.0, 128.0, value, 0.0),
                Err(VignetteError::CenterY)
            );
            assert_eq!(
                VignetteGrade::new(0.0, 45.0, 128.0, 128.0, value.abs()),
                if value.abs() > 100.0 || !value.is_finite() {
                    Err(VignetteError::PinHighlights)
                } else {
                    Ok(VignetteGrade::new(0.0, 45.0, 128.0, 128.0, value.abs()).unwrap())
                }
            );
        }
        for value in [f32::NAN, f32::INFINITY, -0.001, 100.001] {
            assert_eq!(
                VignetteGrade::new(0.0, 45.0, 128.0, 128.0, value),
                Err(VignetteError::PinHighlights)
            );
        }
        assert_eq!(
            default_grade().for_frame(0, 5),
            Err(VignetteError::FrameDimensions)
        );
        assert_eq!(
            default_grade().for_frame(5, 0),
            Err(VignetteError::FrameDimensions)
        );
    }

    #[test]
    fn geometry_maps_center_and_reference_falloff_analytically() {
        for (width, height) in [(5_u32, 7_u32), (8, 8), (1920, 1080)] {
            let prepared = VignettePrepared::new(default_grade(), width, height).unwrap();
            assert_eq!(prepared.center_x_px(), width as f32 * 0.5);
            assert_eq!(prepared.center_y_px(), height as f32 * 0.5);
            assert_eq!(prepared.frame_width(), width);
            assert_eq!(prepared.frame_height(), height);
            for (x, y) in [
                (0.0, 0.0),
                (width as f32, 0.0),
                (0.0, height as f32),
                (width as f32, height as f32),
            ] {
                assert_close(prepared.falloff_at(x, y), 1.0, 2e-5);
            }
            assert_eq!(
                prepared.falloff_at(width as f32 * 0.5, height as f32 * 0.5),
                0.0
            );
        }
        let prepared =
            VignettePrepared::new(grade(100.0, 45.0, 0.0, 256.0, 0.0), 512, 256).unwrap();
        assert_eq!(prepared.center_x_px(), 0.0);
        assert_eq!(prepared.center_y_px(), 256.0);
        assert!(
            prepared.falloff_at(512.0, 0.0) > prepared.falloff_at(0.0, 0.0),
            "moved center makes the two sides asymmetric"
        );
        assert_eq!(
            prepared.falloff_at(900.0, 900.0),
            prepared.falloff_at(2000.0, -2000.0),
            "falloff saturates beyond the half diagonal"
        );
    }

    #[test]
    fn angle_is_monotone_and_saturates_without_changing_identity() {
        let identity = grade(100.0, 0.0, 64.0, 200.0, 100.0);
        assert!(identity.is_identity());
        assert_eq!(
            VignettePrepared::new(identity, 32, 20).unwrap().falloff_at(0.0, 0.0),
            0.0
        );
        assert!(grade(0.0, 120.0, 64.0, 200.0, 100.0).is_identity());
        let prepared = VignettePrepared::new(default_grade(), 100, 80).unwrap();
        let mut previous = 0.0_f32;
        for angle in [0.0_f32, 15.0, 30.0, 45.0, 60.0, 90.0, 120.0] {
            let theta = prepared.falloff_at(0.0, 0.0);
            let current = VignettePrepared::new(grade(100.0, angle, 128.0, 128.0, 0.0), 100, 80)
                .unwrap()
                .falloff_at(0.0, 0.0);
            assert!(current >= previous, "angle {angle} must not shrink falloff");
            previous = current;
            let expected = expected_falloff(angle, 1.0);
            assert_close(current, expected, 4e-6);
            assert!(theta >= 0.0);
        }
        assert_close(previous, 1.0, 4e-6);
        let wide = grade(100.0, 120.0, 128.0, 128.0, 0.0);
        let prepared = VignettePrepared::new(wide, 100, 100).unwrap();
        assert_eq!(prepared.falloff_at(500.0, 500.0), 1.0);
        let narrow =
            VignettePrepared::new(grade(100.0, 15.0, 128.0, 128.0, 0.0), 100, 100).unwrap();
        let half_radius_along_x = 50.0 + 25.0 * 2.0_f32.sqrt();
        assert_close(
            narrow.falloff_at(half_radius_along_x, 50.0),
            expected_falloff(15.0, 0.5),
            4e-6,
        );
    }

    fn expected_falloff(angle: f32, normalized_radius: f32) -> f32 {
        let t = (f64::from(angle).to_radians() * 0.5).tan();
        let reference = (45.0_f64.to_radians() * 0.5).tan();
        let reference_f = 1.0 - 1.0 / (1.0 + reference * reference).powi(2);
        let x = t * t * f64::from(normalized_radius).powi(2);
        let f = 1.0 - 1.0 / (1.0 + x).powi(2);
        (f / reference_f).clamp(0.0, 1.0) as f32
    }

    #[test]
    fn gain_pin_and_alpha_follow_the_scalar_contract() {
        let dark = [0.2_f32, 0.2, 0.2];
        for amount in [-1000.0_f32, -100.0, 100.0, 1000.0] {
            for falloff in [0.0_f32, 0.25, 0.5, 1.0] {
                let g = grade(amount, 45.0, 128.0, 128.0, 0.0);
                let expected = 2.0_f32.powf(-(amount / 100.0) * falloff);
                assert_close(vignette_gain_for(g, falloff, dark), expected, 2e-6);
            }
        }
        let pin0 = grade(100.0, 45.0, 128.0, 128.0, 0.0);
        let pin50 = grade(100.0, 45.0, 128.0, 128.0, 50.0);
        let pin100 = grade(100.0, 45.0, 128.0, 128.0, 100.0);
        assert_eq!(
            vignette_gain_for(pin0, 1.0, [1.0, 1.0, 1.0]),
            vignette_gain_for(pin0, 1.0, [0.2, 0.4, 0.8])
        );
        assert_close(vignette_gain_for(pin100, 1.0, [1.0, 1.0, 1.0]), 1.0, 1e-7);
        assert_close(vignette_gain_for(pin100, 1.0, dark), 0.5, 1e-6);
        assert_close(
            vignette_gain_for(pin50, 1.0, [1.0, 1.0, 1.0]),
            2.0_f32.sqrt().recip(),
            1e-6,
        );
        assert_close(
            vignette_gain_for(pin100, 1.0, [0.75, 0.75, 0.75]),
            2.0_f32.sqrt().recip(),
            1e-6,
        );
        assert_eq!(vignette_gain_for(pin100, 1.0, [0.0, 0.0, 0.0]), 0.5);
        assert_close(vignette_gain_for(pin100, 1.0, [1.0, 0.0, 0.0]), 0.5, 1e-6);
        assert!(vignette_gain_for(pin100, 1.0, [0.0, 1.0, 0.0]) > 0.5);
        for pin in [0.0_f32, 25.0, 50.0, 75.0, 100.0] {
            let negative = grade(-100.0, 45.0, 128.0, 128.0, pin);
            assert_close(vignette_gain_for(negative, 1.0, [0.1, 0.2, 1.0]), 2.0, 2e-6);
            assert_close(
                vignette_gain_for(negative, 0.5, [10.0, 2.0, 0.0]),
                2.0_f32.sqrt(),
                2e-6,
            );
        }
    }

    #[test]
    fn cpu_kernel_matches_scalar_gain_and_preserves_alpha_and_zero_alpha_rgb() {
        let g = grade(-250.0, 60.0, 64.0, 192.0, 25.0);
        let width = 8_u32;
        let height = 6_u32;
        let region = EffectRasterRegion::new(width, height, 0, 0, width, height);
        let prepared = g.for_frame(width, height).unwrap();
        let mut pixels = vec![[0.2_f32, 0.4, 0.8, 0.5]; (width * height) as usize];
        let original = pixels.clone();
        let mut checkpoints = 0_u32;
        apply_vignette_f32_controlled(&mut pixels, region, prepared, &mut || {
            checkpoints += 1;
            Ok::<(), ()>(())
        })
        .expect("kernel");
        assert_eq!(
            checkpoints,
            height + 1,
            "one initial and one per-row checkpoint"
        );
        for (index, (pixel, before)) in pixels.iter().zip(&original).enumerate() {
            let x = (index as u32 % width) as f32 + 0.5;
            let y = (index as u32 / width) as f32 + 0.5;
            let straight = [before[0], before[1], before[2]];
            let gain = vignette_gain_for(g, prepared.falloff_at(x, y), straight);
            assert_eq!(pixel[3], before[3], "alpha is untouched");
            for channel in 0..3 {
                assert_close(pixel[channel], before[channel] * gain, 3e-6);
            }
        }

        let mut zero_alpha = vec![[0.9_f32, 0.2, 0.4, 0.0]; 9];
        let zero_alpha_before = zero_alpha.clone();
        apply_vignette_f32_controlled(
            &mut zero_alpha,
            EffectRasterRegion::new(3, 3, 0, 0, 3, 3),
            VignettePrepared::deferred(grade(100.0, 45.0, 0.0, 0.0, 0.0)),
            &mut || Ok::<(), ()>(()),
        )
        .unwrap();
        assert_eq!(
            zero_alpha, zero_alpha_before,
            "alpha-zero stored RGB is untouched"
        );
    }

    #[test]
    fn translucent_white_pin_alpha_and_unclipped_brightening() {
        let white = [1.0_f32; 3];
        let protect = grade(100.0, 45.0, 0.0, 0.0, 100.0);
        let mut pixels = vec![[1.0_f32, 1.0, 1.0, 0.25]; 16];
        apply_vignette_f32_controlled(
            &mut pixels,
            EffectRasterRegion::new(4, 4, 0, 0, 4, 4),
            protect.for_frame(4, 4).unwrap(),
            &mut || Ok::<(), ()>(()),
        )
        .unwrap();
        for pixel in &pixels {
            assert_eq!(pixel[0..3], white, "straight white is protected");
            assert_eq!(pixel[3], 0.25, "coverage is untouched");
        }
        let unprotected = grade(100.0, 45.0, 0.0, 0.0, 0.0);
        let mut pixels = vec![[0.25_f32, 0.25, 0.25, 0.25]; 4];
        apply_vignette_f32_controlled(
            &mut pixels,
            EffectRasterRegion::new(2, 2, 0, 0, 2, 2),
            unprotected.for_frame(2, 2).unwrap(),
            &mut || Ok::<(), ()>(()),
        )
        .unwrap();
        assert!(pixels.iter().all(|pixel| pixel[0] < 0.25));
        assert!(pixels.iter().all(|pixel| pixel[3] == 0.25));

        let brighten = grade(-100.0, 45.0, 0.0, 0.0, 0.0);
        let mut pixels = vec![[0.2_f32, 0.2, 0.2, 0.25]];
        apply_vignette_f32_controlled(
            &mut pixels,
            EffectRasterRegion::new(1, 1, 0, 0, 1, 1),
            brighten.for_frame(1, 1).unwrap(),
            &mut || Ok::<(), ()>(()),
        )
        .unwrap();
        assert!(
            pixels[0][0] > pixels[0][3],
            "brightening is not clipped to alpha"
        );
        assert_eq!(pixels[0][3], 0.25);
        let darken = grade(1000.0, 45.0, 64.0, 64.0, 100.0);
        let mut pixels = vec![[0.4_f32, 0.4, 0.4, 0.4]; 4];
        apply_vignette_f32_controlled(
            &mut pixels,
            EffectRasterRegion::new(2, 2, 0, 0, 2, 2),
            darken.for_frame(2, 2).unwrap(),
            &mut || Ok::<(), ()>(()),
        )
        .unwrap();
        assert!(pixels.iter().all(|pixel| pixel[0..3].iter().all(|value| *value >= 0.0)));
    }
    #[test]
    fn highlight_protection_classifies_straight_color_independently_of_coverage() {
        let protect = grade(100.0, 120.0, 0., 0., 100.);
        let region = EffectRasterRegion::new(1, 1, 0, 0, 1, 1);
        let prepared = protect.for_frame(1, 1).unwrap();
        assert_eq!(prepared.falloff_at(0.5, 0.5), 1.);
        for alpha in [1., 0.5, 0.25, 0.01] {
            for (value, expected) in [
                (0.25, 0.125),
                (0.75, 0.75 * 0.5_f32.sqrt()),
                (1., 1.),
                (2., 2.),
            ] {
                let mut pixels = [[value, value, value, alpha]];
                apply_vignette_f32_controlled(&mut pixels, region, prepared, &mut || {
                    Ok::<(), ()>(())
                })
                .unwrap();
                for channel in &pixels[0][..3] {
                    assert_close(*channel, expected, 1e-6);
                }
                assert_eq!(pixels[0][3], alpha);
            }
        }
    }

    #[test]
    fn deferred_geometry_uses_the_actual_frame_not_the_region_and_identity_skips() {
        let g = grade(100.0, 45.0, 32.0, 224.0, 0.0);
        let deferred = VignettePrepared::deferred(g);
        assert_eq!(deferred.frame_width(), 0);
        let region = EffectRasterRegion::new(16, 12, 8, 2, 4, 3);
        let mut pixels = vec![[0.3_f32, 0.6, 0.9, 1.0]; 12];
        let before = pixels.clone();
        let mut checkpoints = 0_u32;
        apply_vignette_f32_controlled(&mut pixels, region, deferred, &mut || {
            checkpoints += 1;
            Ok::<(), ()>(())
        })
        .unwrap();
        assert_eq!(checkpoints, 4);
        let geometry = g.for_frame(16, 12).unwrap();
        for y in 0..3_u32 {
            for x in 0..4_u32 {
                let before_pixel = before[(y * 4 + x) as usize];
                let straight = [before_pixel[0], before_pixel[1], before_pixel[2]];
                let falloff = geometry.falloff_at((8 + x) as f32 + 0.5, (2 + y) as f32 + 0.5);
                let gain = vignette_gain_for(g, falloff, straight);
                let pixel = pixels[(y * 4 + x) as usize];
                assert_close(pixel[0], before_pixel[0] * gain, 2e-6);
            }
        }
        let mut identity = vec![[0.7_f32, 0.3, 0.2, 1.0]; 4];
        let before = identity.clone();
        let mut checkpoints = 0_u32;
        apply_vignette_f32_controlled(
            &mut identity,
            EffectRasterRegion::new(2, 2, 0, 0, 2, 2),
            VignettePrepared::new(grade(100.0, 0.0, 0.0, 0.0, 100.0), 2, 2).unwrap(),
            &mut || {
                checkpoints += 1;
                Ok::<(), ()>(())
            },
        )
        .unwrap();
        assert_eq!(identity, before);
        assert_eq!(
            checkpoints, 1,
            "identity stops after the initial checkpoint"
        );
    }

    #[test]
    fn graph_dialect_presence_partial_defaults_and_builder_identity() {
        let fresh_node = fresh();
        assert!(vignette_is_controlled(&fresh_node));
        let prepared = controlled_op(&fresh_node).expect("fresh nodes are controlled");
        assert_eq!(
            prepared.frame_width(),
            0,
            "plain builder records deferred geometry"
        );
        assert_eq!(prepared.grade(), default_grade());
        assert!(legacy_op(&fresh_node).is_none());

        let mut old = legacy();
        assert!(!vignette_is_controlled(&old));
        let op = legacy_op(&old).expect("legacy node still builds the old Vignette op");
        assert!(matches!(op, EffectRenderOp::Vignette { .. }));
        assert!(controlled_op(&old).is_none());
        set_f32(&mut old, "intensity", 0.35);
        assert!(controlled_op(&old).is_none());
        assert!(legacy_op(&old).is_some());

        let mut partial = fresh();
        for key in ["angle_of_view", "center_x", "center_y", "pin_highlights"] {
            assert!(partial.properties.remove_property(&path(key)).is_some());
        }
        let prepared = controlled_op(&partial).expect("partial controlled node remains controlled");
        assert_eq!(prepared.grade(), default_grade());

        let mut zero_amount = fresh();
        set_f32(&mut zero_amount, "amount", 0.0);
        set_f32(&mut zero_amount, "intensity", 0.9);
        let graph = graph(&zero_amount);
        assert!(
            graph.nodes.iter().all(|node| !matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect {
                    op: EffectRenderOp::VignetteControlled { .. },
                    ..
                }
            )),
            "A=0 controlled node must be skipped even with old intensity present"
        );
        assert!(legacy_op_from_graph(&graph).is_none());
    }

    fn legacy_op_from_graph(graph: &EffectRenderGraph) -> Option<EffectRenderOp> {
        graph.nodes.iter().find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect { op, .. }
                if matches!(op, EffectRenderOp::Vignette { .. }) =>
            {
                Some(op.clone())
            }
            _ => None,
        })
    }

    #[test]
    fn controlled_hash_requirements_cost_and_shape_are_distinct_from_legacy() {
        fn signature(op: &EffectRenderOp) -> u64 {
            let mut hasher = DefaultHasher::new();
            op.hash_signature(&mut hasher);
            hasher.finish()
        }
        let g = grade(75.0, 40.0, 100.0, 140.0, 20.0);
        let prepared = g.for_frame(320, 180).unwrap();
        let op = EffectRenderOp::VignetteControlled { grade: prepared };
        let mut expected = DefaultHasher::new();
        186_u8.hash(&mut expected);
        g.hash_controls(&mut expected);
        320_u32.hash(&mut expected);
        180_u32.hash(&mut expected);
        assert_eq!(signature(&op), expected.finish());
        assert_eq!(
            crate::heterogeneous_execution::effect_operation_shape_tag(&op),
            186
        );
        assert_eq!(op.estimated_cost(), 1);
        assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
        let base = signature(&op);
        for changed in [
            grade(76.0, 40.0, 100.0, 140.0, 20.0),
            grade(75.0, 41.0, 100.0, 140.0, 20.0),
            grade(75.0, 40.0, 101.0, 140.0, 20.0),
            grade(75.0, 40.0, 100.0, 141.0, 20.0),
            grade(75.0, 40.0, 100.0, 140.0, 21.0),
        ] {
            assert_ne!(
                base,
                signature(&EffectRenderOp::VignetteControlled {
                    grade: changed.for_frame(320, 180).unwrap()
                })
            );
        }
        assert_ne!(
            base,
            signature(&EffectRenderOp::VignetteControlled {
                grade: g.for_frame(321, 180).unwrap()
            })
        );
        let requirements = crate::graph::render_op_requirements(&op);
        assert!(requirements.execution_modes.contains(
            EffectProcessingBackend::Cpu,
            EffectWorkingPrecision::Float32
        ));
        assert!(!requirements.execution_modes.contains(
            EffectProcessingBackend::Cpu,
            EffectWorkingPrecision::NormalizedU8
        ));
        assert!(requirements.execution_modes.contains(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        ));
        assert_eq!(
            requirements.roi_from_effect_input,
            EffectRoiPropagation::FullFrame
        );
    }

    #[test]
    fn prepared_stage_contract_admits_controlled_and_preserves_legacy() {
        use crate::{EffectExecutionModes, PreparedEffectProgram};

        let controlled = fresh();
        let prepared = PreparedEffectProgram::prepare(
            std::slice::from_ref(&controlled),
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect("controlled program")
        .evaluate(TimelineTime::ZERO)
        .expect("controlled stage");
        let controlled_stage = &prepared.stage_bindings()[0];
        assert_eq!(
            controlled_stage.contract().execution_modes,
            EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            "controlled Vignette must support both float backends"
        );
        assert_eq!(
            controlled_stage.contract().roi_propagation,
            EffectRoiPropagation::FullFrame,
            "controlled Vignette reads the full frame even when ROI-cropped"
        );
        assert_eq!(controlled_stage.emitted_nodes().len(), 1);
        let plan = crate::lower_effect_graph_to_gpu_plan(&prepared).unwrap();
        let [crate::EffectGpuPointOp::VignetteControlled { grade }] = plan.operations() else {
            panic!("expected a single controlled grade");
        };
        assert_eq!(*grade, default_grade());
        let [geometry, gain] = grade.gpu_controls();
        assert_eq!(
            geometry,
            [0.5, 0.5, grade.tan_half_angle(), focal_reference()]
        );
        assert_eq!(gain, [-1., 0., 0., 0.]);
        assert!(prepared.graph().nodes.iter().any(|node| matches!(
            &node.kind,
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::VignetteControlled { .. }, .. }
        )));

        let old = legacy();
        let legacy_prepared = PreparedEffectProgram::prepare(
            std::slice::from_ref(&old),
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect("legacy program")
        .evaluate(TimelineTime::ZERO)
        .expect("legacy stage");
        let legacy_stage = &legacy_prepared.stage_bindings()[0];
        assert_eq!(
            legacy_stage.contract().execution_modes,
            EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            "legacy Vignette keeps both GPU and CPU execution admission"
        );
        assert_eq!(
            legacy_stage.contract().roi_propagation,
            EffectRoiPropagation::PixelLocal
        );
        assert!(legacy_prepared.graph().nodes.iter().any(|node| matches!(
            &node.kind,
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Vignette { .. }, .. }
        )));
    }
}
