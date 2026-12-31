//! Shared authoring boundary for effects consuming pairwise motion.
use super::{builtin_parameter_id, define_builtin_enum_property, EffectGraphBuildError};
use crate::{dense_flow::FlowAlgorithm, EffectNode, EffectType};
use mondrian_core::{
    automation::{ParameterEnumOption, PropertyBag, PropertyValue},
    TimelineTime,
};

pub(super) fn define(properties: &mut PropertyBag, kind: &EffectType, group: &str) {
    define_builtin_enum_property(
        properties,
        kind,
        "flow_algorithm",
        group,
        "光流算法",
        "pyramidal",
        [
            ("pyramidal", "金字塔块匹配"),
            ("translation_lk", "平移引导 Lucas–Kanade"),
        ]
        .into_iter()
        .map(|(key, label)| {
            ParameterEnumOption::new(
                key,
                label,
                format!(
                    "mondrian.effect.{}.flow_algorithm.{key}",
                    kind.property_namespace()
                ),
            )
        })
        .collect(),
    );
}

pub(super) fn algorithm(effect: &EffectNode) -> Result<FlowAlgorithm, EffectGraphBuildError> {
    let id = builtin_parameter_id(&effect.effect_type, "flow_algorithm");
    match effect.evaluate_parameter(&id, TimelineTime::ZERO) {
        None => Ok(FlowAlgorithm::default()),
        Some(PropertyValue::Enum(key)) if key == "pyramidal" => Ok(FlowAlgorithm::PyramidalBlock),
        Some(PropertyValue::Enum(key)) if key == "translation_lk" => {
            Ok(FlowAlgorithm::TranslationLucasKanade)
        }
        _ => Err(EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason: "unknown optical flow algorithm".into(),
        }),
    }
}
