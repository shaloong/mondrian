//! Authoring and graph lowering for mask-based hatching.

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectGraphBuildError, EffectGraphBuilder,
};
use crate::{
    mask::MaskShape,
    mask_path_stroke::{
        EdgeCap, EdgeJoin, FillArea, MaskPathStrokeControls, ScribbleHatch, Wiggle,
        SCRIBBLE_MIN_SIZE,
    },
    EffectRenderOp, EffectType, MaskPathStrokeGeometry, StrokeGrade, StrokePaintStyle,
};
use mondrian_core::{
    automation::{ParameterEnumOption, PropertyBag, PropertyValue},
    Color,
};
use std::sync::Arc;

const GROUP: &str = "涂写";
#[derive(Clone, Copy)]
enum Animation {
    Static,
    Jumpy,
    Smooth,
}

const FILL_TYPE: &[(&str, &str, FillArea)] = &[
    ("interior", "内部", FillArea::Interior),
    ("centered", "居中边缘", FillArea::Centered),
    ("inside", "内侧边缘", FillArea::Inside),
    ("outside", "外侧边缘", FillArea::Outside),
    ("left", "左侧边缘", FillArea::Left),
    ("right", "右侧边缘", FillArea::Right),
];
const END_CAP: &[(&str, &str, EdgeCap)] = &[
    ("round", "圆形", EdgeCap::Round),
    ("butt", "平切", EdgeCap::Butt),
    ("projecting", "伸出", EdgeCap::Projecting),
];
const JOIN: &[(&str, &str, EdgeJoin)] = &[
    ("round", "圆角", EdgeJoin::Round),
    ("bevel", "斜角", EdgeJoin::Bevel),
    ("miter", "尖角", EdgeJoin::Miter),
];
const TRIM_TARGET: &[(&str, &str, bool)] =
    &[("result", "绘制结果", false), ("path", "蒙版路径", true)];
const WIGGLE_TYPE: &[(&str, &str, Animation)] = &[
    ("smooth", "平滑", Animation::Smooth),
    ("jumpy", "跳变", Animation::Jumpy),
    ("static", "静止", Animation::Static),
];

fn menu<T>(properties: &mut PropertyBag, key: &str, label: &str, choices: &[(&str, &str, T)]) {
    define_builtin_enum_property(
        properties,
        &EffectType::Scribble,
        key,
        GROUP,
        label,
        choices[0].0,
        choices
            .iter()
            .map(|(option, name, _)| {
                ParameterEnumOption::new(
                    *option,
                    *name,
                    format!("mondrian.effect.scribble.{key}.{option}"),
                )
            })
            .collect(),
    );
}

fn choice<T: Copy>(choices: &[(&str, &str, T)], key: &str) -> Option<T> {
    choices.iter().find_map(|&(k, _, value)| (k == key).then_some(value))
}

const HATCH: ScribbleHatch = ScribbleHatch {
    fill: FillArea::Interior,
    edge_width: 20.,
    cap: EdgeCap::Round,
    join: EdgeJoin::Round,
    miter_limit: 4.,
    trim_path: false,
    wiggle: Wiggle::STILL,
    operations: Vec::new(),
    angle: 60.0,
    spacing: 5.0,
    spacing_variation: 1.0,
    curvature: 0.049_987_793,
    curvature_variation: 0.009_994_507,
    overlap: 0.0,
    overlap_variation: 5.0,
    seed: 1,
};

