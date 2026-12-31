//! Current-time map plus a separately authenticated sparse temporal result.
use super::*;
use crate::time_displacement::TimeDisplacementGrade;

#[cfg(test)]
mod tests;

pub(super) static TIME_DISPLACEMENT: Builtin = Builtin {
    define: |properties, kind| {
        for (key, label, value, min, max, step) in [
            (
                "map_source",
                "时间置换图层",
                PropertyValue::VisualSource(mondrian_core::VisualSourceReference::Unbound),
                None,
                None,
                None,
            ),
            (
                "max_displacement_time",
                "最大移位时间（秒）",
                PropertyValue::Float(1.),
                Some(-3600.),
                Some(3600.),
                Some(0.001),
            ),
            (
                "time_resolution",
                "时间分辨率（帧/秒）",
                PropertyValue::Float(60.),
                Some(0.009995_f32 as f64),
                Some(3600.),
                Some(0.001),
            ),
            (
                "stretch_map",
                "拉伸置换图以适应画面",
                PropertyValue::Bool(true),
                None,
                None,
                None,
            ),
        ] {
            define_builtin_property(
                properties,
                kind,
                key,
                "时间置换",
                label,
                value,
                min,
                max,
                step,
            );
        }
    },
    factory: Factory::Frame(|kind| {
        let [source, max, rate, stretch] = [
            "map_source",
            "max_displacement_time",
            "time_resolution",
            "stretch_map",
        ]
        .map(|key| builtin_parameter_id(kind, key));
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let number = |key: &ParameterId| match effect.evaluate_parameter(key, context.time) {
                Some(PropertyValue::Float(value)) => Ok(value),
                _ => Err(invalid(format!("expected a number for {key}"))),
            };
            let Some(PropertyValue::Bool(stretch)) =
                effect.evaluate_parameter(&stretch, context.time)
            else {
                return Err(invalid("expected a boolean for stretch_map".into()));
            };
            let max = number(&max)?;
            let rate = number(&rate)?;
            if max == 0. {
                return Ok(());
            }
            let frame = context.frame_context.ok_or_else(|| {
                invalid("time displacement requires the clip's frame context".into())
            })?;
            let Some(grade) = TimeDisplacementGrade::new(
                max,
                rate,
                stretch,
                frame,
                context.time,
                context.working_color_space.luminance_coefficients(),
            )
            .map_err(|error| invalid(error.to_string()))?
            else {
                return Ok(());
            };
            if !graph.supports_time_displacement_prefix() {
                return Err(invalid("time displacement requires a constant input grid and cannot sample another time displacement".into()));
            }
            let map = graph.append_visual_source_input(
                effect,
                &source,
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                EffectColorDomainContract::SCENE_LINEAR,
            )?;
            let result = graph.append_stage_input()?;
            graph.append_multi_source(
                crate::MultiSourceEffect::TimeDisplacement(grade),
                [Some(map), Some(result)],
            );
            Ok(())
        })
    }),
};
