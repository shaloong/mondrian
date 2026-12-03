use super::{
    define_builtin_enum_property, define_builtin_property, EffectGraphBuildError,
    EffectGraphBuilder,
};
use crate::paint::{PaintFrame, PaintOptions, PaintStrokes};
use crate::{EffectRenderOp, EffectType};
use glam::Vec2;
use mondrian_core::{
    automation::{ParameterEnumOption, ParameterUnit, PropertyBag, PropertyValue},
    Color,
};
use std::sync::Arc;

const BRUSH: &str = "绘画笔刷";
const STROKE: &str = "绘画笔触";

const TOOLS: [(&str, &str); 4] = [
    ("brush", "画笔"),
    ("clone", "克隆"),
    ("eraser", "橡皮"),
    ("smudge", "涂抹"),
];
const DURATIONS: [(&str, &str); 3] = [
    ("single_frame", "单帧"),
    ("clip_end", "持续到片段末"),
    ("custom", "自定义"),
];
const BLENDS: [(&str, &str); 4] = [
    ("normal", "正常"),
    ("add", "相加"),
    ("multiply", "正片叠底"),
    ("screen", "滤色"),
];

pub(super) fn define_properties(bag: &mut PropertyBag, kind: &EffectType) {
    let defaults = PaintOptions::default();
    let [r, g, b, a] = defaults.color;
    let color = Color { r, g, b, a };
    for (key, group, label, default, choices) in [
        ("tool", BRUSH, "工具", "brush", TOOLS.as_slice()),
        (
            "duration",
            STROKE,
            "持续时间",
            "single_frame",
            DURATIONS.as_slice(),
        ),
        ("blend", STROKE, "混合模式", "normal", BLENDS.as_slice()),
    ] {
        let options = choices
            .iter()
            .map(|&(option, text)| {
                ParameterEnumOption::new(
                    option,
                    text,
                    format!("mondrian.effect.paint.{key}.{option}"),
                )
            })
            .collect();
        define_builtin_enum_property(bag, kind, key, group, label, default, options);
    }
    for (key, name, default, min, max) in [
        ("diameter", "画笔大小", defaults.diameter, 1.0, 500.0),
        ("hardness", "硬度", defaults.hardness, 0.0, 100.0),
        ("opacity", "不透明度", defaults.opacity, 0.0, 100.0),
        ("flow", "流量", defaults.flow, 0.0, 100.0),
        ("spacing", "间距", defaults.spacing, 1.0, 200.0),
        ("smoothing", "平滑", defaults.smoothing, 0.0, 100.0),
    ] {
        define_builtin_property(
            bag,
            kind,
            key,
            BRUSH,
            name,
            PropertyValue::Float(default),
            Some(min),
            Some(max),
            Some(0.1),
        );
    }
    define_builtin_property(
        bag,
        kind,
        "color",
        BRUSH,
        "颜色",
        PropertyValue::Color(color),
        None,
        None,
        None,
    );
    define_builtin_property(
        bag,
        kind,
        "clone_offset",
        STROKE,
        "克隆源偏移",
        PropertyValue::Vec2(Vec2::ZERO),
        None,
        None,
        None,
    );
}

pub(super) fn parameter_unit(key: &str) -> ParameterUnit {
    match key {
        "diameter" | "clone_offset" => ParameterUnit::Pixels,
        "hardness" | "opacity" | "flow" | "spacing" | "smoothing" => ParameterUnit::Percent,
        _ => ParameterUnit::Unitless,
    }
}

pub(super) fn graph_builder() -> EffectGraphBuilder {
    Arc::new(|effect, context, graph| {
        let stored = PaintStrokes::from_params(&effect.params).map_err(|error| {
            EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: format!("invalid paint stroke state: {error}"),
            }
        })?;
        let time = context.time;
        let grade = PaintFrame::at(&stored, time);
        if !grade.is_identity() {
            graph.append_unary(EffectRenderOp::Paint { grade: Arc::new(grade) });
        }
        Ok(())
    })
}