pub(super) fn define_properties(properties: &mut PropertyBag) {
    let kind = EffectType::Scribble;
    let mut scalar = |key, label, value, range: Option<(f64, f64, f64)>| {
        let (min, max, step) =
            range.map_or((None, None, None), |(a, b, s)| (Some(a), Some(b), Some(s)));
        define_builtin_property(properties, &kind, key, GROUP, label, value, min, max, step);
    };
    scalar("path", "蒙版路径", PropertyValue::MaskReference(None), None);
    scalar("all_masks", "所有蒙版", PropertyValue::Bool(false), None);
    scalar(
        "combine_masks",
        "按蒙版模式合并",
        PropertyValue::Bool(false),
        None,
    );
    scalar(
        "sequential_fill",
        "顺序填充路径",
        PropertyValue::Bool(true),
        None,
    );
    scalar(
        "color",
        "颜色",
        PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
        None,
    );
    scalar("angle", "角度", PropertyValue::Float(HATCH.angle), None);
    for (key, label, default, min, max, step) in [
        ("opacity", "不透明度", 1.0, 0.0, 1.0, 0.01),
        ("edge_width", "边缘宽度", HATCH.edge_width, 1., 1000., 0.1),
        ("miter_limit", "尖角限制", HATCH.miter_limit, 1., 500., 0.1),
        ("wiggles_per_second", "每秒摆动次数", 10., 0., 30., 0.1),
        (
            "width",
            "描边宽度",
            2.0,
            f64::from(SCRIBBLE_MIN_SIZE),
            50.0,
            0.1,
        ),
        (
            "spacing",
            "间距",
            HATCH.spacing,
            f64::from(SCRIBBLE_MIN_SIZE),
            200.0,
            0.1,
        ),
        (
            "spacing_variation",
            "间距变化",
            HATCH.spacing_variation,
            0.0,
            200.0,
            0.1,
        ),
        (
            "path_overlap",
            "路径重叠",
            HATCH.overlap,
            -1000.,
            1000.,
            0.1,
        ),
        (
            "path_overlap_variation",
            "路径重叠变化",
            HATCH.overlap_variation,
            0.,
            1000.,
            0.1,
        ),
        ("curvature", "曲度", HATCH.curvature, 0.0, 1.0, 0.01),
        (
            "curvature_variation",
            "曲度变化",
            HATCH.curvature_variation,
            0.0,
            1.0,
            0.01,
        ),
        ("start", "起点", 0.0, 0.0, 100.0, 1.0),
        ("end", "终点", 100.0, 0.0, 100.0, 1.0),
    ] {
        scalar(
            key,
            label,
            PropertyValue::Float(default),
            Some((min, max, step)),
        );
    }
    scalar(
        "seed",
        "随机种子",
        PropertyValue::Int(i64::from(HATCH.seed)),
        Some((1.0, 1000.0, 1.0)),
    );
    menu(properties, "fill_type", "填充类型", FILL_TYPE);
    menu(properties, "end_cap", "末端端点", END_CAP);
    menu(properties, "join", "连接", JOIN);
    menu(properties, "trim_target", "起点与终点应用于", TRIM_TARGET);
    menu(properties, "wiggle_type", "摆动类型", WIGGLE_TYPE);
    define_builtin_enum_property(
        properties,
        &kind,
        "paint_style",
        GROUP,
        "合成",
        "on_transparent",
        [
            (StrokePaintStyle::OnOriginal, "绘制于原图"),
            (StrokePaintStyle::OnTransparent, "绘制于透明背景"),
            (StrokePaintStyle::RevealOriginal, "显示描画区域的原图"),
        ]
        .into_iter()
        .map(|(style, name)| {
            let key = style.key();
            ParameterEnumOption::new(
                key,
                name,
                format!("mondrian.effect.scribble.paint_style.{key}"),
            )
        })
        .collect(),
    );
}

