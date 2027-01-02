//! Author-facing controls and native graph lowering for Vector Blur.

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectColorDomainContract, EffectGraphBuildError, EffectGraphBuilder,
};
use crate::{
    AuxiliaryCoordinateMapping, AuxiliaryFilter, AuxiliaryOutOfBounds, AuxiliaryRole,
    AuxiliarySampling, EffectColorDomain, EffectNode, EffectRenderOp, EffectType,
    EffectValueFormat, EffectWorkingPrecision, VectorBlurGrade, VectorBlurProperty, VectorBlurType,
};
use mondrian_core::{
    automation::{ParameterEnumOption, PropertyBag, PropertyValue},
    ColorFrameAlpha, VisualSourceReference,
};
use std::sync::Arc;

const GROUP: &str = "矢量模糊";

pub(super) fn define_properties(properties: &mut PropertyBag, kind: &EffectType) {
    for (name, label, default, values) in [
        (
            "blur_type",
            "类型",
            "natural",
            VectorBlurType::OPTIONS.map(|(key, label, _)| (key, label)).to_vec(),
        ),
        (
            "property",
            "通道属性",
            "lightness",
            VectorBlurProperty::OPTIONS.map(|(key, label, _)| (key, label)).to_vec(),
        ),
    ] {
        define_builtin_enum_property(
            properties,
            kind,
            name,
            GROUP,
            label,
            default,
            values
                .into_iter()
                .map(|(key, label)| {
                    ParameterEnumOption::new(
                        key,
                        label,
                        format!("mondrian.effect.vector_blur.{name}.{key}"),
                    )
                })
                .collect(),
        );
    }
    for (name, label, default, min, max, step) in [
        ("amount", "模糊量", 0.0, Some(-500.0), Some(500.0), 0.1),
        ("angle_offset", "角度偏移", 0.0, None, None, 0.1),
        (
            "ridge_smoothness",
            "脊线平滑度",
            1.0,
            Some(0.0),
            Some(100.0),
            0.1,
        ),
        (
            "map_softness",
            "矢量图柔化",
            15.0,
            Some(0.0),
            Some(500.0),
            0.1,
        ),
    ] {
        define_builtin_property(
            properties,
            kind,
            name,
            GROUP,
            label,
            PropertyValue::Float(default),
            min,
            max,
            Some(step),
        );
    }
    define_builtin_property(
        properties,
        kind,
        "vector_map",
        GROUP,
        "矢量图",
        PropertyValue::VisualSource(VisualSourceReference::Unbound),
        None,
        None,
        None,
    );
}

fn invalid(effect: &EffectNode, reason: String) -> EffectGraphBuildError {
    EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason,
    }
}

pub(super) fn graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let [blur_type, amount, angle, ridge, source, property, softness] = [
        "blur_type",
        "amount",
        "angle_offset",
        "ridge_smoothness",
        "vector_map",
        "property",
        "map_softness",
    ]
    .map(|name| builtin_parameter_id(kind, name));
    Arc::new(move |effect, context, graph| {
        let type_key = effect.evaluate_enum_parameter(&blur_type, context.time);
        let kind = VectorBlurType::OPTIONS
            .into_iter()
            .find(|&(candidate, _, _)| type_key.as_deref() == Some(candidate))
            .map(|(_, _, kind)| kind)
            .ok_or_else(|| invalid(effect, "invalid Vector Blur type".into()))?;
        let property_key = effect.evaluate_enum_parameter(&property, context.time);
        let property = VectorBlurProperty::OPTIONS
            .into_iter()
            .find(|&(candidate, _, _)| property_key.as_deref() == Some(candidate))
            .map(|(_, _, property)| property)
            .ok_or_else(|| invalid(effect, "invalid Vector Blur property".into()))?;
        let grade = VectorBlurGrade::new(
            kind,
            effect.evaluate_f32_parameter(&amount, context.time, 0.0),
            effect.evaluate_f32_parameter(&angle, context.time, 0.0),
            effect.evaluate_f32_parameter(&ridge, context.time, 1.0),
            property,
            effect.evaluate_f32_parameter(&softness, context.time, 15.0),
            context.working_color_space.luminance_coefficients(),
        )
        .map_err(|error| invalid(effect, error.to_string()))?;
        if grade.is_identity() {
            return Ok(());
        }

        let op = EffectRenderOp::VectorBlur { grade };
        match effect.evaluate_visual_source_parameter(&source) {
            Some(VisualSourceReference::Unbound) => {
                graph.append_unary(op);
            }
            Some(_) => {
                let auxiliary = graph.append_visual_source_input(
                    effect,
                    &source,
                    EffectValueFormat::new(
                        EffectWorkingPrecision::Float32,
                        EffectColorDomain::SceneLinearRgb,
                        ColorFrameAlpha::StraightCoverage,
                    ),
                    EffectColorDomainContract::SCENE_LINEAR,
                )?;
                let output = graph.add_auxiliary_effect(
                    graph.current_output(),
                    auxiliary,
                    op,
                    AuxiliaryRole::Map,
                    AuxiliarySampling::new(
                        AuxiliaryCoordinateMapping::FrameTransform,
                        AuxiliaryFilter::Linear,
                        AuxiliaryOutOfBounds::Clamp,
                    ),
                );
                graph.set_current_output(output);
            }
            None => return Err(invalid(effect, "invalid Vector Blur map source".into())),
        }
        Ok(())
    })
}
