//! Authoring for environment projection. Layout selection never changes
//! the number of raster dependencies.
use super::*;
use crate::environment_map::{EnvironmentMapGrade, EnvironmentMapping};
use crate::{
    AuxiliaryRole, AuxiliarySampling, EffectColorDomain, EffectValueFormat, EffectWorkingPrecision,
};
use mondrian_core::{ColorFrameAlpha, VisualSourceReference};

const KEYS: [&str; 5] = [
    "environment",
    "mapping",
    "horizontal_pan",
    "filter_environment",
    "lens_distortion",
];
const GROUP: &str = "环境贴图";
pub(super) fn define_properties(bag: &mut PropertyBag, kind: &EffectType) {
    define_builtin_property(
        bag,
        kind,
        KEYS[0],
        GROUP,
        "环境图层",
        PropertyValue::VisualSource(VisualSourceReference::Unbound),
        None,
        None,
        None,
    );
    define_builtin_enum_property(
        bag,
        kind,
        KEYS[1],
        GROUP,
        "映射",
        "equirectangular",
        [
            ("equirectangular", "经纬球面"),
            ("angular_probe", "角度探针"),
            ("vertical_cross", "垂直十字"),
        ]
        .into_iter()
        .map(|(key, label)| {
            ParameterEnumOption::new(
                key,
                label,
                format!("mondrian.effect.environment_map.mapping.{key}"),
            )
        })
        .collect(),
    );
    define_builtin_property(
        bag,
        kind,
        KEYS[2],
        GROUP,
        "水平旋转",
        PropertyValue::Float(0.),
        Some(-10000.),
        Some(10000.),
        Some(0.1),
    );
    define_builtin_property(
        bag,
        kind,
        KEYS[3],
        GROUP,
        "过滤环境",
        PropertyValue::Bool(false),
        None,
        None,
        None,
    );
    define_builtin_property(
        bag,
        kind,
        KEYS[4],
        GROUP,
        "镜头畸变",
        PropertyValue::Float(0.),
        Some(-200.),
        Some(500.),
        Some(0.1),
    );
}
pub(super) fn graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let [source, mapping, pan, filter, lens] = KEYS.map(|key| builtin_parameter_id(kind, key));
    Arc::new(move |effect, context, graph| {
        let invalid = || EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason: "invalid environment projection controls".into(),
        };
        let t = context.time;
        let chart = match effect.evaluate_enum_parameter(&mapping, t).as_deref() {
            Some("equirectangular") => EnvironmentMapping::Equirectangular,
            Some("angular_probe") => EnvironmentMapping::AngularProbe,
            Some("vertical_cross") => EnvironmentMapping::VerticalCross,
            _ => return Err(invalid()),
        };
        let number = |id| match effect.evaluate_parameter(id, t) {
            Some(PropertyValue::Float(v)) => Ok(v),
            _ => Err(invalid()),
        };
        let Some(PropertyValue::Bool(filtered)) = effect.evaluate_parameter(&filter, t) else {
            return Err(invalid());
        };
        let grade = EnvironmentMapGrade::new(chart, number(&pan)?, filtered, number(&lens)?)
            .ok_or_else(invalid)?;
        let op = EffectRenderOp::EnvironmentMap { grade: Arc::new(grade) };
        if effect.evaluate_visual_source_parameter(&source).ok_or_else(invalid)?
            == VisualSourceReference::Unbound
        {
            graph.append_unary(op);
        } else {
            let layer = graph.append_visual_source_input(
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
                layer,
                op,
                AuxiliaryRole::Map,
                AuxiliarySampling::PRIMARY_GRID_LINEAR_CLAMP,
            );
            graph.set_current_output(output);
        }
        Ok(())
    })
}
