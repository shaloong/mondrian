//! Authoring and graph lowering for Set Channels.

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectColorDomainContract, EffectGraphBuildError, EffectGraphBuilder,
};
use crate::{
    AuxiliaryRole, EffectColorDomain, EffectNode, EffectRenderOp, EffectType, EffectValueFormat,
    EffectWorkingPrecision, SetChannelsGrade, SetChannelsSource,
};
use mondrian_core::{
    automation::{ParameterEnumOption, PropertyBag, PropertyValue},
    ColorFrameAlpha, VisualSourceReference,
};
use std::sync::Arc;

const GROUP: &str = "设置通道";
const DESTINATIONS: [(&str, &str, &str, &str, &str); 4] = [
    (
        "red_source",
        "red_channel",
        "红色来源图层",
        "红色源通道",
        "red",
    ),
    (
        "green_source",
        "green_channel",
        "绿色来源图层",
        "绿色源通道",
        "green",
    ),
    (
        "blue_source",
        "blue_channel",
        "蓝色来源图层",
        "蓝色源通道",
        "blue",
    ),
    (
        "alpha_source",
        "alpha_channel",
        "Alpha 来源图层",
        "Alpha 源通道",
        "alpha",
    ),
];

pub(super) fn define_properties(properties: &mut PropertyBag, kind: &EffectType) {
    for (source, channel, source_label, label, default) in DESTINATIONS {
        define_builtin_property(
            properties,
            kind,
            source,
            GROUP,
            source_label,
            PropertyValue::VisualSource(VisualSourceReference::Unbound),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            kind,
            channel,
            GROUP,
            label,
            default,
            SetChannelsSource::OPTIONS
                .iter()
                .map(|&(key, label, _)| {
                    ParameterEnumOption::new(
                        key,
                        label,
                        format!("mondrian.effect.set_channels.{channel}.{key}"),
                    )
                })
                .collect(),
        );
    }
    define_builtin_property(
        properties,
        kind,
        "stretch",
        GROUP,
        "将来源拉伸至原图大小",
        PropertyValue::Bool(true),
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
    let destinations = DESTINATIONS.map(|(source, channel, _, _, _)| {
        (
            builtin_parameter_id(kind, source),
            builtin_parameter_id(kind, channel),
        )
    });
    let stretch = builtin_parameter_id(kind, "stretch");
    Arc::new(move |effect, context, graph| {
        let Some(PropertyValue::Bool(stretch)) = effect.evaluate_parameter(&stretch, context.time)
        else {
            return Err(invalid(effect, "invalid Set Channels layout".to_owned()));
        };
        let mut primary = [None; 4];
        let mut auxiliary = [None; 4];
        for (index, (source, channel)) in destinations.iter().enumerate() {
            let key = effect.evaluate_enum_parameter(channel, context.time);
            let selected = SetChannelsSource::OPTIONS
                .iter()
                .find(|&&(candidate, _, _)| key.as_deref() == Some(candidate))
                .map(|&(_, _, value)| value)
                .ok_or_else(|| {
                    invalid(effect, format!("invalid Set Channels selection {channel}"))
                })?;
            if selected.is_constant() {
                primary[index] = Some(selected);
                continue;
            }
            match effect.evaluate_visual_source_parameter(source) {
                Some(VisualSourceReference::Unbound) => primary[index] = Some(selected),
                Some(_) => auxiliary[index] = Some(selected),
                None => {
                    return Err(invalid(
                        effect,
                        format!("invalid Set Channels source {source}"),
                    ))
                }
            }
        }

        let coefficients = context.working_color_space.luminance_coefficients();
        let grade = |slots| {
            SetChannelsGrade::new(slots, stretch, coefficients)
                .map_err(|error| invalid(effect, error.to_string()))
        };
        let primary = grade(primary)?;
        if !primary.is_unary_identity() {
            graph.append_unary(EffectRenderOp::SetChannels { grade: primary });
        }

        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        for (index, selected) in auxiliary.into_iter().enumerate() {
            let Some(selected) = selected else {
                continue;
            };
            let mut slots = [None; 4];
            slots[index] = Some(selected);
            let grade = grade(slots)?;
            let producer = graph.append_visual_source_input(
                effect,
                &destinations[index].0,
                format,
                EffectColorDomainContract::SCENE_LINEAR,
            )?;
            let output = graph.add_auxiliary_effect(
                graph.current_output(),
                producer,
                EffectRenderOp::SetChannels { grade },
                AuxiliaryRole::Layer,
                grade.auxiliary_sampling(),
            );
            graph.set_current_output(output);
        }
        Ok(())
    })
}
