//! Surface projection controls and conditional environment dependency.
use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectColorDomainContract, EffectGraphBuildError, EffectGraphBuilder,
};
use crate::{
    surface_map::{RotationOrder, SurfaceMapGrade, SurfaceParameters, SurfaceShape, SurfaceSide},
    AuxiliaryRole, AuxiliarySampling, EffectColorDomain, EffectRenderOp, EffectType,
    EffectValueFormat, EffectWorkingPrecision,
};
use mondrian_core::{
    automation::{ParameterEnumOption, PropertyBag, PropertyValue},
    Color, ColorFrameAlpha, VisualSourceReference,
};
use std::sync::Arc;

const GEOMETRY: &str = "曲面几何";
const LIGHT: &str = "曲面光照";
const MATERIAL: &str = "曲面材质";
const SHAPE: &[(&str, &str, SurfaceShape)] = &[
    ("sphere", "球面", SurfaceShape::Sphere),
    ("cylinder", "柱面", SurfaceShape::Cylinder),
];
const ROTATION_ORDER: &[(&str, &str, RotationOrder)] = &[
    ("xyz", "XYZ", RotationOrder::Xyz),
    ("xzy", "XZY", RotationOrder::Xzy),
    ("yxz", "YXZ", RotationOrder::Yxz),
    ("yzx", "YZX", RotationOrder::Yzx),
    ("zxy", "ZXY", RotationOrder::Zxy),
    ("zyx", "ZYX", RotationOrder::Zyx),
];
const RENDER: &[(&str, &str, SurfaceSide)] = &[
    ("both", "双面", SurfaceSide::Both),
    ("outside", "外侧", SurfaceSide::Outside),
    ("inside", "内侧", SurfaceSide::Inside),
];
fn menu<T>(
    bag: &mut PropertyBag,
    kind: &EffectType,
    key: &str,
    label: &str,
    choices: &[(&str, &str, T)],
) {
    define_builtin_enum_property(
        bag,
        kind,
        key,
        GEOMETRY,
        label,
        choices[0].0,
        choices
            .iter()
            .map(|(value, caption, _)| {
                ParameterEnumOption::new(
                    *value,
                    *caption,
                    format!("mondrian.effect.surface_map.{key}.{value}"),
                )
            })
            .collect(),
    );
}

