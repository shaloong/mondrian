//! Fracture authoring and fixed-clock release samples.
use super::{
    surface_scene::{self, Control::*, Field, Frame, MenuOptions},
    EffectGraphBuildError, PreparedEffectEvaluator,
};
use crate::{
    shatter::{
        Force, Impact, Partition, Pattern, RenderMode, ShatterGrade, ShatterSettings,
        ShatterSource, Surface, Tumble, MAX_EVENTS,
    },
    EffectNode, EffectType,
};
use mondrian_core::{
    automation::{
        AutomationQueryTime, ParameterUnit, PreparedPropertyQuery, PropertyBag, PropertyValue,
    },
    TimeScale, TimelineTime,
};
use std::sync::Arc;

mod history;

const RENDER: MenuOptions = &[
    ("all", "全部"),
    ("fixed", "固定块"),
    ("detached", "脱落碎片"),
];
const PATTERN: MenuOptions = &[
    ("bricks", "错缝砖墙"),
    ("squares", "正方形"),
    ("custom", "自定义碎片图"),
    ("tall_bricks", "竖砖"),
    ("slabs", "横板"),
    ("columns", "竖板"),
    ("diamond", "菱形"),
    ("slash", "斜切"),
    ("backslash", "反向斜切"),
    ("alternating", "交错三角"),
    ("windmill", "四分三角"),
    ("spokes", "放射"),
    ("split", "偏心三角"),
    ("planks", "木板"),
    ("masonry", "石砌"),
    ("random_diagonal", "随机斜切"),
    ("fracture", "不规则断裂"),
    ("chevron", "人字纹"),
    ("trapezoids", "梯形"),
    ("weave", "编织"),
    ("skewed", "斜格"),
    ("lozenges", "长菱形"),
];
const TUMBLE: MenuOptions = &[
    ("random", "随机"),
    ("x", "X 轴"),
    ("y", "Y 轴"),
    ("z", "Z 轴"),
    ("xy", "XY 平面"),
    ("xz", "XZ 平面"),
    ("yz", "YZ 平面"),
    ("tangential", "沿冲击切线"),
];
const FACES: MenuOptions = &[
    ("original", "原图"),
    ("layer", "图层"),
    ("solid", "纯色"),
    ("tinted_original", "原图着色"),
    ("tinted_layer", "图层着色"),
    ("hidden", "隐藏"),
];
const SIDE: MenuOptions = &[
    ("solid", "纯色"),
    ("layer", "图层"),
    ("original", "原图"),
    ("tinted_original", "原图着色"),
    ("tinted_layer", "图层着色"),
    ("hidden", "隐藏"),
];
const FIELDS: [Field; 35] = [
    ("render", "渲染", Menu(RENDER)),
    ("pattern", "图案", Menu(PATTERN)),
    ("custom_map", "自定义碎片图", Source),
    ("fixed_white", "固定白色块", Toggle),
    ("repeats", "重复", Count(10, 200.)),
    ("orientation", "方向", Angle(0.)),
    ("origin", "源点", Point([128.; 2])),
    ("extrusion", "凸出深度", Number(0.2, 0., 10.)),
    ("force_1_position", "作用力 1 · 位置", Point([128., 128.])),
    (
        "force_1_depth",
        "作用力 1 · 深度",
        Number(0.09999, -10., 10.),
    ),
    ("force_1_radius", "作用力 1 · 半径", Number(0.4, 0., 5.)),
    ("force_1_strength", "作用力 1 · 强度", Number(5., -50., 50.)),
    ("force_2_position", "作用力 2 · 位置", Point([192., 128.])),
    (
        "force_2_depth",
        "作用力 2 · 深度",
        Number(0.09999, -10., 10.),
    ),
    ("force_2_radius", "作用力 2 · 半径", Number(0., 0., 5.)),
    ("force_2_strength", "作用力 2 · 强度", Number(5., -50., 50.)),
    ("threshold", "碎片阈值", Number(0., 0., 100.)),
    ("gradient_layer", "渐变图层", Source),
    ("invert_gradient", "反转渐变", Toggle),
    ("rotation_speed", "旋转速度", Number(0.2, 0., 1.)),
    ("tumble", "倾覆轴", Menu(TUMBLE)),
    ("randomness", "随机性", Number(0.09999, 0., 1.)),
    ("viscosity", "黏度", Number(0.09999, 0., 1.)),
    ("mass_variance", "质量差异", Number(30., 0., 100.)),
    ("gravity", "重力", Number(3., 0., 100.)),
    ("gravity_direction", "重力方向", Angle(180.)),
    ("gravity_inclination", "重力倾角", Number(0., -90., 90.)),
    ("color", "颜色", Tint),
    ("opacity", "不透明度", Number(1., 0., 1.)),
    ("front_mode", "正面模式", Menu(FACES)),
    ("front_layer", "正面图层", Source),
    ("side_mode", "侧面模式", Menu(SIDE)),
    ("side_layer", "侧面图层", Source),
    ("back_mode", "背面模式", Menu(FACES)),
    ("back_layer", "背面图层", Source),
];

