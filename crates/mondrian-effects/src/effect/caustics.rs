//! Authoring and graph binding for independent bottom, water and sky images.
use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectGraphBuildError, EffectGraphBuilder,
};
use crate::{
    caustics::{CausticsGrade, CausticsParameters, CausticsSource, Fit, Light, Repeat},
    EffectType, MultiSourceEffect,
};
use mondrian_core::{
    automation::{ParameterEnumOption, ParameterUnit, PropertyBag, PropertyValue},
    Color, VisualSourceReference,
};
use std::sync::Arc;

const GROUP: &str = "焦散";
const REPEAT: &[(&str, &str, Repeat)] = &[
    ("once", "单次", Repeat::Once),
    ("tile", "平铺", Repeat::Tile),
    ("mirror", "镜像", Repeat::Mirror),
];
const FIT: &[(&str, &str, Fit)] = &[
    ("center", "居中", Fit::Center),
    ("stretch", "拉伸适配", Fit::Stretch),
];
const LIGHT: &[(&str, &str, Light)] = &[
    ("point", "点光", Light::Point),
    ("distant", "平行光", Light::Distant),
    ("overhead", "顶光", Light::Overhead),
    ("first_sequence", "首个序列灯", Light::FirstSequence),
];

fn menu<T: PartialEq>(
    bag: &mut PropertyBag,
    kind: &EffectType,
    key: &str,
    label: &str,
    options: &[(&str, &str, T)],
    value: T,
) {
    let default = options.iter().find(|row| row.2 == value).expect("default choice").0;
    define_builtin_enum_property(
        bag,
        kind,
        key,
        GROUP,
        label,
        default,
        options
            .iter()
            .map(|(id, name, _)| {
                ParameterEnumOption::new(*id, *name, format!("mondrian.effect.caustics.{key}.{id}"))
            })
            .collect(),
    );
}

pub(super) fn parameter_unit(key: &str) -> ParameterUnit {
    match key {
        "wave_height" | "water_depth" | "surface_opacity" => ParameterUnit::Normalized,
        "smoothing" | "blur" | "light_position" => ParameterUnit::Pixels,
        _ => ParameterUnit::Unitless,
    }
}

const LEGACY_LIGHT_COUNT: usize = 3;

/// Only the complete old descriptor set may select the original menu.
/// The normal schema checker compares every option and every other field.
pub(crate) fn legacy_caustics_properties(effect: &crate::EffectNode) -> Option<PropertyBag> {
    if effect.effect_type != EffectType::Caustics {
        return None;
    }
    let id = builtin_parameter_id(&effect.effect_type, "light_type");
    let old = effect.properties.iter().any(|(_, p)| {
        p.descriptor.parameter_id() == &id
            && p.descriptor.schema.enum_options.len() == LEGACY_LIGHT_COUNT
    });
    old.then(|| {
        let mut bag = PropertyBag::default();
        define_with_lights(&mut bag, &effect.effect_type, &LIGHT[..LEGACY_LIGHT_COUNT]);
        bag
    })
}

pub(super) fn define_properties(bag: &mut PropertyBag, kind: &EffectType) {
    define_with_lights(bag, kind, LIGHT);
}

