//! One schema owns all parameter IDs, option keys and persistence defaults.
use super::{
    surface_scene::{self, Control::*, Field, Frame, MenuOptions, ORDERS},
    EffectGraphBuilder,
};
use crate::{
    card_field::{CardDriver, CardFieldGrade, CardFieldParameters, CardFieldSource},
    EffectType,
};
use mondrian_core::automation::{ParameterUnit, PropertyBag};
use std::sync::Arc;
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

const FIELDS: [Field; 32] = [
    ("grid_mode", "网格布局", Menu(GRIDS)),
    ("rows", "行数", Count(9, 1000.)),
    ("columns", "列数", Count(12, 1000.)),
    (CardFieldSource::Back.key(), "背面图层", Source),
    (CardFieldSource::Gradient1.key(), "渐变图层 1", Source),
    (CardFieldSource::Gradient2.key(), "渐变图层 2", Source),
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
    surface_scene::define_properties(bag, kind, GROUP, &FIELDS);
}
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
    let ids = surface_scene::schema(kind, &FIELDS);
    Arc::new(move |effect, context, graph| {
        let frame = Frame { effect, ids: &ids, time: context.time };
        let (camera, lighting) = frame.scene()?;
        let mut parameters = CardFieldParameters {
            rows: frame.count("rows")?,
            columns: frame.count("columns")?,
            square_cards: frame.choose("grid_mode")? == 1,
            rotation_order: ORDERS[frame.choose("rotation_order")?],
            transform_order: ORDERS[frame.choose("transform_order")?],
            camera,
            lighting,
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
            axis.driver = CHANNELS[frame.choose(source)?];
            axis.multiplier = frame.number(gain)?;
            axis.offset = frame.number(offset)?;
        }
        let grade = CardFieldGrade::new(parameters).map_err(|e| frame.invalid(&e.to_string()))?;
        let op = crate::MultiSourceEffect::CardField(Arc::new(grade));
        let sources = super::visual_source_ports(
            graph,
            effect,
            &op,
            CardFieldSource::ALL.map(|role| &ids[role.key()].0),
        )?;
        graph.append_multi_source(op, sources);
        Ok(())
    })
}