pub(super) fn define_properties(bag: &mut PropertyBag, kind: &EffectType) {
    surface_scene::define_properties(bag, kind, "碎片", &FIELDS);
}
pub(super) fn parameter_unit(key: &str) -> ParameterUnit {
    match key {
        "orientation"
        | "gravity_direction"
        | "gravity_inclination"
        | "camera_x"
        | "camera_y"
        | "camera_z" => ParameterUnit::Degrees,
        "opacity" | "randomness" | "viscosity" | "rotation_speed" => ParameterUnit::Normalized,
        "threshold" | "mass_variance" => ParameterUnit::Percent,
        _ => ParameterUnit::Unitless,
    }
}

fn partition(frame: &Frame<'_>) -> Result<Partition, EffectGraphBuildError> {
    Partition::new(
        Pattern::ALL[frame.choose("pattern")?],
        frame.count("repeats")?,
        frame.number("orientation")?,
        frame.point("origin")?,
    )
    .map_err(|e| frame.invalid(&e.to_string()))
}

fn material(frame: &Frame<'_>, key: &str) -> Result<Surface, EffectGraphBuildError> {
    let (_, Menu(options)) = frame.ids[key] else {
        return Err(frame.invalid(key));
    };
    Ok(match options[frame.choose(key)?].0 {
        "original" => Surface::Original,
        "layer" => Surface::Layer,
        "solid" => Surface::Solid,
        "tinted_original" => Surface::TintedOriginal,
        "tinted_layer" => Surface::TintedLayer,
        "hidden" => Surface::Hidden,
        _ => return Err(frame.invalid(key)),
    })
}
fn settings(
    frame: &Frame<'_>,
    luminance: [f32; 3],
) -> Result<ShatterSettings, EffectGraphBuildError> {
    let (camera, lighting) = frame.scene()?;
    Ok(ShatterSettings {
        render: [RenderMode::All, RenderMode::Fixed, RenderMode::Detached]
            [frame.choose("render")?],
        fixed_white: frame.toggle("fixed_white")?,
        extrusion: frame.number("extrusion")?,
        rotation_speed: frame.number("rotation_speed")?,
        tumble: [
            Tumble::Random,
            Tumble::X,
            Tumble::Y,
            Tumble::Z,
            Tumble::Xy,
            Tumble::Xz,
            Tumble::Yz,
            Tumble::Tangential,
        ][frame.choose("tumble")?],
        jitter: frame.number("randomness")?,
        viscosity: frame.number("viscosity")?,
        mass_variance: frame.number("mass_variance")?,
        gravity: frame.number("gravity")?,
        direction: frame.number("gravity_direction")?,
        inclination: frame.number("gravity_inclination")?,
        tint: frame.color("color")?,
        opacity: frame.number("opacity")?,
        surfaces: [
            material(frame, "front_mode")?,
            material(frame, "side_mode")?,
            material(frame, "back_mode")?,
        ],
        camera,
        lighting,
        luminance,
    })
}

const KEYS: [&str; 10] = [
    "force_1_position",
    "force_1_depth",
    "force_1_radius",
    "force_1_strength",
    "force_2_position",
    "force_2_depth",
    "force_2_radius",
    "force_2_strength",
    "threshold",
    "invert_gradient",
];
fn sample_impact(
    frame: &Frame<'_>,
    queries: &[PreparedPropertyQuery],
    t: f64,
    age: f64,
) -> Result<Impact, EffectGraphBuildError> {
    let at = AutomationQueryTime::new(t).map_err(|_| frame.invalid("impact time"))?;
    let value = |i: usize| queries[i].evaluate(at).map_err(|_| frame.invalid(KEYS[i]));
    let number = |i: usize| value(i)?.as_f32().ok_or_else(|| frame.invalid(KEYS[i]));
    let force = |i: usize| -> Result<Force, EffectGraphBuildError> {
        let PropertyValue::Vec2(position) = value(i)? else {
            return Err(frame.invalid(KEYS[i]));
        };
        Ok(Force {
            center: position.to_array(),
            depth: number(i + 1)?,
            radius: number(i + 2)?,
            strength: number(i + 3)?,
        })
    };
    let PropertyValue::Bool(inverted) = value(9)? else {
        return Err(frame.invalid(KEYS[9]));
    };
    let event = Impact {
        age,
        forces: [force(0)?, force(4)?],
        threshold: number(8)?,
        inverted,
    };
    Ok(event)
}

