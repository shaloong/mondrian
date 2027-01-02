//! Author-facing definition and graph lowering for Calculations.

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectColorDomainContract, EffectGraphBuildError, EffectGraphBuilder,
};
use crate::{
    AuxiliaryRole, CalculationsChannel, CalculationsGrade, CalculationsMode,
    CalculationsParameters, EffectColorDomain, EffectNode, EffectRenderOp, EffectType,
    EffectValueFormat, EffectWorkingPrecision,
};
use mondrian_core::{
    automation::{ParameterEnumOption, PropertyBag, PropertyValue},
    ColorFrameAlpha, VisualSourceReference,
};
use std::sync::Arc;

const GROUP: &str = "计算";

pub(super) fn define_properties(properties: &mut PropertyBag, kind: &EffectType) {
    for (parameter, label) in [
        ("input_channel", "输入通道"),
        ("second_channel", "第二图层通道"),
    ] {
        define_builtin_enum_property(
            properties,
            kind,
            parameter,
            GROUP,
            label,
            "rgba",
            CalculationsChannel::OPTIONS
                .iter()
                .map(|&(key, label, _)| {
                    ParameterEnumOption::new(
                        key,
                        label,
                        format!("mondrian.effect.calculations.{parameter}.{key}"),
                    )
                })
                .collect(),
        );
    }
    for (key, label, value) in [
        ("invert_input", "反转输入", PropertyValue::Bool(false)),
        (
            "second_source",
            "第二图层",
            PropertyValue::VisualSource(VisualSourceReference::Unbound),
        ),
        ("invert_second", "反转第二图层", PropertyValue::Bool(false)),
        (
            "stretch",
            "将第二图层拉伸至原图大小",
            PropertyValue::Bool(true),
        ),
        (
            "preserve_transparency",
            "保持透明度",
            PropertyValue::Bool(false),
        ),
    ] {
        define_builtin_property(properties, kind, key, GROUP, label, value, None, None, None);
    }
    define_builtin_property(
        properties,
        kind,
        "second_opacity",
        GROUP,
        "第二图层不透明度",
        PropertyValue::Float(0.0),
        Some(0.0),
        Some(1.0),
        Some(0.01),
    );
    define_builtin_enum_property(
        properties,
        kind,
        "mode",
        GROUP,
        "混合模式",
        "normal",
        CalculationsMode::OPTIONS
            .iter()
            .map(|&(key, label, _)| {
                ParameterEnumOption::new(
                    key,
                    label,
                    format!("mondrian.effect.calculations.mode.{key}"),
                )
            })
            .collect(),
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
    let [input, invert_input, source, second, opacity, invert_second, stretch, mode, preserve] = [
        "input_channel",
        "invert_input",
        "second_source",
        "second_channel",
        "second_opacity",
        "invert_second",
        "stretch",
        "mode",
        "preserve_transparency",
    ]
    .map(|key| builtin_parameter_id(kind, key));
    Arc::new(move |effect, context, graph| {
        let channel = |id: &_| {
            let key = effect.evaluate_enum_parameter(id, context.time);
            CalculationsChannel::OPTIONS
                .iter()
                .find(|&&(candidate, _, _)| key.as_deref() == Some(candidate))
                .map(|&(_, _, value)| value)
                .ok_or_else(|| invalid(effect, format!("invalid Calculations channel {id}")))
        };
        let toggle = |id: &_| {
            if let Some(PropertyValue::Bool(value)) = effect.evaluate_parameter(id, context.time) {
                Ok(value)
            } else {
                Err(invalid(effect, format!("invalid Calculations toggle {id}")))
            }
        };
        let key = effect.evaluate_enum_parameter(&mode, context.time);
        let mode = CalculationsMode::OPTIONS
            .iter()
            .find(|&&(candidate, _, _)| key.as_deref() == Some(candidate))
            .map(|&(_, _, value)| value)
            .ok_or_else(|| invalid(effect, "invalid Calculations blend mode".to_owned()))?;
        let grade = CalculationsGrade::new(CalculationsParameters {
            input_channel: channel(&input)?,
            invert_input: toggle(&invert_input)?,
            second_channel: channel(&second)?,
            second_opacity: effect.evaluate_f32_parameter(&opacity, context.time, 0.0),
            invert_second: toggle(&invert_second)?,
            stretch: toggle(&stretch)?,
            mode,
            preserve_transparency: toggle(&preserve)?,
        })
        .map_err(|error| invalid(effect, error.to_string()))?;
        let op = EffectRenderOp::Calculations { grade };
        if grade.reads_second() {
            match effect.evaluate_visual_source_parameter(&source) {
                Some(VisualSourceReference::Unbound) => {}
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
                        AuxiliaryRole::Layer,
                        CalculationsGrade::SAMPLING,
                    );
                    graph.set_current_output(output);
                    return Ok(());
                }
                None => {
                    return Err(invalid(
                        effect,
                        "invalid Calculations second source".to_owned(),
                    ))
                }
            }
        }
        if !grade.is_unary_identity() {
            graph.append_unary(op);
        }
        Ok(())
    })
}
