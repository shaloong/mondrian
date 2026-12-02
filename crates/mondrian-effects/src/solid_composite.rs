//! Scene-linear source-over composition against an authored solid.

use mondrian_core::BlendMode;
use std::hash::{Hash, Hasher};

pub(crate) const MODES: &[(&str, &str, BlendMode)] = &[
    ("normal", "正常", BlendMode::Normal),
    ("add", "相加", BlendMode::LinearDodge),
    ("multiply", "正片叠底", BlendMode::Multiply),
    ("screen", "滤色", BlendMode::Screen),
    ("overlay", "叠加", BlendMode::Overlay),
    ("soft_light", "柔光", BlendMode::SoftLight),
    ("hard_light", "强光", BlendMode::HardLight),
    ("color_dodge", "颜色减淡", BlendMode::ColorDodge),
    ("color_burn", "颜色加深", BlendMode::ColorBurn),
    ("darken", "变暗", BlendMode::Darken),
    ("lighten", "变亮", BlendMode::Lighten),
    ("difference", "差值", BlendMode::Difference),
    ("exclusion", "排除", BlendMode::Exclusion),
    ("hue", "色相", BlendMode::Hue),
    ("saturation", "饱和度", BlendMode::Saturation),
    ("color", "颜色", BlendMode::Color),
    ("luminosity", "明度", BlendMode::Luminosity),
];

/// Validated controls for Solid Composite.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SolidCompositeGrade {
    source_opacity: f32,
    color: [f32; 4],
    opacity: f32,
    mode: BlendMode,
}

/// An authored Solid Composite control is outside the supported range.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SolidCompositeError {
    #[error("source opacity must be finite and within 0–100")]
    SourceOpacity,
    #[error("solid color must be finite with alpha within 0–1")]
    Color,
    #[error("solid opacity must be finite and within 0–100")]
    Opacity,
    #[error("unsupported solid composite blend mode")]
    Mode,
}

impl SolidCompositeGrade {
    /// Validates percent controls and the stable host menu key.
    pub fn new(
        source_opacity: f32,
        color: [f32; 4],
        opacity: f32,
        mode: &str,
    ) -> Result<Self, SolidCompositeError> {
        if !(0.0..=100.0).contains(&source_opacity) {
            return Err(SolidCompositeError::SourceOpacity);
        }
        if !color.into_iter().all(f32::is_finite) || !(0.0..=1.0).contains(&color[3]) {
            return Err(SolidCompositeError::Color);
        }
        if !(0.0..=100.0).contains(&opacity) {
            return Err(SolidCompositeError::Opacity);
        }
        let mode = MODES
            .iter()
            .find(|(key, _, _)| *key == mode)
            .ok_or(SolidCompositeError::Mode)?
            .2;
        Ok(Self { source_opacity, color, opacity, mode })
    }

    /// A fully transparent solid leaves the original pixel intact at 100% source opacity.
    pub fn is_identity(self) -> bool {
        self.source_opacity == 100.0 && self.solid_alpha() == 0.0
    }

    /// Whether this effect preserves full alpha for an opaque input.
    pub fn preserves_opaque_input(self) -> bool {
        self.source_opacity == 100.0 || self.solid_alpha() == 1.0
    }

    /// The effective opacity of the solid after multiplying by its authored color alpha.
    fn solid_alpha(self) -> f32 {
        self.color[3] * (self.opacity / 100.0)
    }

    /// Packs the source opacity scale, straight solid with effective alpha, and blend mode.
    pub fn gpu_controls(self) -> ([f32; 4], [f32; 4], BlendMode) {
        let mut solid = self.color;
        solid[3] = self.solid_alpha();
        (
            [self.source_opacity / 100.0, 0.0, 0.0, 0.0],
            solid,
            self.mode,
        )
    }

    pub(crate) fn hash_state(self, state: &mut impl Hasher) {
        self.source_opacity.to_bits().hash(state);
        self.color.map(f32::to_bits).hash(state);
        self.opacity.to_bits().hash(state);
        self.mode.hash(state);
    }
}

fn composite(source: [f32; 4], source_opacity: f32, solid: [f32; 4], mode: BlendMode) -> [f32; 4] {
    let source_alpha = (source[3] * source_opacity).clamp(0.0, 1.0);
    let [br, bg, bb, solid_alpha] = solid;
    if solid_alpha <= 0.0 {
        return [source[0], source[1], source[2], source_alpha];
    }
    if source_alpha <= 0.0 {
        return solid;
    }

    let backdrop = [br, bg, bb];
    let [sr, sg, sb, _] = source;
    let foreground = [sr, sg, sb];
    let overlap_color = if mode == BlendMode::LinearDodge {
        // This effect's Add mode is a scene-linear sum. The layer mixer
        // continues to use its existing Linear Dodge operation.
        std::array::from_fn(|i| backdrop[i] + foreground[i])
    } else {
        crate::adjustment::blend_mode_rgb(mode, backdrop, foreground)
    };
    let source_only = source_alpha * (1.0 - solid_alpha);
    let solid_only = solid_alpha * (1.0 - source_alpha);
    let overlap = source_alpha * solid_alpha;
    let alpha = source_alpha + solid_only;
    let rgb: [f32; 3] = std::array::from_fn(|i| {
        foreground[i] * (source_only / alpha)
            + backdrop[i] * (solid_only / alpha)
            + overlap_color[i] * (overlap / alpha)
    });
    [rgb[0], rgb[1], rgb[2], alpha]
}

