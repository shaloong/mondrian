//! Exact Clip-time brush impressions for the built-in Write-on effect.

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectGraphBuildError, PreparedEffectEvaluator,
};
use crate::particle_system::{BrushImpression, Particle, ParticleBlend};
use crate::{EffectNode, EffectRenderOp, EffectType};
use glam::Vec2;
use mondrian_core::{
    automation::{
        AutomationQueryError, AutomationQueryTime, ParameterEnumOption, PreparedPropertyQuery,
        PropertyBag, PropertyValue,
    },
    Color, FrameRounding, Rational, TimeScale, TimelineTime, TimelineTimeError,
};
use std::sync::{Arc, Mutex};

const GROUP: &str = "书写";
// The minimum spacing lies in [2^-10, 2^-9). Including all 23 f32
// fraction bits therefore represents every legal spacing exactly. Any
// coarser clock accumulates phase error at each birth, even at constant speed.
const TICKS_PER_SECOND: i64 = 1 << 33;
const MIN_SPACING: f32 = 66.0 / 65_536.0;
const DEFAULT_SPACING: f32 = 655.0 / 65_536.0;
const MAX_DURATION: f32 = 3000.0;
const MAX_HARDNESS: f32 = 62_259.0 / 65_536.0;
const MAX_VISIBLE_MARKS: usize = 262_144;
const MAX_ANIMATED_BIRTHS: usize = 4_194_304;

pub(super) fn define_properties(properties: &mut PropertyBag) {
    let kind = EffectType::WriteOn;
    for (key, label, value, range) in [
        (
            "position",
            "画笔位置",
            PropertyValue::Vec2(Vec2::splat(128.0)),
            None,
        ),
        (
            "color",
            "颜色",
            PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
            None,
        ),
        (
            "size",
            "画笔大小",
            PropertyValue::Float(2.0),
            Some((0.0, 200.0, 0.1)),
        ),
        (
            "hardness",
            "画笔硬度",
            PropertyValue::Float(0.75),
            Some((0.0, f64::from(MAX_HARDNESS), 0.01)),
        ),
        (
            "opacity",
            "画笔不透明度",
            PropertyValue::Float(1.0),
            Some((0.0, 1.0, 0.01)),
        ),
        (
            "duration",
            "描边长度",
            PropertyValue::Float(0.0),
            Some((0.0, f64::from(MAX_DURATION), 0.01)),
        ),
        (
            "spacing",
            "画笔间距",
            PropertyValue::Float(DEFAULT_SPACING),
            Some((f64::from(MIN_SPACING), f64::from(MAX_DURATION), 0.001)),
        ),
    ] {
        let (min, max, step) = range.map_or((None, None, None), |(min, max, step)| {
            (Some(min), Some(max), Some(step))
        });
        define_builtin_property(properties, &kind, key, GROUP, label, value, min, max, step);
    }
    for (key, label, options) in [
        (
            "paint_time",
            "绘画时间属性",
            &[
                ("current", "使用当前值"),
                ("color", "保留落笔颜色"),
                ("opacity", "保留落笔不透明度"),
            ][..],
        ),
        (
            "brush_time",
            "画笔时间属性",
            &[
                ("current", "使用当前值"),
                ("size", "保留落笔大小"),
                ("hardness", "保留落笔硬度"),
                ("size_and_hardness", "保留落笔大小和硬度"),
            ][..],
        ),
        (
            "paint_style",
            "绘画样式",
            &[
                ("on_original", "绘制于原图"),
                ("on_transparent", "绘制于透明背景"),
                ("reveal_original", "显示描画区域的原图"),
            ][..],
        ),
    ] {
        define_builtin_enum_property(
            properties,
            &kind,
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
                        format!("mondrian.effect.write_on.{key}.{option}"),
                    )
                })
                .collect(),
        );
    }
}

