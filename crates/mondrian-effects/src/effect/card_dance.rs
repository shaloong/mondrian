//! One schema owns all parameter IDs, option keys and persistence defaults.
use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectGraphBuildError, EffectGraphBuilder,
};
use crate::card_dance::{
    CardCamera, CardDanceGrade, CardDanceParameters, CardDanceSource, CardDriver, CardLight,
    CardLighting, CardOrder, CardProjection,
};
use crate::EffectType;
use mondrian_core::{
    automation::{ParameterEnumOption, ParameterUnit, PropertyBag, PropertyValue},
    Color, VisualSourceReference,
};
use std::{collections::BTreeMap, sync::Arc};

type MenuOptions = &'static [(&'static str, &'static str)];
const GRIDS: MenuOptions = &[("independent", "独立行列"), ("square", "按行数生成方格")];
const ROTATIONS: MenuOptions = &[
    ("xyz", "XYZ"),
    ("xzy", "XZY"),
    ("yxz", "YXZ"),
    ("yzx", "YZX"),
    ("zxy", "ZXY"),
    ("zyx", "ZYX"),
];
const TRANSFORMS: MenuOptions = &[
    ("srt", "缩放 → 旋转 → 平移"),
    ("str", "缩放 → 平移 → 旋转"),
    ("rst", "旋转 → 缩放 → 平移"),
    ("rts", "旋转 → 平移 → 缩放"),
    ("tsr", "平移 → 缩放 → 旋转"),
    ("trs", "平移 → 旋转 → 缩放"),
];
const CAMERAS: MenuOptions = &[
    ("perspective", "透视"),
    ("orthographic", "正交"),
    ("corner_pin", "边角定位"),
];
const CAMERA_ORDERS: MenuOptions = &[
    ("xyzt", "XYZ → 平移"),
    ("xzyt", "XZY → 平移"),
    ("yxzt", "YXZ → 平移"),
    ("yzxt", "YZX → 平移"),
    ("zxyt", "ZXY → 平移"),
    ("zyxt", "ZYX → 平移"),
    ("txyz", "平移 → XYZ"),
    ("txzy", "平移 → XZY"),
    ("tyxz", "平移 → YXZ"),
    ("tyzx", "平移 → YZX"),
    ("tzxy", "平移 → ZXY"),
    ("tzyx", "平移 → ZYX"),
];
const LIGHTS: MenuOptions = &[
    ("parallel", "平行光"),
    ("point", "点光"),
    ("unlit", "无光照"),
];
const DRIVERS: MenuOptions = &[
    ("none", "无"),
    ("gradient_1_luminance", "渐变 1 · 亮度"),
    ("gradient_1_red", "渐变 1 · 红色"),
    ("gradient_1_green", "渐变 1 · 绿色"),
    ("gradient_1_blue", "渐变 1 · 蓝色"),
    ("gradient_1_alpha", "渐变 1 · Alpha"),
    ("gradient_2_luminance", "渐变 2 · 亮度"),
    ("gradient_2_red", "渐变 2 · 红色"),
    ("gradient_2_green", "渐变 2 · 绿色"),
    ("gradient_2_blue", "渐变 2 · 蓝色"),
    ("gradient_2_alpha", "渐变 2 · Alpha"),
];