fn define_with_lights(bag: &mut PropertyBag, kind: &EffectType, lights: &[(&str, &str, Light)]) {
    let p = CausticsParameters::default();
    let scalar = |bag: &mut PropertyBag, key: &str, label: &str| {
        let (_, v, min, max) =
            p.scalars().into_iter().find(|row| row.0 == key).expect("registered scalar");
        let step = if key == "light_height" { 0.0001 } else { 0.01 };
        define_builtin_property(
            bag,
            kind,
            key,
            GROUP,
            label,
            PropertyValue::Float(v),
            Some(f64::from(min)),
            Some(f64::from(max)),
            Some(step),
        );
    };
    let rgba = |[r, g, b, a]: [f32; 4]| Color { r, g, b, a };
    define_builtin_property(
        bag,
        kind,
        CausticsSource::Bottom.key(),
        GROUP,
        "底部",
        PropertyValue::VisualSource(VisualSourceReference::Unbound),
        None,
        None,
        None,
    );
    scalar(bag, "bottom_scale", "底部缩放");
    menu(
        bag,
        kind,
        "bottom_repeat",
        "底部重复模式",
        REPEAT,
        p.bottom_repeat,
    );
    menu(bag, kind, "bottom_fit", "底部尺寸适配", FIT, p.bottom_fit);
    scalar(bag, "blur", "底部模糊");
    define_builtin_property(
        bag,
        kind,
        CausticsSource::WaterSurface.key(),
        GROUP,
        "水面",
        PropertyValue::VisualSource(VisualSourceReference::Unbound),
        None,
        None,
        None,
    );
    scalar(bag, "wave_height", "波形高度");
    scalar(bag, "smoothing", "平滑");
    scalar(bag, "water_depth", "水深度");
    scalar(bag, "refractive_index", "折射率");
    define_builtin_property(
        bag,
        kind,
        "surface_color",
        GROUP,
        "表面颜色",
        PropertyValue::Color(rgba(p.surface_color)),
        None,
        None,
        None,
    );
    scalar(bag, "surface_opacity", "表面不透明度");
    scalar(bag, "caustics_strength", "焦散强度");
    define_builtin_property(
        bag,
        kind,
        CausticsSource::Sky.key(),
        GROUP,
        "天空",
        PropertyValue::VisualSource(VisualSourceReference::Unbound),
        None,
        None,
        None,
    );
    scalar(bag, "sky_scale", "天空缩放");
    menu(
        bag,
        kind,
        "sky_repeat",
        "天空重复模式",
        REPEAT,
        p.sky_repeat,
    );
    menu(bag, kind, "sky_fit", "天空尺寸适配", FIT, p.sky_fit);
    scalar(bag, "sky_intensity", "天空强度");
    scalar(bag, "sky_convergence", "天空融合");
    menu(bag, kind, "light_type", "灯光类型", lights, p.light_type);
    scalar(bag, "light_intensity", "灯光强度");
    define_builtin_property(
        bag,
        kind,
        "light_color",
        GROUP,
        "灯光颜色",
        PropertyValue::Color(rgba(p.light_color)),
        None,
        None,
        None,
    );
    define_builtin_property(
        bag,
        kind,
        "light_position",
        GROUP,
        "灯光位置",
        PropertyValue::Vec2(p.light_position.into()),
        None,
        None,
        None,
    );
    scalar(bag, "light_height", "灯光高度");
    scalar(bag, "ambient", "周围光");
    scalar(bag, "diffuse", "漫反射");
    scalar(bag, "specular", "镜面反射");
    scalar(bag, "highlight_sharpness", "高光锐度");
}

fn select<T: Copy>(options: &[(&str, &str, T)], key: Option<String>) -> Option<T> {
    options.iter().find(|v| Some(v.0) == key.as_deref()).map(|v| v.2)
}