/// Applies Solid Composite to a packed Float32 RGBA frame in place.
#[must_use]
pub fn solid_composite_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &SolidCompositeGrade,
) -> bool {
    if width.checked_mul(height) != Some(pixels.len()) {
        return false;
    }
    let result = apply_solid_composite_f32_controlled(pixels, grade, &mut || {
        Ok::<(), std::convert::Infallible>(())
    });
    match result {
        Ok(()) => true,
        Err(never) => match never {},
    }
}

pub(crate) fn apply_solid_composite_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    grade: &SolidCompositeGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    if grade.is_identity() {
        return Ok(());
    }
    let (params, solid, mode) = grade.gpu_controls();
    for chunk in pixels.chunks_mut(4096) {
        checkpoint()?;
        for pixel in chunk {
            *pixel = composite(*pixel, params[0], solid, mode);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solid_composite_mixes_only_the_covered_overlap_in_multiply() {
        let grade = SolidCompositeGrade::new(50.0, [0.6, 0.5, 0.4, 0.5], 80.0, "multiply").unwrap();
        let mut pixels = [[0.0; 4], [0.2, 0.5, 0.8, 0.5]];
        assert!(solid_composite_frame_f32(&mut pixels, 2, 1, &grade));
        assert_eq!(pixels[0], [0.6, 0.5, 0.4, 0.4]);
        let expected = [0.222 / 0.55, 0.25 / 0.55, 0.272 / 0.55, 0.55];
        for (actual, expected) in pixels[1].into_iter().zip(expected) {
            assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
        }
    }

    #[test]
    fn solid_composite_add_preserves_hdr_and_negative_rgb() {
        let grade = SolidCompositeGrade::new(100.0, [1.25, 0.5, -0.5, 1.0], 100.0, "add").unwrap();
        let mut pixels = [[1.5, -0.25, -0.25, 1.0]];
        assert!(solid_composite_frame_f32(&mut pixels, 1, 1, &grade));
        assert_eq!(pixels[0], [2.75, 0.25, -0.75, 1.0]);
    }

    #[test]
    fn solid_composite_color_transfers_neutral_gray_to_black_and_white() {
        let gray_ramp = std::array::from_fn::<_, 256, _>(|code| {
            let gray = code as f32 / 255.0;
            [gray, gray, gray, 1.0]
        });
        for luminance in [0.0, 1.0] {
            let color = [luminance, luminance, luminance, 1.0];
            let grade = SolidCompositeGrade::new(100.0, color, 100.0, "color").unwrap();
            let mut pixels = gray_ramp;
            assert!(solid_composite_frame_f32(&mut pixels, 256, 1, &grade));
            assert_eq!(pixels, [color; 256]);
        }
    }

    #[test]
    fn solid_composite_graph_admits_float32_and_elides_the_transparent_solid() {
        use crate::{
            instantiate_effect_node, lower_effect_graph_to_gpu_plan, EffectGpuPointOp, EffectType,
            PreparedEffectProgram,
        };
        use mondrian_core::{
            PropertyHost, PropertyMutation, PropertyValue, TimelineTime, WorkingColorSpace,
        };

        let kind = EffectType::SolidComposite;
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        let lower = |effect| {
            let graph =
                PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709)
                    .unwrap()
                    .evaluate(TimelineTime::ZERO)
                    .unwrap();
            lower_effect_graph_to_gpu_plan(&graph).unwrap()
        };
        let plan = lower(effect.clone());
        let [EffectGpuPointOp::SolidComposite { grade }] = plan.operations() else {
            panic!("expected one Solid Composite point operation");
        };
        assert_eq!(
            grade.gpu_controls(),
            ([1.0, 0.0, 0.0, 0.0], [1.0; 4], BlendMode::Normal)
        );
        for (key, value) in [("opacity", 0.0), ("source_opacity", 25.0)] {
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: kind.property_path(key),
                    value: PropertyValue::Float(value),
                })
                .unwrap();
            let plan = lower(effect.clone());
            if key == "opacity" {
                assert!(plan.operations().is_empty());
            } else {
                let [EffectGpuPointOp::SolidComposite { grade }] = plan.operations() else {
                    panic!("source opacity changes coverage even with a transparent solid");
                };
                assert!(!grade.preserves_opaque_input());
                assert_eq!(grade.gpu_controls().0[0], 0.25);
            }
        }
    }
}