#[derive(Clone, Copy)]
enum Control {
    Number(f32, f64, f64),
    Count(i64),
    Angle,
    Point([f32; 2]),
    Toggle,
    Tint,
    Source,
    Menu(MenuOptions),
}
use Control::*;
const FIELDS: [(&str, &str, Control); 55] = [
    ("grid_mode", "网格布局", Menu(GRIDS)),
    ("rows", "行数", Count(9)),
    ("columns", "列数", Count(12)),
    (CardDanceSource::Back.key(), "背面图层", Source),
    (CardDanceSource::Gradient1.key(), "渐变图层 1", Source),
    (CardDanceSource::Gradient2.key(), "渐变图层 2", Source),
    ("rotation_order", "旋转顺序", Menu(ROTATIONS)),
    ("transform_order", "变换顺序", Menu(TRANSFORMS)),
    ("position_x_driver", "X 位置 · 驱动", Menu(DRIVERS)),
    (
        "position_x_multiplier",
        "X 位置 · 乘数",
        Number(1., -1000., 1000.),
    ),
    (
        "position_x_offset",
        "X 位置 · 偏移",
        Number(0., -1000., 1000.),
    ),
    ("position_y_driver", "Y 位置 · 驱动", Menu(DRIVERS)),
    (
        "position_y_multiplier",
        "Y 位置 · 乘数",
        Number(1., -1000., 1000.),
    ),
    (
        "position_y_offset",
        "Y 位置 · 偏移",
        Number(0., -1000., 1000.),
    ),
    ("position_z_driver", "Z 位置 · 驱动", Menu(DRIVERS)),
    (
        "position_z_multiplier",
        "Z 位置 · 乘数",
        Number(1., -1000., 1000.),
    ),
    (
        "position_z_offset",
        "Z 位置 · 偏移",
        Number(0., -1000., 1000.),
    ),
    ("rotation_x_driver", "X 轴旋转 · 驱动", Menu(DRIVERS)),
    (
        "rotation_x_multiplier",
        "X 轴旋转 · 乘数",
        Number(90., -1800., 1800.),
    ),
    (
        "rotation_x_offset",
        "X 轴旋转 · 偏移",
        Number(0., -1800., 1800.),
    ),
    ("rotation_y_driver", "Y 轴旋转 · 驱动", Menu(DRIVERS)),
    (
        "rotation_y_multiplier",
        "Y 轴旋转 · 乘数",
        Number(90., -1800., 1800.),
    ),
    (
        "rotation_y_offset",
        "Y 轴旋转 · 偏移",
        Number(0., -1800., 1800.),
    ),
    ("rotation_z_driver", "Z 轴旋转 · 驱动", Menu(DRIVERS)),
    (
        "rotation_z_multiplier",
        "Z 轴旋转 · 乘数",
        Number(90., -1800., 1800.),
    ),
    (
        "rotation_z_offset",
        "Z 轴旋转 · 偏移",
        Number(0., -1800., 1800.),
    ),
    ("scale_x_driver", "X 轴缩放 · 驱动", Menu(DRIVERS)),
    (
        "scale_x_multiplier",
        "X 轴缩放 · 乘数",
        Number(1., -1000., 1000.),
    ),
    (
        "scale_x_offset",
        "X 轴缩放 · 偏移",
        Number(1., -1000., 1000.),
    ),
    ("scale_y_driver", "Y 轴缩放 · 驱动", Menu(DRIVERS)),
    (
        "scale_y_multiplier",
        "Y 轴缩放 · 乘数",
        Number(1., -1000., 1000.),
    ),
    (
        "scale_y_offset",
        "Y 轴缩放 · 偏移",
        Number(1., -1000., 1000.),
    ),
    ("camera_system", "相机系统", Menu(CAMERAS)),
    ("camera_x", "相机 X 轴旋转", Angle),
    ("camera_y", "相机 Y 轴旋转", Angle),
    ("camera_z", "相机 Z 轴旋转", Angle),
    ("camera_position", "相机位置", Point([128., 128.])),
    (
        "camera_z_position",
        "相机 Z 位置",
        Number(2., -1000., 1000.),
    ),
    ("camera_focal", "相机焦距", Number(70., 10., 1000.)),
    ("camera_order", "相机变换顺序", Menu(CAMERA_ORDERS)),
    ("upper_left", "左上角", Point([0., 0.])),
    ("upper_right", "右上角", Point([256., 0.])),
    ("lower_left", "左下角", Point([0., 256.])),
    ("lower_right", "右下角", Point([256., 256.])),
    ("auto_focal", "自动焦距", Toggle),
    ("corner_focal", "边角定位焦距", Number(70., 10., 1000.)),
    ("light_type", "灯光类型", Menu(LIGHTS)),
    ("light_intensity", "灯光强度", Number(1., 0., 50.)),
    ("light_color", "灯光颜色", Tint),
    ("light_position", "灯光位置", Point([128., 128.])),
    ("light_depth", "灯光深度", Number(1., -100., 100.)),
    ("ambient", "环境光", Number(0.25, 0., 2.)),
    ("diffuse", "漫反射", Number(0.75, 0., 2.)),
    ("specular", "镜面反射", Number(0., 0., 2.)),
    ("sharpness", "高光锐度", Number(10., 0., 100.)),
];
const GROUP: &str = "卡片动画";