pub(super) fn graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let roles = CausticsSource::ALL.map(|role| builtin_parameter_id(kind, role.key()));
    let [bottom_scale, bottom_repeat, bottom_fit, blur, wave_height, smoothing, water_depth, refractive_index, surface_color, surface_opacity, caustics_strength, sky_scale, sky_repeat, sky_fit, sky_intensity, sky_convergence, light_type, light_intensity, light_color, light_position, light_height, ambient, diffuse, specular, highlight_sharpness] =
        [
            "bottom_scale",
            "bottom_repeat",
            "bottom_fit",
            "blur",
            "wave_height",
            "smoothing",
            "water_depth",
            "refractive_index",
            "surface_color",
            "surface_opacity",
            "caustics_strength",
            "sky_scale",
            "sky_repeat",
            "sky_fit",
            "sky_intensity",
            "sky_convergence",
            "light_type",
            "light_intensity",
            "light_color",
            "light_position",
            "light_height",
            "ambient",
            "diffuse",
            "specular",
            "highlight_sharpness",
        ]
        .map(|k| builtin_parameter_id(kind, k));
    Arc::new(move |effect, context, graph| {
        let invalid = |reason: &str| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason: reason.into(),
        };
        let time = context.time;
        let number = |id| match effect.evaluate_parameter(id, time) {
            Some(PropertyValue::Float(v)) => Ok(v),
            _ => Err(invalid("invalid caustics scalar")),
        };
        let color = |id| match effect.evaluate_parameter(id, time) {
            Some(PropertyValue::Color(Color { r, g, b, a })) => Ok([r, g, b, a]),
            _ => Err(invalid("invalid caustics color")),
        };
        let Some(PropertyValue::Vec2(position)) = effect.evaluate_parameter(&light_position, time)
        else {
            return Err(invalid("invalid caustics light position"));
        };
        let p = CausticsParameters {
            working_space: context.working_color_space,
            bottom_scale: number(&bottom_scale)?,
            bottom_repeat: select(REPEAT, effect.evaluate_enum_parameter(&bottom_repeat, time))
                .ok_or_else(|| invalid("invalid caustics bottom_repeat"))?,
            bottom_fit: select(FIT, effect.evaluate_enum_parameter(&bottom_fit, time))
                .ok_or_else(|| invalid("invalid caustics bottom_fit"))?,
            blur: number(&blur)?,
            wave_height: number(&wave_height)?,
            smoothing: number(&smoothing)?,
            water_depth: number(&water_depth)?,
            refractive_index: number(&refractive_index)?,
            surface_color: color(&surface_color)?,
            surface_opacity: number(&surface_opacity)?,
            caustics_strength: number(&caustics_strength)?,
            sky_scale: number(&sky_scale)?,
            sky_repeat: select(REPEAT, effect.evaluate_enum_parameter(&sky_repeat, time))
                .ok_or_else(|| invalid("invalid caustics sky_repeat"))?,
            sky_fit: select(FIT, effect.evaluate_enum_parameter(&sky_fit, time))
                .ok_or_else(|| invalid("invalid caustics sky_fit"))?,
            sky_intensity: number(&sky_intensity)?,
            sky_convergence: number(&sky_convergence)?,
            light_type: select(LIGHT, effect.evaluate_enum_parameter(&light_type, time))
                .ok_or_else(|| invalid("invalid caustics light_type"))?,
            light_intensity: number(&light_intensity)?,
            light_color: color(&light_color)?,
            light_position: position.to_array(),
            light_height: number(&light_height)?,
            ambient: number(&ambient)?,
            diffuse: number(&diffuse)?,
            specular: number(&specular)?,
            highlight_sharpness: number(&highlight_sharpness)?,
        };
        let grade = CausticsGrade::new(p).map_err(|e| invalid(&e.to_string()))?;
        let op = MultiSourceEffect::Caustics(Arc::new(grade));
        let sources = super::visual_source_ports(graph, effect, &op, roles.each_ref())?;
        graph.append_multi_source(op, sources);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
        EffectGpuSpatialPass, EffectGpuStage,
    };
    use mondrian_core::{AssetId, TimelineTime, WorkingColorSpace};

    #[test]
    fn caustics_first_sequence_selection_survives_authoring_and_binds_exact_sample() {
        let kind = EffectType::Caustics;
        let mut node = instantiate_effect_node(kind.clone()).unwrap();
        node.set_static_value_by_parameter(
            &kind.parameter_id("light_type").unwrap(),
            PropertyValue::Enum("first_sequence".into()),
        )
        .unwrap();
        let restored: crate::EffectNode =
            serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
        assert!(legacy_caustics_properties(&restored).is_none());
        let graph = compile_clip_effect_graph(
            &[restored],
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        assert!(graph.requires_scene_lighting());
        let frozen = Arc::new(
            crate::SceneLighting::freeze(&[mondrian_core::SceneLightSample::default()]).unwrap(),
        );
        let bound = graph.bind_scene_lighting(Some(&frozen), None);
        let lowered = lower_effect_graph_to_gpu_pipeline(&bound).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::Caustics { grade, .. }, ..
        }] = lowered.stages()
        else {
            panic!("expected a caustics pass");
        };
        assert_eq!(grade.parameters().light_type, Light::FirstSequence);
        assert!(grade.validate_lighting().is_ok());
        assert!(!grade.requires_projection());
    }

    #[test]
    fn caustics_original_light_menus_round_trip_without_accepting_changed_schemas() {
        let kind = EffectType::Caustics;
        let mut node = instantiate_effect_node(kind.clone()).unwrap();
        assert!(legacy_caustics_properties(&node).is_none());
        let compile = |effect| {
            compile_clip_effect_graph(
                &[effect],
                &[],
                TimelineTime::ZERO,
                WorkingColorSpace::LinearRec709,
            )
        };
        for &(key, _, light) in &LIGHT[..LEGACY_LIGHT_COUNT] {
            node.properties = PropertyBag::default();
            define_with_lights(&mut node.properties, &kind, &LIGHT[..LEGACY_LIGHT_COUNT]);
            node.set_static_value_by_parameter(
                &kind.parameter_id("light_type").unwrap(),
                PropertyValue::Enum(key.into()),
            )
            .unwrap();
            let reopened: crate::EffectNode =
                serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
            assert!(legacy_caustics_properties(&reopened).is_some());
            let graph = compile(reopened).unwrap();
            let lowered = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
            let [EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::Caustics { grade, .. }, ..
            }] = lowered.stages()
            else {
                panic!("expected caustics pass");
            };
            assert_eq!(grade.parameters().light_type, light);
            assert!(!grade.uses_composition_lights());
        }
        let mut wrong = LIGHT[..LEGACY_LIGHT_COUNT].to_vec();
        wrong[2].0 = "unknown_light";
        node.properties = PropertyBag::default();
        define_with_lights(&mut node.properties, &kind, &wrong);
        assert!(compile(node).is_err());
    }

    #[test]
    fn caustics_authored_roles_share_resources_and_preserve_working_luminance() {
        let kind = EffectType::Caustics;
        let mut node = instantiate_effect_node(kind.clone()).unwrap();
        assert_eq!(node.properties.iter().count(), 28);
        let asset = || VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: Default::default(),
        };
        let bottom = asset();
        for (name, value) in [
            ("bottom", PropertyValue::VisualSource(bottom)),
            ("water_surface", PropertyValue::VisualSource(asset())),
            ("sky", PropertyValue::VisualSource(bottom)),
            ("light_type", PropertyValue::Enum("overhead".into())),
            ("sky_fit", PropertyValue::Enum("stretch".into())),
            ("bottom_scale", PropertyValue::Float(-1.5)),
            ("caustics_strength", PropertyValue::Float(3.5)),
        ] {
            node.set_static_value_by_parameter(&kind.parameter_id(name).unwrap(), value)
                .unwrap();
        }
        let restored: crate::EffectNode =
            serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
        for space in [WorkingColorSpace::LinearRec709, WorkingColorSpace::AcesCg] {
            let graph = compile_clip_effect_graph(
                std::slice::from_ref(&restored),
                &[],
                TimelineTime::ZERO,
                space,
            )
            .unwrap();
            assert_eq!(graph.auxiliary_inputs().len(), 2);
            let lowered = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
            assert!(lowered.requires_image_sampling());
            let [EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::Caustics { grade, slots, .. },
                ..
            }] = lowered.stages()
            else {
                panic!("expected a single water projection pass");
            };
            assert_eq!(slots.len(), 3);
            assert!(slots.iter().all(Option::is_some));
            assert_eq!(slots[0], slots[2]);
            assert_ne!(slots[0], slots[1]);
            assert_eq!(
                grade.parameters(),
                CausticsParameters {
                    working_space: space,
                    light_type: Light::Overhead,
                    sky_fit: Fit::Stretch,
                    bottom_scale: -1.5,
                    caustics_strength: 3.5,
                    ..Default::default()
                }
            );
        }
    }
}