#[derive(Debug, thiserror::Error)]
enum WriteOnError {
    #[error("invalid Write-on parameter {0}")]
    Parameter(&'static str),
    #[error("Write-on requires more than {0} {1}")]
    Budget(usize, &'static str),
    #[error("Write-on could not allocate brush history")]
    Allocation,
    #[error("Write-on history is unavailable")]
    HistoryUnavailable,
    #[error(transparent)]
    Time(#[from] TimelineTimeError),
    #[error(transparent)]
    Query(#[from] AutomationQueryError),
}

fn invalid(effect: &EffectNode, reason: impl ToString) -> EffectGraphBuildError {
    EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason: reason.to_string(),
    }
}

fn property(
    effect: &EffectNode,
    name: &'static str,
) -> Result<PreparedPropertyQuery, WriteOnError> {
    let id = builtin_parameter_id(&EffectType::WriteOn, name);
    let property = effect
        .properties
        .iter()
        .map(|(_, property)| property)
        .find(|property| property.descriptor.parameter_id() == &id)
        .ok_or(WriteOnError::Parameter(name))?;
    Ok(PreparedPropertyQuery::prepare(property, TimeScale::ONE)?)
}

fn scalar(
    query: &PreparedPropertyQuery,
    at: AutomationQueryTime,
    name: &'static str,
    min: f32,
    max: f32,
) -> Result<f32, WriteOnError> {
    query
        .evaluate(at)?
        .as_f32()
        .filter(|value| (min..=max).contains(value))
        .ok_or(WriteOnError::Parameter(name))
}

fn color(query: &PreparedPropertyQuery, at: AutomationQueryTime) -> Result<[f32; 4], WriteOnError> {
    match query.evaluate(at)? {
        PropertyValue::Color(color)
            if [color.r, color.g, color.b].into_iter().all(f32::is_finite)
                && (0.0..=1.0).contains(&color.a) =>
        {
            Ok([color.r, color.g, color.b, color.a])
        }
        _ => Err(WriteOnError::Parameter("color")),
    }
}

fn query_time(time: TimelineTime) -> Result<AutomationQueryTime, WriteOnError> {
    Ok(AutomationQueryTime::new(time.to_f64())?)
}

fn seconds_ticks(seconds: f32) -> i64 {
    (f64::from(seconds) * TICKS_PER_SECOND as f64).round().max(1.0) as i64
}

fn time_at(origin: TimelineTime, offset: i64) -> Result<TimelineTime, WriteOnError> {
    Ok(origin.checked_add(TimelineTime::new(offset, TICKS_PER_SECOND)?)?)
}

#[derive(Default)]
struct AnimatedBirths {
    origin: Option<TimelineTime>,
    ticks: Vec<i64>,
    next: i64,
}

enum Births {
    Constant(i64),
    Animated {
        spacing: Box<PreparedPropertyQuery>,
        history: Mutex<AnimatedBirths>,
    },
}

impl Births {
    fn new(spacing: PreparedPropertyQuery) -> Result<Self, WriteOnError> {
        if spacing.key_times().is_empty() {
            return Ok(Self::Constant(seconds_ticks(scalar(
                &spacing,
                query_time(TimelineTime::ZERO)?,
                "spacing",
                MIN_SPACING,
                MAX_DURATION,
            )?)));
        }
        Ok(Self::Animated {
            spacing: Box::new(spacing),
            history: Mutex::default(),
        })
    }

    fn retained_bytes(&self) -> usize {
        match self {
            Self::Constant(_) => 0,
            Self::Animated { spacing, .. } => {
                spacing.retained_bytes_estimate() + MAX_ANIMATED_BIRTHS * std::mem::size_of::<i64>()
            }
        }
    }

    fn visible(
        &self,
        origin: TimelineTime,
        earliest: i64,
        latest: i64,
    ) -> Result<Vec<i64>, WriteOnError> {
        match self {
            Self::Constant(step) => {
                let first = earliest / step + i64::from(earliest % step != 0);
                let last = latest / step;
                let count = (last - first + 1).max(0) as usize;
                let mut visible = allocate_visible(count)?;
                visible.extend((first..=last).map(|index| index * step));
                Ok(visible)
            }
            Self::Animated { spacing, history } => {
                let mut state = history.lock().map_err(|_| WriteOnError::HistoryUnavailable)?;
                if state.origin != Some(origin) {
                    state.origin = Some(origin);
                    state.ticks.clear();
                    state.next = 0;
                }
                while state.next <= latest {
                    if state.ticks.len() == MAX_ANIMATED_BIRTHS {
                        return Err(WriteOnError::Budget(
                            MAX_ANIMATED_BIRTHS,
                            "animated birth times",
                        ));
                    }
                    let tick = state.next;
                    let at = query_time(time_at(origin, tick)?)?;
                    let step =
                        seconds_ticks(scalar(spacing, at, "spacing", MIN_SPACING, MAX_DURATION)?);
                    let next = tick.checked_add(step).ok_or(TimelineTimeError::Overflow)?;
                    if state.ticks.len() == state.ticks.capacity() {
                        let growth =
                            state.ticks.len().max(16).min(MAX_ANIMATED_BIRTHS - state.ticks.len());
                        state
                            .ticks
                            .try_reserve_exact(growth)
                            .map_err(|_| WriteOnError::Allocation)?;
                    }
                    state.ticks.push(tick);
                    state.next = next;
                }
                let first = state.ticks.partition_point(|&tick| tick < earliest);
                let last = state.ticks.partition_point(|&tick| tick <= latest);
                let mut visible = allocate_visible(last - first)?;
                visible.extend_from_slice(&state.ticks[first..last]);
                Ok(visible)
            }
        }
    }
}

fn allocate_visible(count: usize) -> Result<Vec<i64>, WriteOnError> {
    if count > MAX_VISIBLE_MARKS {
        return Err(WriteOnError::Budget(
            MAX_VISIBLE_MARKS,
            "visible impressions",
        ));
    }
    let mut visible = Vec::new();
    visible.try_reserve_exact(count).map_err(|_| WriteOnError::Allocation)?;
    Ok(visible)
}

struct WriteOn {
    position: PreparedPropertyQuery,
    color: PreparedPropertyQuery,
    size: PreparedPropertyQuery,
    hardness: PreparedPropertyQuery,
    opacity: PreparedPropertyQuery,
    duration: PreparedPropertyQuery,
    births: Births,
    capture_color: bool,
    capture_opacity: bool,
    capture_size: bool,
    capture_hardness: bool,
    blend: ParticleBlend,
}

impl WriteOn {
    fn impressions(
        &self,
        origin: TimelineTime,
        now: TimelineTime,
    ) -> Result<Vec<Particle>, WriteOnError> {
        if now < origin {
            return Ok(Vec::new());
        }
        let latest = now
            .checked_sub(origin)?
            .to_frame_position(Rational::new(TICKS_PER_SECOND, 1), FrameRounding::Floor)?
            .frame;
        let current = query_time(now)?;
        let duration = scalar(&self.duration, current, "duration", 0.0, MAX_DURATION)?;
        let earliest = if duration == 0.0 {
            0
        } else {
            (latest - seconds_ticks(duration) + 1).max(0)
        };
        let ticks = self.births.visible(origin, earliest, latest)?;
        let mut visible = Vec::new();
        visible.try_reserve_exact(ticks.len()).map_err(|_| WriteOnError::Allocation)?;
        let current_color = color(&self.color, current)?;
        let current_opacity = scalar(&self.opacity, current, "opacity", 0.0, 1.0)?;
        let current_radius = scalar(&self.size, current, "size", 0.0, 200.0)? * 0.5;
        let current_hardness = scalar(&self.hardness, current, "hardness", 0.0, MAX_HARDNESS)?;
        for tick in ticks {
            let birth = time_at(origin, tick)?;
            let at = query_time(birth)?;
            let PropertyValue::Vec2(position) = self.position.evaluate(at)? else {
                return Err(WriteOnError::Parameter("position"));
            };
            if !position.is_finite() {
                return Err(WriteOnError::Parameter("position"));
            }
            let mut ink = if self.capture_color {
                color(&self.color, at)?
            } else {
                current_color
            };
            ink[3] *= if self.capture_opacity {
                scalar(&self.opacity, at, "opacity", 0.0, 1.0)?
            } else {
                current_opacity
            };
            let radius = if self.capture_size {
                scalar(&self.size, at, "size", 0.0, 200.0)? * 0.5
            } else {
                current_radius
            };
            let hardness = if self.capture_hardness {
                scalar(&self.hardness, at, "hardness", 0.0, MAX_HARDNESS)?
            } else {
                current_hardness
            };
            if ink[3] > 0.0 && radius > 0.0 {
                visible.push(Particle {
                    birth,
                    anchor: [0.0; 2],
                    offset: [0.0; 2],
                    radius,
                    orientation: [1.0, 0.0],
                    color: ink,
                    brush: Some(BrushImpression { position: position.to_array(), hardness }),
                    wave: None,
                });
            }
        }
        Ok(visible)
    }
}

pub(super) fn prepare(
    effect: &EffectNode,
) -> Result<PreparedEffectEvaluator, EffectGraphBuildError> {
    let query = |name| property(effect, name).map_err(|error| invalid(effect, error));
    let option = |key| {
        effect.evaluate_enum_parameter(
            &builtin_parameter_id(&EffectType::WriteOn, key),
            TimelineTime::ZERO,
        )
    };
    let (capture_color, capture_opacity) = match option("paint_time").as_deref() {
        Some("current") => (false, false),
        Some("color") => (true, false),
        Some("opacity") => (false, true),
        _ => return Err(invalid(effect, WriteOnError::Parameter("paint_time"))),
    };
    let (capture_size, capture_hardness) = match option("brush_time").as_deref() {
        Some("current") => (false, false),
        Some("size") => (true, false),
        Some("hardness") => (false, true),
        Some("size_and_hardness") => (true, true),
        _ => return Err(invalid(effect, WriteOnError::Parameter("brush_time"))),
    };
    let blend = match option("paint_style").as_deref() {
        Some("on_original") => ParticleBlend::BrushOver,
        Some("on_transparent") => ParticleBlend::BrushIsolate,
        Some("reveal_original") => ParticleBlend::BrushReveal,
        _ => return Err(invalid(effect, WriteOnError::Parameter("paint_style"))),
    };
    let model = WriteOn {
        position: query("position")?,
        color: query("color")?,
        size: query("size")?,
        hardness: query("hardness")?,
        opacity: query("opacity")?,
        duration: query("duration")?,
        births: Births::new(query("spacing")?).map_err(|error| invalid(effect, error))?,
        capture_color,
        capture_opacity,
        capture_size,
        capture_hardness,
        blend,
    };
    let retained_bytes = [
        &model.position,
        &model.color,
        &model.size,
        &model.hardness,
        &model.opacity,
        &model.duration,
    ]
    .into_iter()
    .map(PreparedPropertyQuery::retained_bytes_estimate)
    .sum::<usize>()
        + model.births.retained_bytes();
    Ok(
        PreparedEffectEvaluator::new(Arc::new(move |effect, context, graph| {
            let origin = context
                .frame_context
                .map_or(TimelineTime::ZERO, |frame| frame.available_range().start);
            let particles = model
                .impressions(origin, context.time)
                .map_err(|error| invalid(effect, error))?;
            if !particles.is_empty() || model.blend.clears_unpainted() {
                graph.append_unary(EffectRenderOp::ParticleSystem {
                    particles: particles.into(),
                    paths: None,
                    blend: model.blend,
                });
            }
            Ok(())
        }))
        .with_retained_resource_bytes(retained_bytes),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        instantiate_effect_node, CompiledEffectGraph, EffectFrameContext, EffectGraphNodeKind,
        EffectProjectGeometry, LutPreparationCache, PreparedEffectProgram,
    };
    use mondrian_core::{
        automation::{InterpolationType, Keyframe, PropertyMutation},
        PropertyHost, SampleAspectRatio, TimelineTimeRange, WorkingColorSpace,
    };

    fn time(n: i64, d: i64) -> TimelineTime {
        TimelineTime::new(n, d).unwrap()
    }

    fn set(effect: &mut EffectNode, name: &str, value: PropertyValue) {
        let path = effect.effect_type.property_path(name);
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue { path, value })
            .unwrap();
    }

    fn key(
        effect: &mut EffectNode,
        name: &str,
        time: TimelineTime,
        value: PropertyValue,
        interpolation: InterpolationType,
    ) {
        let path = effect.effect_type.property_path(name);
        effect
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path,
                keyframe: Keyframe::from_preset(time, value, interpolation),
            })
            .unwrap();
    }