/// One tick means 1/60 of an author second, regardless of output rate.
/// Retained key instants additionally preserve contacts shorter than a tick.
fn control_history(
    frame: &Frame<'_>,
    queries: &[PreparedPropertyQuery],
    origin: TimelineTime,
) -> Result<Vec<Impact>, EffectGraphBuildError> {
    const HZ: u32 = 60;
    let clock = crate::simulation_clock::SimulationClock::new(origin, frame.time, HZ)
        .map_err(|_| frame.invalid("impact time"))?;
    let start = origin.to_f64();
    let now = frame.time.to_f64().max(start);
    let budget = || frame.invalid("impact history exceeds replay budget");
    let mut times = vec![start];
    let mut ticks = Vec::<(i64, i64)>::new();
    for query in queries {
        let keys = query.key_times();
        let lo = keys.partition_point(|t| *t <= start);
        let hi = keys.partition_point(|t| *t <= now);
        if times.len() + (hi - lo) > MAX_EVENTS * KEYS.len() {
            return Err(budget());
        }
        times.extend_from_slice(&keys[lo..hi]);
        if keys.len() >= 2 {
            let left = start.max(keys[0]);
            let right = now.min(keys[keys.len() - 1]);
            if left < right {
                ticks.push((
                    ((left - start) * f64::from(HZ)).ceil() as i64,
                    if right == now {
                        clock.tick()
                    } else {
                        (((right - start) * f64::from(HZ)).floor() as i64).min(clock.tick())
                    },
                ));
            }
        }
    }
    ticks.sort_unstable();
    let mut next = 1;
    for (a, b) in ticks {
        let from = a.max(next);
        if from > b {
            continue;
        }
        if b - from > MAX_EVENTS as i64 {
            return Err(budget());
        }
        for tick in from..=b {
            times.push(clock.at(tick).map_err(|_| frame.invalid("impact time"))?.to_f64());
        }
        next = b.saturating_add(1);
    }
    times.sort_unstable_by(f64::total_cmp);
    times.dedup();
    if times.len() > MAX_EVENTS {
        return Err(budget());
    }
    let mut impacts = Vec::<Impact>::with_capacity(times.len());
    for t in times {
        let event = sample_impact(frame, queries, t, now - t)?;
        if impacts.last().is_none_or(|old| Impact { age: event.age, ..*old } != event) {
            impacts.push(event);
        }
    }
    Ok(impacts)
}

pub(super) fn prepare(
    effect: &EffectNode,
) -> Result<PreparedEffectEvaluator, EffectGraphBuildError> {
    let ids = surface_scene::schema(&EffectType::Shatter, &FIELDS);
    let initial = Frame { ids: &ids, effect, time: TimelineTime::ZERO };
    let query = |key: &str| {
        let id = &ids[key].0;
        let prop = effect
            .properties
            .iter()
            .map(|(_, p)| p)
            .find(|p| p.descriptor.parameter_id() == id)
            .ok_or_else(|| initial.invalid(key))?;
        PreparedPropertyQuery::prepare(prop, TimeScale::ONE).map_err(|_| initial.invalid(key))
    };
    let animated = ["pattern", "repeats", "orientation", "origin"]
        .into_iter()
        .map(|key| query(key).map(|q| !q.key_times().is_empty()))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .any(|v| v);
    let static_grid = if animated {
        None
    } else {
        Some(partition(&initial)?)
    };
    let queries = KEYS.into_iter().map(query).collect::<Result<Vec<_>, _>>()?;
    let bytes = queries
        .iter()
        .map(PreparedPropertyQuery::retained_bytes_estimate)
        .sum::<usize>()
        .saturating_add(static_grid.as_ref().map_or(0, Partition::retained_bytes));
    Ok(
        PreparedEffectEvaluator::new(Arc::new(move |effect, context, graph| {
            let frame = Frame { ids: &ids, effect, time: context.time };
            let origin =
                context.frame_context.map_or(TimelineTime::ZERO, |f| f.available_range().start);
            let grid = match &static_grid {
                Some(grid) => grid.clone(),
                None => partition(&frame)?,
            };
            let p = settings(&frame, context.working_color_space.luminance_coefficients())?;
            let events = control_history(&frame, &queries, origin)?;
            let grade =
                ShatterGrade::new(grid, p, &events).map_err(|e| frame.invalid(&e.to_string()))?;
            let mut op = crate::MultiSourceEffect::Shatter(Arc::new(grade));
            let ports = super::visual_source_ports(
                graph,
                effect,
                &op,
                ShatterSource::ALL.map(|s| &ids[s.key()].0),
            )?;
            for (i, port) in op.ports().enumerate() {
                if matches!(
                    port,
                    crate::multi_source::MultiSourcePort::RequiredVisual(..)
                ) && ports[i].is_none()
                {
                    return Err(frame.invalid(ShatterSource::ALL[i].key()));
                }
            }
            if let Some(context) = context.frame_context
                && let crate::MultiSourceEffect::Shatter(grade) = &mut op
                && (grade.custom() || ports[1].is_some())
            {
                let replay =
                    history::prepare_replay(&frame, &queries, context, grade, ports[1].is_some())?;
                Arc::make_mut(grade).fracture =
                    crate::shatter::history::FractureHistory::Pending(Arc::new(replay));
            }
            graph.append_multi_source(op, ports);
            Ok(())
        }))
        .with_retained_resource_bytes(bytes),
    )
}

#[cfg(test)]
mod tests;
