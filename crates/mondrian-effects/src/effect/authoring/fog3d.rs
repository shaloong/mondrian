//! Clip-bound atmosphere. The first input is always an original depth
//! measurement. Only the second one belongs to the authored visual graph.
use super::*;
use crate::fog3d::{Fog3DGrade, Fog3DParameters};
use mondrian_core::VisualSourceReference;

pub(super) static FOG_3D: Builtin = Builtin {
    define: |properties, kind| {
        let p = Fog3DParameters::default();
        let [r, g, b, a] = p.color;
        for (key, label, value, limit) in [
            (
                "color",
                "雾颜色",
                PropertyValue::Color(mondrian_core::Color { r, g, b, a }),
                None,
            ),
            (
                "start_depth",
                "雾开始深度",
                PropertyValue::Float(p.start_depth),
                None,
            ),
            (
                "end_depth",
                "雾结束深度",
                PropertyValue::Float(p.end_depth),
                None,
            ),
            (
                "opacity",
                "雾不透明度",
                PropertyValue::Float(p.opacity),
                Some(100.),
            ),
            (
                "scattering",
                "散布浓度",
                PropertyValue::Float(p.scattering),
                Some(100.),
            ),
            (
                "fog_background",
                "多雾背景",
                PropertyValue::Float(p.fog_background),
                Some(1.),
            ),
            (
                "gradient_layer",
                "渐变图层",
                PropertyValue::VisualSource(VisualSourceReference::Unbound),
                None,
            ),
            (
                "layer_contribution",
                "图层贡献",
                PropertyValue::Float(p.layer_contribution),
                Some(100.),
            ),
        ] {
            define_builtin_property(
                properties,
                kind,
                key,
                "通道",
                label,
                value,
                limit.map(|_| 0.),
                limit,
                None,
            );
        }
    },
    factory: Factory::Frame(build),
};

fn build(kind: &EffectType) -> EffectGraphBuilder {
    let [color, start, end, opacity, scattering, background, layer, contribution] = [
        "color",
        "start_depth",
        "end_depth",
        "opacity",
        "scattering",
        "fog_background",
        "gradient_layer",
        "layer_contribution",
    ]
    .map(|key| builtin_parameter_id(kind, key));
    Arc::new(move |effect, context, graph| {
        let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        };
        let number = |key: &ParameterId| match effect.evaluate_parameter(key, context.time) {
            Some(PropertyValue::Float(x)) => Ok(x),
            _ => Err(invalid(format!("expected a number for {key}"))),
        };
        let Some(PropertyValue::Color(tint)) = effect.evaluate_parameter(&color, context.time)
        else {
            return Err(invalid(format!("expected a color for {color}")));
        };
        let grade = Fog3DGrade::new(Fog3DParameters {
            color: [tint.r, tint.g, tint.b, tint.a],
            start_depth: number(&start)?,
            end_depth: number(&end)?,
            opacity: number(&opacity)?,
            scattering: number(&scattering)?,
            fog_background: number(&background)?,
            layer_contribution: number(&contribution)?,
        })
        .map_err(|e| invalid(e.to_string()))?;
        let depth = graph.append_stage_input()?;
        let gradient = match effect.evaluate_visual_source_parameter(&layer) {
            Some(VisualSourceReference::Unbound) => None,
            Some(_) => Some(graph.append_visual_source_input(
                effect,
                &layer,
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                EffectColorDomainContract::SCENE_LINEAR,
            )?),
            None => return Err(invalid(format!("expected a visual source for {layer}"))),
        };
        graph.append_multi_source(
            crate::MultiSourceEffect::Fog3D(grade),
            [Some(depth), gradient],
        );
        Ok(())
    })
}

#[cfg(test)]
mod tests;