pub(super) fn parameter_unit(key: &str) -> ParameterUnit {
    if key.starts_with("rotation_") && (key.ends_with("_multiplier") || key.ends_with("_offset"))
        || matches!(key, "camera_x" | "camera_y" | "camera_z")
    {
        ParameterUnit::Degrees
    } else {
        ParameterUnit::Unitless
    }
}

pub(super) fn define_properties(bag: &mut PropertyBag, kind: &EffectType) {
    for (key, label, control) in FIELDS {
        let (value, min, max, step) = match control {
            Number(value, min, max) => (
                PropertyValue::Float(value),
                Some(min),
                Some(max),
                Some(0.01),
            ),
            Count(value) => (PropertyValue::Int(value), Some(1.), Some(1000.), Some(1.)),
            Angle => (PropertyValue::Float(0.), None, None, Some(0.1)),
            Point(value) => (PropertyValue::Vec2(value.into()), None, None, None),
            Toggle => (PropertyValue::Bool(false), None, None, None),
            Tint => (
                PropertyValue::Color(Color { r: 1., g: 1., b: 1., a: 1. }),
                None,
                None,
                None,
            ),
            Source => (
                PropertyValue::VisualSource(VisualSourceReference::Unbound),
                None,
                None,
                None,
            ),
            Menu(options) => {
                define_builtin_enum_property(
                    bag,
                    kind,
                    key,
                    GROUP,
                    label,
                    options[0].0,
                    options
                        .iter()
                        .map(|&(option, name)| {
                            ParameterEnumOption::new(
                                option,
                                name,
                                format!("mondrian.effect.card_dance.{key}.{option}"),
                            )
                        })
                        .collect(),
                );
                continue;
            }
        };
        define_builtin_property(bag, kind, key, GROUP, label, value, min, max, step);
    }
}

const ORDERS: [CardOrder; 6] = [
    CardOrder::Abc,
    CardOrder::Acb,
    CardOrder::Bac,
    CardOrder::Bca,
    CardOrder::Cab,
    CardOrder::Cba,
];
const CHANNELS: [CardDriver; 11] = [
    CardDriver::None,
    CardDriver::Luminance1,
    CardDriver::Red1,
    CardDriver::Green1,
    CardDriver::Blue1,
    CardDriver::Alpha1,
    CardDriver::Luminance2,
    CardDriver::Red2,
    CardDriver::Green2,
    CardDriver::Blue2,
    CardDriver::Alpha2,
];