pub(super) fn define_properties(bag: &mut PropertyBag, kind: &EffectType) {
    let p = SurfaceParameters::default();
    menu(bag, kind, "shape", "形状", SHAPE);
    for (key, label) in [
        ("rotation_x", "X轴旋转"),
        ("rotation_y", "Y轴旋转"),
        ("rotation_z", "Z轴旋转"),
    ] {
        define_builtin_property(
            bag,
            kind,
            key,
            GEOMETRY,
            label,
            PropertyValue::Float(0.),
            None,
            None,
            Some(0.1),
        );
    }
    menu(bag, kind, "rotation_order", "旋转顺序", ROTATION_ORDER);
    define_builtin_property(
        bag,
        kind,
        "radius",
        GEOMETRY,
        "半径",
        PropertyValue::Float(p.radius),
        Some(0.),
        Some(10000.),
        Some(0.1),
    );
    define_builtin_property(
        bag,
        kind,
        "offset",
        GEOMETRY,
        "中心位置",
        PropertyValue::Vec2(p.offset.into()),
        None,
        None,
        None,
    );
    menu(bag, kind, "render", "显示面", RENDER);
    define_builtin_property(
        bag,
        kind,
        "light_intensity",
        LIGHT,
        "光强",
        PropertyValue::Float(p.light_intensity),
        Some(0.),
        Some(1000.),
        Some(0.1),
    );
    define_builtin_property(
        bag,
        kind,
        "light_color",
        LIGHT,
        "光色",
        PropertyValue::Color(Color { r: 1., g: 1., b: 1., a: 1. }),
        None,
        None,
        None,
    );
    define_builtin_property(
        bag,
        kind,
        "light_height",
        LIGHT,
        "光源高度",
        PropertyValue::Float(p.light_height),
        Some(-100.),
        Some(100.),
        Some(0.1),
    );
    define_builtin_property(
        bag,
        kind,
        "light_direction",
        LIGHT,
        "光源方向",
        PropertyValue::Float(p.light_direction),
        None,
        None,
        Some(0.1),
    );
    for (key, label, value, min, max, step) in [
        ("ambient", "环境光", p.ambient, 0., 200., 0.1),
        ("diffuse", "漫反射", p.diffuse, 0., 100., 0.1),
        ("specular", "高光", p.specular, 0., 100., 0.1),
        (
            "roughness",
            "粗糙度",
            p.roughness,
            f64::from(0.0009918_f32),
            0.5,
            0.0001,
        ),
        ("metal", "金属度", p.metal, 0., 100., 0.1),
        ("reflective", "反射率", p.reflective, 0., 100., 0.1),
    ] {
        define_builtin_property(
            bag,
            kind,
            key,
            MATERIAL,
            label,
            PropertyValue::Float(value),
            Some(min),
            Some(max),
            Some(step),
        );
    }
    define_builtin_property(
        bag,
        kind,
        "reflection_map",
        MATERIAL,
        "反射图层",
        PropertyValue::VisualSource(VisualSourceReference::Unbound),
        None,
        None,
        None,
    );
    for (key, label) in [
        ("internal_shadows", "内部阴影"),
        ("transparency_falloff", "透明度衰减"),
    ] {
        define_builtin_property(
            bag,
            kind,
            key,
            MATERIAL,
            label,
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    }
}

fn selection<T: Copy>(choices: &[(&str, &str, T)], key: Option<String>) -> Option<T> {
    choices.iter().find(|c| Some(c.0) == key.as_deref()).map(|c| c.2)
}

pub(super) fn graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let [shape, rotation_x, rotation_y, rotation_z, order, radius, offset, side, intensity, color, height, direction, ambient, diffuse, specular, roughness, metal, reflective, reflection_map, shadows, falloff] =
        [
            "shape",
            "rotation_x",
            "rotation_y",
            "rotation_z",
            "rotation_order",
            "radius",
            "offset",
            "render",
            "light_intensity",
            "light_color",
            "light_height",
            "light_direction",
            "ambient",
            "diffuse",
            "specular",
            "roughness",
            "metal",
            "reflective",
            "reflection_map",
            "internal_shadows",
            "transparency_falloff",
        ]
        .map(|key| builtin_parameter_id(kind, key));
    Arc::new(move |effect, context, graph| {
        let time = context.time;
        let invalid = |reason: &str| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason: reason.into(),
        };
        let number = |id| match effect.evaluate_parameter(id, time) {
            Some(PropertyValue::Float(v)) => Ok(v),
            _ => Err(invalid("invalid surface number")),
        };
        let toggle = |id| match effect.evaluate_parameter(id, time) {
            Some(PropertyValue::Bool(v)) => Ok(v),
            _ => Err(invalid("invalid surface switch")),
        };
        let Some(PropertyValue::Vec2(center)) = effect.evaluate_parameter(&offset, time) else {
            return Err(invalid("invalid surface offset"));
        };
        let Some(PropertyValue::Color(Color { r, g, b, a })) =
            effect.evaluate_parameter(&color, time)
        else {
            return Err(invalid("invalid surface light color"));
        };
        let p = SurfaceParameters {
            shape: selection(SHAPE, effect.evaluate_enum_parameter(&shape, time))
                .ok_or_else(|| invalid("invalid surface shape"))?,
            order: selection(ROTATION_ORDER, effect.evaluate_enum_parameter(&order, time))
                .ok_or_else(|| invalid("invalid rotation order"))?,
            side: selection(RENDER, effect.evaluate_enum_parameter(&side, time))
                .ok_or_else(|| invalid("invalid surface side"))?,
            rotation: [
                number(&rotation_x)?,
                number(&rotation_y)?,
                number(&rotation_z)?,
            ],
            radius: number(&radius)?,
            offset: center.to_array(),
            light_intensity: number(&intensity)?,
            light_color: [r, g, b, a],
            light_height: number(&height)?,
            light_direction: number(&direction)?,
            ambient: number(&ambient)?,
            diffuse: number(&diffuse)?,
            specular: number(&specular)?,
            roughness: number(&roughness)?,
            metal: number(&metal)?,
            reflective: number(&reflective)?,
            internal_shadows: toggle(&shadows)?,
            transparency_falloff: toggle(&falloff)?,
        };
        let grade = SurfaceMapGrade::new(p).map_err(|e| invalid(&e.to_string()))?;
        let op = EffectRenderOp::SurfaceMap { grade: Arc::new(grade) };
        let reference = if p.reflective > 0. && p.radius > 0. {
            effect
                .evaluate_visual_source_parameter(&reflection_map)
                .ok_or_else(|| invalid("invalid reflection map"))?
        } else {
            VisualSourceReference::Unbound
        };
        if reference == VisualSourceReference::Unbound {
            graph.append_unary(op);
        } else {
            let producer = graph.append_visual_source_input(
                effect,
                &reflection_map,
                EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    ColorFrameAlpha::StraightCoverage,
                ),
                EffectColorDomainContract::SCENE_LINEAR,
            )?;
            let output = graph.add_auxiliary_effect(
                graph.current_output(),
                producer,
                op,
                AuxiliaryRole::Map,
                AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
            );
            graph.set_current_output(output);
        }
        Ok(())
    })
}