pub(super) fn graph_builder() -> EffectGraphBuilder {
    let [fill_type, edge_width, end_cap, join, miter_limit, trim_target, combine_masks, wiggle_type, wiggles_per_second] =
        [
            "fill_type",
            "edge_width",
            "end_cap",
            "join",
            "miter_limit",
            "trim_target",
            "combine_masks",
            "wiggle_type",
            "wiggles_per_second",
        ]
        .map(|key| builtin_parameter_id(&EffectType::Scribble, key));
    let [path, all_masks, sequential_fill, style, color, opacity, width, angle, spacing, spacing_variation, curvature, curvature_variation, overlap, overlap_variation, seed, start, end] =
        [
            "path",
            "all_masks",
            "sequential_fill",
            "paint_style",
            "color",
            "opacity",
            "width",
            "angle",
            "spacing",
            "spacing_variation",
            "curvature",
            "curvature_variation",
            "path_overlap",
            "path_overlap_variation",
            "seed",
            "start",
            "end",
        ]
        .map(|key| builtin_parameter_id(&EffectType::Scribble, key));
    Arc::new(move |effect, context, graph| {
        let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        };
        let (Some(PropertyValue::Bool(all_masks)), Some(PropertyValue::Bool(sequential))) = (
            effect.evaluate_parameter(&all_masks, context.time),
            effect.evaluate_parameter(&sequential_fill, context.time),
        ) else {
            return Err(invalid(
                "Scribble mask controls must be a pair of booleans".into(),
            ));
        };
        let masks = if all_masks {
            let masks = graph
                .resolve_all_enabled_effect_masks()
                .map_err(|error| invalid(error.to_string()))?;
            if masks.is_empty() {
                return Err(invalid(
                    "All Masks requires at least one enabled clip mask".into(),
                ));
            }
            masks
        } else {
            let Some(path) = effect
                .evaluate_mask_reference_parameter(&path)
                .ok_or_else(|| invalid("Scribble requires a static Clip mask reference".into()))?
            else {
                return Ok(());
            };
            vec![graph.resolve_effect_mask(path).map_err(|error| invalid(error.to_string()))?]
        };
        crate::mask_path_stroke::admit_shapes(masks.iter().map(|mask| &mask.shape))
            .map_err(|error| invalid(error.to_string()))?;
        let read_menu = |id| {
            effect
                .evaluate_enum_parameter(id, context.time)
                .ok_or_else(|| invalid(format!("Scribble requires a menu selection for {id}")))
        };
        let fill = choice(FILL_TYPE, &read_menu(&fill_type)?)
            .ok_or_else(|| invalid("invalid Scribble fill type".into()))?;
        if fill != FillArea::Centered
            && masks
                .iter()
                .any(|mask| matches!(mask.shape, MaskShape::Path { closed: false, .. }))
        {
            return Err(invalid(
                "Scribble requires a closed mask except for centered edges".into(),
            ));
        }
        let style = effect
            .evaluate_enum_parameter(&style, context.time)
            .and_then(|key| StrokePaintStyle::from_key(&key))
            .ok_or_else(|| invalid("invalid Scribble composition mode".into()))?;
        let Some(PropertyValue::Color(ink)) = effect.evaluate_parameter(&color, context.time)
        else {
            return Err(invalid("Scribble ink must be a color".into()));
        };
        if !(0.0..=1.0).contains(&ink.a) {
            return Err(invalid("Scribble ink alpha must be in 0..=1".into()));
        }
        let float = |id| match effect.evaluate_parameter(id, context.time) {
            Some(PropertyValue::Float(value)) if value.is_finite() => Ok(value),
            _ => Err(invalid(format!(
                "Scribble requires a finite scalar for {id}"
            ))),
        };
        let grade = StrokeGrade::new(
            style,
            [0.0; 3],
            float(&width)?,
            crate::STROKE_MAX_BRUSH_HARDNESS,
            ink.a * float(&opacity)?,
        )
        .and_then(|grade| grade.with_finite_ink([ink.r, ink.g, ink.b]))
        .map_err(|error| invalid(error.to_string()))?;
        let seed = match effect.evaluate_parameter(&seed, context.time) {
            Some(PropertyValue::Int(seed @ 1..=1000)) => seed as u32,
            _ => return Err(invalid("invalid Scribble seed".into())),
        };
        let Some(PropertyValue::Bool(combine)) =
            effect.evaluate_parameter(&combine_masks, context.time)
        else {
            return Err(invalid(
                "Scribble mask combination must be a boolean".into(),
            ));
        };
        let animation = choice(WIGGLE_TYPE, &read_menu(&wiggle_type)?)
            .ok_or_else(|| invalid("invalid Scribble wiggle type".into()))?;
        let rate = float(&wiggles_per_second)?;
        let spacing_variation = float(&spacing_variation)?;
        let curvature_variation = float(&curvature_variation)?;
        let overlap_variation = float(&overlap_variation)?;
        let wiggle = if matches!(animation, Animation::Static)
            || rate == 0.
            || [spacing_variation, curvature_variation, overlap_variation] == [0.; 3]
        {
            Wiggle::STILL
        } else {
            Wiggle::at(context.time, rate, matches!(animation, Animation::Smooth))
        };
        let trim_path = fill != FillArea::Interior
            && choice(TRIM_TARGET, &read_menu(&trim_target)?)
                .ok_or_else(|| invalid("invalid Scribble trim target".into()))?;
        let operations = if all_masks && combine && masks.len() > 1 {
            masks.iter().map(|mask| mask.mask_op).collect()
        } else {
            Vec::new()
        };
        let sequential = masks.len() == 1 || sequential || !operations.is_empty();
        let hatch = ScribbleHatch {
            fill,
            edge_width: float(&edge_width)?,
            cap: choice(END_CAP, &read_menu(&end_cap)?)
                .ok_or_else(|| invalid("invalid Scribble cap".into()))?,
            join: choice(JOIN, &read_menu(&join)?)
                .ok_or_else(|| invalid("invalid Scribble join".into()))?,
            miter_limit: float(&miter_limit)?,
            trim_path,
            wiggle,
            operations,
            angle: float(&angle)?,
            spacing: float(&spacing)?,
            spacing_variation,
            curvature: float(&curvature)?,
            curvature_variation,
            overlap: float(&overlap)?,
            overlap_variation,
            seed,
        };
        let controls = MaskPathStrokeControls::new(sequential, float(&start)?, float(&end)?, 0.0)
            .map_err(|error| invalid(error.to_string()))?;
        let shapes = masks.into_iter().map(|mask| mask.shape.clone()).collect();
        let geometry = MaskPathStrokeGeometry::scribble(shapes, grade, controls, hatch);
        if !geometry.is_identity() {
            graph.append_unary(EffectRenderOp::MaskPathStroke { geometry: Arc::new(geometry) });
        }
        Ok(())
    })
}