pub(super) fn graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let ids = FIELDS
        .into_iter()
        .map(|(key, _, control)| (key, (builtin_parameter_id(kind, key), control)))
        .collect::<BTreeMap<_, _>>();
    Arc::new(move |effect, context, graph| {
        let invalid = |key: &str| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason: format!("invalid card animation parameter: {key}"),
        };
        let read = |key: &str| effect.evaluate_parameter(&ids[key].0, context.time);
        let number = |key: &str| match read(key) {
            Some(PropertyValue::Float(value)) => Ok(value),
            _ => Err(invalid(key)),
        };
        let count = |key: &str| match read(key) {
            Some(PropertyValue::Int(value)) => u32::try_from(value).map_err(|_| invalid(key)),
            _ => Err(invalid(key)),
        };
        let point = |key: &str| match read(key) {
            Some(PropertyValue::Vec2(value)) => Ok(value.to_array()),
            _ => Err(invalid(key)),
        };
        let choose = |key: &str| {
            let (id, Menu(options)) = &ids[key] else {
                return Err(invalid(key));
            };
            let selected = effect.evaluate_enum_parameter(id, context.time);
            options
                .iter()
                .position(|o| Some(o.0) == selected.as_deref())
                .ok_or_else(|| invalid(key))
        };
        let order = choose("camera_order")?;
        let Some(PropertyValue::Bool(auto_focal)) = read("auto_focal") else {
            return Err(invalid("auto_focal"));
        };
        let Some(PropertyValue::Color(Color { r, g, b, a })) = read("light_color") else {
            return Err(invalid("light_color"));
        };
        let mut parameters = CardDanceParameters {
            rows: count("rows")?,
            columns: count("columns")?,
            square_cards: choose("grid_mode")? == 1,
            rotation_order: ORDERS[choose("rotation_order")?],
            transform_order: ORDERS[choose("transform_order")?],
            camera: CardCamera {
                projection: [
                    CardProjection::Perspective,
                    CardProjection::Orthographic,
                    CardProjection::CornerPin,
                ][choose("camera_system")?],
                rotation: [
                    number("camera_x")?,
                    number("camera_y")?,
                    number("camera_z")?,
                ],
                position: point("camera_position")?,
                distance: number("camera_z_position")?,
                focal_length: number("camera_focal")?,
                order: ORDERS[order % 6],
                translate_first: order >= 6,
                corners: [
                    point("upper_left")?,
                    point("upper_right")?,
                    point("lower_left")?,
                    point("lower_right")?,
                ],
                auto_focal,
                corner_focal: number("corner_focal")?,
            },
            lighting: CardLighting {
                kind: [CardLight::Parallel, CardLight::Point, CardLight::Unlit]
                    [choose("light_type")?],
                intensity: number("light_intensity")?,
                color: [r, g, b, a],
                position: point("light_position")?,
                depth: number("light_depth")?,
                ambient: number("ambient")?,
                diffuse: number("diffuse")?,
                specular: number("specular")?,
                sharpness: number("sharpness")?,
            },
            luminance: context.working_color_space.luminance_coefficients(),
            ..Default::default()
        };
        const AXIS_KEYS: [(&str, &str, &str); 8] = [
            (
                "position_x_driver",
                "position_x_multiplier",
                "position_x_offset",
            ),
            (
                "position_y_driver",
                "position_y_multiplier",
                "position_y_offset",
            ),
            (
                "position_z_driver",
                "position_z_multiplier",
                "position_z_offset",
            ),
            (
                "rotation_x_driver",
                "rotation_x_multiplier",
                "rotation_x_offset",
            ),
            (
                "rotation_y_driver",
                "rotation_y_multiplier",
                "rotation_y_offset",
            ),
            (
                "rotation_z_driver",
                "rotation_z_multiplier",
                "rotation_z_offset",
            ),
            ("scale_x_driver", "scale_x_multiplier", "scale_x_offset"),
            ("scale_y_driver", "scale_y_multiplier", "scale_y_offset"),
        ];
        for (axis, (source, gain, offset)) in parameters.axes.iter_mut().zip(AXIS_KEYS) {
            axis.driver = CHANNELS[choose(source)?];
            axis.multiplier = number(gain)?;
            axis.offset = number(offset)?;
        }
        let grade = CardDanceGrade::new(parameters).map_err(|e| invalid(&e.to_string()))?;
        let op = crate::MultiSourceEffect::CardDance(Arc::new(grade));
        let sources = super::visual_source_ports(
            graph,
            effect,
            &op,
            CardDanceSource::ALL.map(|role| &ids[role.key()].0),
        )?;
        graph.append_multi_source(op, sources);
        Ok(())
    })
}