    fn program(effect: &EffectNode, origin: TimelineTime) -> PreparedEffectProgram {
        program_at_rate(effect, origin, Rational::new(30, 1))
    }

    fn program_at_rate(
        effect: &EffectNode,
        origin: TimelineTime,
        rate: Rational,
    ) -> PreparedEffectProgram {
        let geometry = EffectProjectGeometry::new(96, 48, SampleAspectRatio::SQUARE).unwrap();
        let frame = EffectFrameContext::new(
            rate,
            geometry,
            TimelineTimeRange::new(origin, time(30, 1)).unwrap(),
        )
        .unwrap();
        PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            std::slice::from_ref(effect),
            &[],
            &[],
            &[],
            WorkingColorSpace::LinearRec709,
            frame,
            &LutPreparationCache::uncached(),
        )
        .unwrap()
    }

    fn marks(graph: &CompiledEffectGraph) -> &[Particle] {
        graph
            .graph()
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                EffectGraphNodeKind::UnaryEffect {
                    op: EffectRenderOp::ParticleSystem { particles, .. },
                    ..
                } => Some(&**particles),
                _ => None,
            })
            .unwrap_or(&[])
    }

    #[test]
    fn write_on_resolves_birth_properties_and_expires_at_the_exact_boundary() {
        let origin = time(1, 3);
        let middle = origin.checked_add(time(1, 2)).unwrap();
        let end = origin.checked_add(TimelineTime::ONE).unwrap();
        let mut effect = instantiate_effect_node(EffectType::WriteOn).unwrap();
        set(&mut effect, "spacing", PropertyValue::Float(0.5));
        set(
            &mut effect,
            "paint_time",
            PropertyValue::Enum("color".into()),
        );
        set(
            &mut effect,
            "brush_time",
            PropertyValue::Enum("size_and_hardness".into()),
        );
        key(
            &mut effect,
            "position",
            origin,
            PropertyValue::Vec2(Vec2::new(2.0, 4.0)),
            InterpolationType::Linear,
        );
        key(
            &mut effect,
            "position",
            end,
            PropertyValue::Vec2(Vec2::new(14.0, 4.0)),
            InterpolationType::Linear,
        );
        for (at, r, size, hardness) in [(origin, 1.25, 3.0, 0.2), (middle, -0.25, 5.0, 0.8)] {
            key(
                &mut effect,
                "color",
                at,
                PropertyValue::Color(Color { r, g: 0.0, b: 0.7, a: 0.6 }),
                InterpolationType::Hold,
            );
            key(
                &mut effect,
                "size",
                at,
                PropertyValue::Float(size),
                InterpolationType::Hold,
            );
            key(
                &mut effect,
                "hardness",
                at,
                PropertyValue::Float(hardness),
                InterpolationType::Hold,
            );
        }
        let reopened: EffectNode =
            serde_json::from_slice(&serde_json::to_vec(&effect).unwrap()).unwrap();
        let compiled = program(&reopened, origin);
        assert!(marks(&compiled.evaluate(TimelineTime::ZERO).unwrap()).is_empty());
        let graph = compiled.evaluate(end).unwrap();
        let stamps = marks(&graph);
        assert_eq!(
            stamps.iter().map(|stamp| stamp.birth).collect::<Vec<_>>(),
            [origin, middle, end]
        );
        assert_eq!(
            stamps.iter().map(|stamp| stamp.brush.unwrap().position).collect::<Vec<_>>(),
            [[2.0, 4.0], [8.0, 4.0], [14.0, 4.0]]
        );
        assert_eq!(stamps[0].color[0], 1.25);
        assert_eq!(stamps[1].color[0], -0.25);
        assert_eq!(stamps[0].radius, 1.5);
        assert_eq!(stamps[1].radius, 2.5);
        assert_eq!(stamps[0].brush.unwrap().hardness, 0.2);
        assert_eq!(stamps[1].brush.unwrap().hardness, 0.8);
        set(&mut effect, "duration", PropertyValue::Float(0.5));
        let bounded = program(&effect, origin);
        assert_eq!(marks(&bounded.evaluate(end).unwrap()).len(), 1);
        let before = end.checked_sub(time(1, 90_000)).unwrap();
        assert_eq!(marks(&bounded.evaluate(before).unwrap())[0].birth, middle);
    }

    #[test]
    fn write_on_subtick_spacing_does_not_drift_on_fractional_frames() {
        let origin = time(1001, 30_000);
        let mut effect = instantiate_effect_node(EffectType::WriteOn).unwrap();
        let spacing = f32::from_bits(MIN_SPACING.to_bits() + 1);
        set(&mut effect, "spacing", PropertyValue::Float(spacing));
        set(&mut effect, "duration", PropertyValue::Float(2. * spacing));
        let program = program_at_rate(&effect, origin, Rational::new(30_000, 1001));
        let step = 66 * (1_i64 << 17) + 1;
        let birth = |n| origin.checked_add(time(n * step, 1 << 33)).unwrap();
        let at = origin.checked_add(time(1001, 1000)).unwrap();
        let last = (1001_i64 << 33) / (1000 * step);
        for now in [at, birth(last), at] {
            let graph = program.evaluate(now).unwrap();
            let stamps = marks(&graph);
            assert_eq!(stamps.len(), 2);
            assert_eq!(stamps[0].birth, birth(last - 1));
            assert_eq!(stamps[1].birth, birth(last));
        }
    }

    #[test]
    fn write_on_animated_spacing_does_not_change_when_the_clip_is_scrubbed_backwards() {
        let mut effect = instantiate_effect_node(EffectType::WriteOn).unwrap();
        key(
            &mut effect,
            "spacing",
            TimelineTime::ZERO,
            PropertyValue::Float(0.25),
            InterpolationType::Hold,
        );
        key(
            &mut effect,
            "spacing",
            time(1, 2),
            PropertyValue::Float(0.125),
            InterpolationType::Hold,
        );
        let first = program(&effect, TimelineTime::ZERO);
        let at = time(6, 8);
        let expected = first.evaluate(at).unwrap();
        assert_eq!(
            marks(&expected).iter().map(|stamp| stamp.birth).collect::<Vec<_>>(),
            [time(0, 1), time(1, 4), time(1, 2), time(5, 8), time(3, 4)]
        );
        let second = program(&effect, TimelineTime::ZERO);
        second.evaluate(time(40, 4)).unwrap();
        assert_eq!(
            second.evaluate(time(3, 4)).unwrap().identity(),
            expected.identity()
        );
        assert!(matches!(
            Births::Constant(1).visible(TimelineTime::ZERO, 0, MAX_VISIBLE_MARKS as i64),
            Err(WriteOnError::Budget(_, _))
        ));
    }
}
