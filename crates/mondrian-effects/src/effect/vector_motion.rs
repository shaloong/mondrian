//! Geometry-stage effects run on a complete title group before its first
//! rasterization. The normal pixel compiler deliberately rejects this stage.
use super::*;
use mondrian_core::{Resolution, VectorGroupTransform, VectorMotionParameters};

const KEYS: [&str; 6] = [
    "position",
    "scale",
    "scale_width",
    "uniform_scale",
    "rotation",
    "anchor",
];

pub(super) fn define(properties: &mut PropertyBag, kind: &EffectType) {
    let center = PropertyValue::Vec2(glam::Vec2::splat(0.5));
    let coordinate = Some((VectorMotionParameters::MAX_COORDINATE, 0.001));
    let scale = Some((VectorMotionParameters::MAX_SCALE, 0.1));
    for (key, (label, value, range)) in KEYS.into_iter().zip([
        ("位置", center.clone(), coordinate),
        ("缩放", PropertyValue::Float(100.0), scale),
        ("缩放宽度", PropertyValue::Float(100.0), scale),
        ("等比缩放", PropertyValue::Bool(true), None),
        (
            "旋转",
            PropertyValue::Float(0.0),
            Some((VectorMotionParameters::MAX_ROTATION, 0.1)),
        ),
        ("锚点", center, coordinate),
    ]) {
        define_builtin_property(
            properties,
            kind,
            key,
            "矢量运动",
            label,
            value,
            range.map(|(max, _)| -max),
            range.map(|(max, _)| max),
            range.map(|(_, step)| step),
        );
    }
}

fn invalid(effect: &EffectNode, reason: &str) -> EffectGraphBuildError {
    EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason: reason.to_owned(),
    }
}

/// Check the same saved descriptors as the pixel compiler, once per prepared
/// snapshot. Placement and order belong to the timeline.
pub fn validate_stack(effects: &[EffectNode]) -> Result<(), EffectGraphBuildError> {
    for effect in effects.iter().filter(|node| node.is_enabled) {
        let definition = effect_definition(&effect.effect_type)
            .ok_or_else(|| invalid(effect, "missing geometry-stage definition"))?;
        if !matches!(
            definition.evaluator_factory.as_ref(),
            Some(EffectEvaluatorFactory::VectorGeometry)
        ) {
            return Err(invalid(effect, "expected a title geometry effect"));
        }
        crate::prepared::validate_effect_schema_in_project(effect, &definition, None)?;
    }
    Ok(())
}

/// Sample a validated prefix at the requested clip time, with no intermediate
/// raster crop. The full author canvas and its pixel aspect own the coordinates.
pub fn evaluate(
    effects: &[EffectNode],
    time: TimelineTime,
    resolution: Resolution,
    ratio: SampleAspectRatio,
) -> Result<VectorGroupTransform, EffectGraphBuildError> {
    static IDS: std::sync::OnceLock<[ParameterId; 6]> = std::sync::OnceLock::new();
    let mut group = VectorGroupTransform::IDENTITY;
    for effect in effects.iter().filter(|node| node.is_enabled) {
        if effect.effect_type != EffectType::VectorMotion {
            return Err(invalid(
                effect,
                "unexpected effect in title geometry prefix",
            ));
        }
        let ids = IDS
            .get_or_init(|| KEYS.map(|name| builtin_parameter_id(&EffectType::VectorMotion, name)));
        let [Some(PropertyValue::Vec2(position)), Some(PropertyValue::Float(scale)), Some(PropertyValue::Float(scale_width)), Some(PropertyValue::Bool(uniform_scale)), Some(PropertyValue::Float(rotation)), Some(PropertyValue::Vec2(anchor))] =
            ids.each_ref().map(|id| effect.evaluate_parameter(id, time))
        else {
            return Err(invalid(effect, "invalid or missing vector control"));
        };
        let parameters = VectorMotionParameters {
            position: position.to_array().map(f64::from),
            anchor: anchor.to_array().map(f64::from),
            scale: scale.into(),
            scale_width: scale_width.into(),
            uniform_scale,
            rotation: rotation.into(),
        };
        group = parameters
            .project(resolution, ratio)
            .and_then(|transform| group.then(transform))
            .ok_or_else(|| {
                invalid(
                    effect,
                    "vector geometry exceeds the supported coordinate range",
                )
            })?;
    }
    Ok(group)
}

#[cfg(test)]
mod tests;
