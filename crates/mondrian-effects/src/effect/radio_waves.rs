//! Birth-ordered, analytic Radio Waves on the visual Clip timeline.

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectGraphBuildError, PreparedEffectEvaluator,
};
use crate::particle_system::{Particle, ParticleBlend, WaveOutline, WaveProfile};
use crate::{EffectNode, EffectRenderOp, EffectType};
use glam::Vec2;
use mondrian_core::{
    automation::{
        AutomationQueryError, AutomationQueryTime, ParameterEnumOption, PreparedPropertyQuery,
        PropertyBag, PropertyValue,
    },
    Color, FrameRounding, Rational, TimeScale, TimelineTime, TimelineTimeError,
};
use std::sync::Arc;

const GROUP: &str = "无线电波";
const TICKS: i64 = 1 << 20;
const MAX_WAVES: usize = 500_001;

#[derive(Clone, Copy)]
struct Control {
    key: &'static str,
    label: &'static str,
    default: f32,
    range: (f32, f32),
    step: f64,
}

const SIDES: usize = 0;
const DEPTH: usize = 1;
const FREQUENCY: usize = 2;
const EXPANSION: usize = 3;
const ORIENTATION: usize = 4;
const DIRECTION: usize = 5;
const VELOCITY: usize = 6;
const SPIN: usize = 7;
const LIFESPAN: usize = 8;
const OPACITY: usize = 9;
const FADE_IN: usize = 10;
const FADE_OUT: usize = 11;
const START_WIDTH: usize = 12;
const END_WIDTH: usize = 13;
const CONTROLS: [Control; 14] = [
    Control {
        key: "sides",
        label: "边数",
        default: 64.0,
        range: (3.0, 128.0),
        step: 1.0,
    },
    Control {
        key: "star_depth",
        label: "星形深度",
        default: -0.5,
        range: (-1.0, 10.0),
        step: 0.01,
    },
    Control {
        key: "frequency",
        label: "频率",
        default: 1.0,
        range: (0.0, 500.0),
        step: 0.01,
    },
    Control {
        key: "expansion",
        label: "扩展速度",
        default: 5.0,
        range: (0.0, 1000.0),
        step: 0.1,
    },
    Control {
        key: "orientation",
        label: "初始朝向",
        default: 0.0,
        range: (-36000.0, 36000.0),
        step: 0.1,
    },
    Control {
        key: "direction",
        label: "移动方向",
        default: 90.0,
        range: (-36000.0, 36000.0),
        step: 0.1,
    },
    Control {
        key: "velocity",
        label: "移动速度",
        default: 0.0,
        range: (0.0, 10000.0),
        step: 0.1,
    },
    Control {
        key: "spin",
        label: "旋转速度",
        default: 0.0,
        range: (-10000.0, 10000.0),
        step: 0.1,
    },
    Control {
        key: "lifespan",
        label: "寿命",
        default: 10.0,
        range: (0.0, 1000.0),
        step: 0.01,
    },
    Control {
        key: "opacity",
        label: "不透明度",
        default: 1.0,
        range: (0.0, 1.0),
        step: 0.01,
    },
    Control {
        key: "fade_in",
        label: "淡入时间",
        default: 0.0,
        range: (0.0, 300.0),
        step: 0.01,
    },
    Control {
        key: "fade_out",
        label: "淡出时间",
        default: 5.0,
        range: (0.0, 300.0),
        step: 0.01,
    },
    Control {
        key: "start_width",
        label: "起始线宽",
        default: 5.0,
        range: (1.0, 100.0),
        step: 0.1,
    },
    Control {
        key: "end_width",
        label: "结束线宽",
        default: 5.0,
        range: (1.0, 100.0),
        step: 0.1,
    },
];

const PROFILE_OPTIONS: [(&str, &str, WaveProfile); 7] = [
    ("square", "矩形", WaveProfile::Square),
    ("triangle", "三角形", WaveProfile::Triangle),
    ("saw_out", "外向锯齿", WaveProfile::SawOut),
    ("saw_in", "内向锯齿", WaveProfile::SawIn),
    ("gaussian", "高斯", WaveProfile::Gaussian),
    ("sine", "正弦", WaveProfile::Sine),
    ("bell", "钟形", WaveProfile::Bell),
];

pub(super) fn define_properties(properties: &mut PropertyBag) {
    let kind = EffectType::RadioWaves;
    for control in CONTROLS {
        define_builtin_property(
            properties,
            &kind,
            control.key,
            GROUP,
            control.label,
            PropertyValue::Float(control.default),
            Some(f64::from(control.range.0)),
            Some(f64::from(control.range.1)),
            Some(control.step),
        );
    }
    for (key, label, value) in [
        (
            "position",
            "发射点",
            PropertyValue::Vec2(Vec2::splat(128.0)),
        ),
        (
            "color",
            "颜色",
            PropertyValue::Color(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }),
        ),
    ] {
        define_builtin_property(
            properties, &kind, key, GROUP, label, value, None, None, None,
        );
    }
    for (key, label, options) in [
        (
            "shape",
            "波形",
            &[("polygon", "多边形"), ("star", "星形"), ("circle", "圆形")][..],
        ),
        (
            "capture",
            "参数取值时间",
            &[("birth", "波出生时"), ("current", "每帧")][..],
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
                .map(|&(value, name)| {
                    ParameterEnumOption::new(
                        value,
                        name,
                        format!("mondrian.effect.radio_waves.{key}.{value}"),
                    )
                })
                .collect(),
        );
    }
    define_builtin_enum_property(
        properties,
        &kind,
        "profile",
        GROUP,
        "笔触轮廓",
        "square",
        PROFILE_OPTIONS
            .iter()
            .map(|(key, label, _)| {
                ParameterEnumOption::new(
                    *key,
                    *label,
                    format!("mondrian.effect.radio_waves.profile.{key}"),
                )
            })
            .collect(),
    );
    define_builtin_enum_property(
        properties,
        &kind,
        "render_quality",
        GROUP,
        "渲染品质",
        "4",
        (1..=16)
            .map(|n| {
                ParameterEnumOption::new(
                    n.to_string(),
                    format!("{n} 次采样"),
                    format!("mondrian.effect.radio_waves.render_quality.{n}"),
                )
            })
            .collect(),
    );
    define_builtin_property(
        properties,
        &kind,
        "reflection",
        GROUP,
        "一次反射强度",
        PropertyValue::Float(0.),
        Some(0.),
        Some(1.),
        Some(0.01),
    );
}

#[derive(Debug, thiserror::Error)]
enum RadioWavesError {
    #[error("invalid Radio Waves parameter {0}")]
    Parameter(&'static str),
    #[error("Radio Waves Clip time or accumulated phase exceeds the supported range")]
    Range,
    #[error("Radio Waves could not allocate its visible records")]
    Allocation,
    #[error(transparent)]
    Time(#[from] TimelineTimeError),
    #[error(transparent)]
    Query(#[from] AutomationQueryError),
}

fn query_time(time: TimelineTime) -> Result<AutomationQueryTime, RadioWavesError> {
    Ok(AutomationQueryTime::new(time.to_f64())?)
}

fn scalar(
    query: &PreparedPropertyQuery,
    at: AutomationQueryTime,
    control: Control,
) -> Result<f32, RadioWavesError> {
    query
        .evaluate(at)?
        .as_f32()
        .filter(|value| (control.range.0..=control.range.1).contains(value))
        .ok_or(RadioWavesError::Parameter(control.key))
}

fn at_tick(origin: TimelineTime, tick: i64) -> Result<TimelineTime, RadioWavesError> {
    Ok(origin.checked_add(TimelineTime::new(tick, TICKS)?)?)
}

struct Emission<'a> {
    frequency: &'a PreparedPropertyQuery,
    constant_rate: Option<f64>,
    origin: TimelineTime,
    anchors: Vec<(AutomationQueryTime, f64)>,
}

impl Emission<'_> {
    fn count(&self, tick: i64) -> Result<i64, RadioWavesError> {
        let phase = if let Some(rate) = self.constant_rate {
            (tick as f64 / TICKS as f64) * rate
        } else {
            let at = query_time(at_tick(self.origin, tick)?)?;
            let index =
                self.anchors.partition_point(|(key, _)| key.coordinate() <= at.coordinate());
            let (start, phase) = self.anchors[index.saturating_sub(1)];
            phase + self.frequency.integrals(start, at)?[0]
        };
        // Beyond this range f64 can no longer distinguish consecutive wave ordinals.
        if !(0.0..((1_i64 << 52) as f64)).contains(&phase) {
            return Err(RadioWavesError::Range);
        }
        Ok(phase.floor() as i64)
    }

    fn birth(
        &self,
        ordinal: i64,
        mut low: i64,
        mut high: i64,
    ) -> Result<TimelineTime, RadioWavesError> {
        if let Some(rate) = self.constant_rate {
            // The analytical inverse is usually exact. Verify it against the same
            // count used for the window to handle a rounded integer crossing.
            let tick = ((ordinal as f64 / rate) * TICKS as f64).ceil() as i64;
            let tick = tick.clamp(low + 1, high);
            if self.count(tick)? >= ordinal && self.count(tick - 1)? < ordinal {
                return at_tick(self.origin, tick);
            }
        }
        while high - low > 1 {
            let middle = low + (high - low) / 2;
            if self.count(middle)? >= ordinal {
                high = middle;
            } else {
                low = middle;
            }
        }
        at_tick(self.origin, high)
    }
}

struct Appearance {
    expansion: f32,
    orientation: f32,
    direction: f32,
    velocity: f32,
    spin: f32,
    lifespan: f32,
    fade_in: f32,
    fade_out: f32,
    start_width: f32,
    end_width: f32,
    half_angle: f32,
    edge_ratio: f32,
    profile: WaveProfile,
    reflection: f32,
    color: [f32; 4],
}

struct RadioWaves {
    controls: Vec<PreparedPropertyQuery>,
    position: PreparedPropertyQuery,
    color: PreparedPropertyQuery,
    shape: PreparedPropertyQuery,
    capture: PreparedPropertyQuery,
    profile: PreparedPropertyQuery,
    quality: PreparedPropertyQuery,
    reflection: PreparedPropertyQuery,
}

impl RadioWaves {
    fn control(&self, index: usize, at: AutomationQueryTime) -> Result<f32, RadioWavesError> {
        scalar(&self.controls[index], at, CONTROLS[index])
    }

    fn appearance(&self, at: AutomationQueryTime) -> Result<Appearance, RadioWavesError> {
        let PropertyValue::Enum(shape) = self.shape.evaluate(at)? else {
            return Err(RadioWavesError::Parameter("shape"));
        };
        let sides = self.control(SIDES, at)?.round();
        let angle = std::f32::consts::PI / sides;
        let (half_angle, edge_ratio) = match shape.as_str() {
            "circle" => (0.0, 1.0),
            // A folded half-sector costs the same for every side count.
            // R*(1-cos(angle)) remains visible on large, thin wavefronts.
            "polygon" => (angle, angle.cos()),
            "star" => (angle, 1.0 + self.control(DEPTH, at)?),
            _ => return Err(RadioWavesError::Parameter("shape")),
        };
        let PropertyValue::Color(color) = self.color.evaluate(at)? else {
            return Err(RadioWavesError::Parameter("color"));
        };
        if ![color.r, color.g, color.b].into_iter().all(f32::is_finite)
            || !(0.0..=1.0).contains(&color.a)
        {
            return Err(RadioWavesError::Parameter("color"));
        }
        let PropertyValue::Enum(key) = self.profile.evaluate(at)? else {
            return Err(RadioWavesError::Parameter("profile"));
        };
        let profile = PROFILE_OPTIONS
            .iter()
            .find_map(|&(id, _, profile)| (id == key).then_some(profile))
            .ok_or(RadioWavesError::Parameter("profile"))?;
        let reflection = self
            .reflection
            .evaluate(at)?
            .as_f32()
            .filter(|v| (0.0..=1.0).contains(v))
            .ok_or(RadioWavesError::Parameter("reflection"))?;
        Ok(Appearance {
            profile,
            reflection,
            expansion: self.control(EXPANSION, at)?,
            orientation: self.control(ORIENTATION, at)?,
            direction: self.control(DIRECTION, at)?,
            velocity: self.control(VELOCITY, at)?,
            spin: self.control(SPIN, at)?,
            lifespan: self.control(LIFESPAN, at)?,
            fade_in: self.control(FADE_IN, at)?,
            fade_out: self.control(FADE_OUT, at)?,
            start_width: self.control(START_WIDTH, at)?,
            end_width: self.control(END_WIDTH, at)?,
            half_angle,
            edge_ratio,
            color: [
                color.r,
                color.g,
                color.b,
                color.a * self.control(OPACITY, at)?,
            ],
        })
    }

    fn waves(
        &self,
        origin: TimelineTime,
        now: TimelineTime,
    ) -> Result<Vec<Particle>, RadioWavesError> {
        if now <= origin {
            return Ok(Vec::new());
        }
        let now_query = query_time(now)?;
        let PropertyValue::Enum(capture) = self.capture.evaluate(now_query)? else {
            return Err(RadioWavesError::Parameter("capture"));
        };
        // Reconstruction quality applies to the entire frame, independent of birth.
        let PropertyValue::Enum(key) = self.quality.evaluate(now_query)? else {
            return Err(RadioWavesError::Parameter("render_quality"));
        };
        let quality = key
            .parse::<u8>()
            .ok()
            .filter(|n| (1..=16).contains(n) && n.to_string() == key)
            .ok_or(RadioWavesError::Parameter("render_quality"))?;
        let appearance_is_constant = self
            .controls
            .iter()
            .enumerate()
            .all(|(index, query)| index == FREQUENCY || query.key_times().is_empty())
            && self.shape.key_times().is_empty()
            && self.color.key_times().is_empty()
            && self.profile.key_times().is_empty()
            && self.reflection.key_times().is_empty();
        let current = match capture.as_str() {
            "birth" if !appearance_is_constant => None,
            "birth" | "current" => Some(self.appearance(now_query)?),
            _ => return Err(RadioWavesError::Parameter("capture")),
        };
        let grid = Rational::new(TICKS, 1);
        let latest = now.checked_sub(origin)?.to_frame_position(grid, FrameRounding::Floor)?.frame;
        let life_bound = if let Some(grade) = &current {
            grade.lifespan
        } else if self.controls[LIFESPAN].key_times().is_empty() {
            self.control(LIFESPAN, now_query)?
        } else {
            CONTROLS[LIFESPAN].range.1
        };
        let earliest = (latest - (f64::from(life_bound) * TICKS as f64).ceil() as i64).max(0);
        if earliest >= latest {
            return Ok(Vec::new());
        }
        let frequency = &self.controls[FREQUENCY];
        let start = query_time(origin)?;
        let mut anchors = vec![(start, 0.0)];
        let keys = frequency.key_times();
        let keys = &keys[keys.partition_point(|key| *key <= start.coordinate())
            ..keys.partition_point(|key| *key <= now_query.coordinate())];
        anchors.try_reserve_exact(keys.len()).map_err(|_| RadioWavesError::Allocation)?;
        let mut correction = 0.0;
        for &key in keys {
            let at = AutomationQueryTime::new(key)?;
            let &(left, phase) = anchors.last().expect("emission origin");
            let increment = frequency.integrals(left, at)?[0];
            if increment < 0.0 {
                return Err(RadioWavesError::Parameter("frequency"));
            }
            // Keep tiny intervals on long curves from disappearing in the prefix sum.
            let increment = increment - correction;
            let next = phase + increment;
            correction = (next - phase) - increment;
            anchors.push((at, next));
        }
        let emission = Emission {
            frequency,
            constant_rate: if frequency.key_times().is_empty() {
                Some(f64::from(self.control(FREQUENCY, now_query)?))
            } else {
                None
            },
            origin,
            anchors,
        };
        let before = emission.count(earliest)?;
        let last = emission.count(latest)?;
        let count = usize::try_from(last - before).map_err(|_| RadioWavesError::Range)?;
        if count > MAX_WAVES {
            return Err(RadioWavesError::Range);
        }
        let mut waves = Vec::new();
        waves.try_reserve_exact(count).map_err(|_| RadioWavesError::Allocation)?;
        for ordinal in (before + 1)..=last {
            let birth = emission.birth(ordinal, earliest, latest)?;
            let at = query_time(birth)?;
            let captured;
            let grade = if let Some(current) = &current {
                current
            } else {
                captured = self.appearance(at)?;
                &captured
            };
            let age = now.checked_sub(birth)?.to_f64();
            if age >= f64::from(grade.lifespan) {
                continue;
            }
            let age = age as f32;
            let fraction = age / grade.lifespan;
            let fade = |elapsed: f32, span: f32| {
                if span > 0.0 {
                    (elapsed / span.min(grade.lifespan)).clamp(0.0, 1.0)
                } else {
                    1.0
                }
            };
            let mut color = grade.color;
            color[3] *= fade(age, grade.fade_in).min(fade(grade.lifespan - age, grade.fade_out));
            if color[3] <= 0.0 {
                continue;
            }
            let PropertyValue::Vec2(position) = self.position.evaluate(at)? else {
                return Err(RadioWavesError::Parameter("position"));
            };
            if !position.is_finite() {
                return Err(RadioWavesError::Parameter("position"));
            }
            let (dy, dx) = f64::from(grade.direction).to_radians().sin_cos();
            let (sine, cosine) = (f64::from(grade.orientation)
                + f64::from(grade.spin) * f64::from(age))
            .to_radians()
            .sin_cos();
            waves.push(Particle {
                birth,
                anchor: [0.0; 2],
                offset: [
                    dx as f32 * grade.velocity * age,
                    dy as f32 * grade.velocity * age,
                ],
                radius: grade.expansion * age,
                orientation: [cosine as f32, sine as f32],
                color,
                brush: None,
                wave: Some(WaveOutline {
                    position: position.to_array(),
                    half_angle: grade.half_angle,
                    edge_ratio: grade.edge_ratio,
                    profile: grade.profile,
                    quality,
                    reflection: grade.reflection,
                    half_width: 0.5
                        * (grade.start_width + (grade.end_width - grade.start_width) * fraction),
                }),
            });
        }
        Ok(waves)
    }
}

fn invalid(effect: &EffectNode, error: RadioWavesError) -> EffectGraphBuildError {
    EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason: error.to_string(),
    }
}

pub(super) fn prepare(
    effect: &EffectNode,
) -> Result<PreparedEffectEvaluator, EffectGraphBuildError> {
    let query = |key| {
        let id = builtin_parameter_id(&EffectType::RadioWaves, key);
        let property = effect
            .properties
            .iter()
            .map(|(_, property)| property)
            .find(|property| property.descriptor.parameter_id() == &id)
            .ok_or_else(|| invalid(effect, RadioWavesError::Parameter(key)))?;
        PreparedPropertyQuery::prepare(property, TimeScale::ONE)
            .map_err(|error| invalid(effect, error.into()))
    };
    let model = RadioWaves {
        controls: CONTROLS
            .into_iter()
            .map(|control| query(control.key))
            .collect::<Result<_, _>>()?,
        position: query("position")?,
        color: query("color")?,
        shape: query("shape")?,
        capture: query("capture")?,
        profile: query("profile")?,
        quality: query("render_quality")?,
        reflection: query("reflection")?,
    };
    let retained_bytes = model
        .controls
        .iter()
        .chain([
            &model.position,
            &model.color,
            &model.shape,
            &model.capture,
            &model.profile,
            &model.quality,
            &model.reflection,
        ])
        .map(PreparedPropertyQuery::retained_bytes_estimate)
        .sum();
    Ok(
        PreparedEffectEvaluator::new(Arc::new(move |effect, context, graph| {
            let origin = context
                .frame_context
                .map_or(TimelineTime::ZERO, |frame| frame.available_range().start);
            let waves =
                model.waves(origin, context.time).map_err(|error| invalid(effect, error))?;
            graph.append_unary(EffectRenderOp::ParticleSystem {
                particles: waves.into(),
                blend: ParticleBlend::WaveIsolate,
            });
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
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::RadioWaves.property_path(name),
                value,
            })
            .unwrap();
    }

    fn key(
        effect: &mut EffectNode,
        name: &str,
        at: TimelineTime,
        value: PropertyValue,
        interpolation: InterpolationType,
    ) {
        effect
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path: EffectType::RadioWaves.property_path(name),
                keyframe: Keyframe::from_preset(at, value, interpolation),
            })
            .unwrap();
    }

    fn program(effect: &EffectNode, origin: TimelineTime) -> PreparedEffectProgram {
        let geometry = EffectProjectGeometry::new(96, 48, SampleAspectRatio::SQUARE).unwrap();
        let frame = EffectFrameContext::new(
            Rational::new(30, 1),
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

    fn waves(graph: &CompiledEffectGraph) -> &[Particle] {
        graph.graph().nodes.iter().find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::ParticleSystem { particles, blend: ParticleBlend::WaveIsolate },
                ..
            } => Some(particles.as_ref()),
            _ => None,
        }).expect("Radio Waves always generates transparent coverage")
    }

    #[test]
    fn radio_waves_polygon_keys_survive_capture_and_reverse_seek_above_the_default() {
        let mut node = instantiate_effect_node(EffectType::RadioWaves).unwrap();
        let initial = program(&node, TimelineTime::ZERO).evaluate(TimelineTime::ONE).unwrap();
        assert_eq!(
            waves(&initial)[0].wave.unwrap().half_angle,
            std::f32::consts::PI / 64.
        );
        for (t, n) in [(1, 64.), (2, 65.), (3, 128.)] {
            key(
                &mut node,
                "sides",
                time(t, 1),
                PropertyValue::Float(n),
                InterpolationType::Hold,
            );
        }
        for (capture, sides) in [("birth", [64., 65., 128.]), ("current", [128.; 3])] {
            set(&mut node, "capture", PropertyValue::Enum(capture.into()));
            let prepared = program(&node, TimelineTime::ZERO);
            let graph = prepared.evaluate(time(7, 2)).unwrap();
            assert_eq!(waves(&graph).len(), 3);
            for (p, n) in waves(&graph).iter().zip(sides) {
                let w = p.wave.unwrap();
                let angle = std::f32::consts::PI / n;
                assert_eq!((w.half_angle, w.edge_ratio), (angle, angle.cos()));
            }
            let earlier = prepared.evaluate(time(5, 2)).unwrap();
            assert_eq!(
                waves(&earlier)[1].wave.unwrap().half_angle,
                std::f32::consts::PI / 65.
            );
            assert_eq!(
                graph.semantic_fingerprint(),
                prepared.evaluate(time(7, 2)).unwrap().semantic_fingerprint()
            );
        }
    }

    #[test]
    fn radio_waves_high_polygon_materializes_an_apothem_and_invalidates_circular_cache() {
        use crate::{
            apply_compiled_effect_graph_rgba_f32, EffectColorDomain, EffectFloatFrameView,
            EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
        };
        use mondrian_core::{ColorFrameAlpha, ImageSampling};
        let frame = [[0.; 4]; 9 * 9];
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let alpha = |graph: &CompiledEffectGraph| {
            apply_compiled_effect_graph_rgba_f32(
                EffectFloatFrameView::new(
                    EffectFrameExtent::new(9, 9),
                    format,
                    ImageSampling::UNIT_SQUARE,
                    &frame,
                ),
                graph,
                0,
            )
            .unwrap()
            .pixels()[40][3]
        };
        for n in [65., 128.] {
            let mut node = instantiate_effect_node(EffectType::RadioWaves).unwrap();
            set(&mut node, "render_quality", PropertyValue::Enum("1".into()));
            for (name, value) in [
                ("sides", n),
                ("orientation", 180. / n),
                ("frequency", 0.125),
                ("expansion", 819.2),
                ("start_width", 1.),
                ("end_width", 1.),
            ] {
                set(&mut node, name, PropertyValue::Float(value));
            }
            let angle = std::f32::consts::PI / n;
            let x = 4.5 - 4096. * angle.cos();
            set(
                &mut node,
                "position",
                PropertyValue::Vec2(Vec2::new(x, 4.5)),
            );
            let at = time(13, 1);
            let decoded = serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
            let polygon = program(&decoded, TimelineTime::ZERO).evaluate(at).unwrap();
            assert_eq!(waves(&polygon).len(), 1);
            assert_eq!(waves(&polygon)[0].radius, 4096.);
            set(&mut node, "shape", PropertyValue::Enum("circle".into()));
            let circle = program(&node, TimelineTime::ZERO).evaluate(at).unwrap();
            assert_ne!(polygon.identity(), circle.identity());
            assert_ne!(
                polygon.semantic_fingerprint(),
                circle.semantic_fingerprint()
            );
            assert!((0.84..0.87).contains(&alpha(&polygon)));
            assert_eq!(alpha(&circle), 0.);
        }
    }

    #[test]
    fn radio_waves_requires_the_complete_stroke_controls_and_hashes_their_values() {
        let fresh = instantiate_effect_node(EffectType::RadioWaves).unwrap();
        assert_eq!(fresh.properties.iter().count(), 21);
        let keys = ["profile", "render_quality", "reflection"];
        for missing in 1..8 {
            let mut malformed = fresh.clone();
            for (index, key) in keys.iter().enumerate() {
                if missing & (1 << index) != 0 {
                    malformed
                        .properties
                        .remove_property(&EffectType::RadioWaves.property_path(key))
                        .unwrap();
                }
            }
            let reopened: EffectNode =
                serde_json::from_slice(&serde_json::to_vec(&malformed).unwrap()).unwrap();
            assert!(
                matches!(
                    PreparedEffectProgram::prepare(
                        &[reopened],
                        &[],
                        WorkingColorSpace::LinearRec709
                    ),
                    Err(EffectGraphBuildError::InvalidAuthorState { .. })
                ),
                "accepted missing controls {missing:03b}"
            );
        }
        let evaluate =
            |node: &EffectNode| program(node, TimelineTime::ZERO).evaluate(time(3, 2)).unwrap();
        let graph = evaluate(&fresh);
        let first = waves(&graph)[0].wave.unwrap();
        assert_eq!(
            (first.profile, first.quality, first.reflection),
            (WaveProfile::Square, 4, 0.)
        );
        for (name, value) in [
            ("profile", PropertyValue::Enum("triangle".into())),
            ("render_quality", PropertyValue::Enum("1".into())),
            ("reflection", PropertyValue::Float(0.4)),
        ] {
            let mut edited = fresh.clone();
            set(&mut edited, name, value);
            let changed = evaluate(&edited);
            assert_ne!(graph.semantic_fingerprint(), changed.semantic_fingerprint());
            let reopened = serde_json::from_slice(&serde_json::to_vec(&edited).unwrap()).unwrap();
            assert_eq!(changed.identity(), evaluate(&reopened).identity());
        }
    }

    #[test]
    fn radio_waves_graph_keeps_stroke_and_reflection_birth_semantics() {
        let mut effect = instantiate_effect_node(EffectType::RadioWaves).unwrap();
        set(&mut effect, "profile", PropertyValue::Enum("saw_in".into()));
        set(
            &mut effect,
            "render_quality",
            PropertyValue::Enum("11".into()),
        );
        for (n, value) in [(1, 0.25), (2, 0.75)] {
            key(
                &mut effect,
                "reflection",
                time(n, 1),
                PropertyValue::Float(value),
                InterpolationType::Hold,
            );
        }
        for (capture, expected) in [("birth", [0.25, 0.75]), ("current", [0.75, 0.75])] {
            set(&mut effect, "capture", PropertyValue::Enum(capture.into()));
            let graph = program(&effect, TimelineTime::ZERO).evaluate(time(2, 1)).unwrap();
            let marks = waves(&graph);
            assert_eq!(marks.len(), 2);
            for (p, strength) in marks.iter().zip(expected) {
                let w = p.wave.unwrap();
                assert_eq!(
                    (w.quality, w.profile, w.reflection),
                    (11, WaveProfile::SawIn, strength)
                );
            }
            assert!(crate::lower_effect_graph_to_gpu_pipeline(&graph)
                .unwrap()
                .requires_image_sampling());
        }
    }

    #[test]
    fn radio_waves_freezes_birth_controls_at_nonzero_clip_origin() {
        let origin = time(1, 3);
        let first = origin.checked_add(time(1, 2)).unwrap();
        let second = origin.checked_add(TimelineTime::ONE).unwrap();
        let mut effect = instantiate_effect_node(EffectType::RadioWaves).unwrap();
        for (name, number) in [
            ("frequency", 2.0),
            ("lifespan", 1.0),
            ("velocity", 4.0),
            ("fade_out", 1.0),
            ("start_width", 2.0),
            ("end_width", 6.0),
        ] {
            set(&mut effect, name, PropertyValue::Float(number));
        }
        for (at, speed, position) in [(first, 24.0, [12.0, 8.0]), (second, 64.0, [16.0, 10.0])] {
            key(
                &mut effect,
                "expansion",
                at,
                PropertyValue::Float(speed),
                InterpolationType::Hold,
            );
            key(
                &mut effect,
                "position",
                at,
                PropertyValue::Vec2(Vec2::from_array(position)),
                InterpolationType::Linear,
            );
        }
        let reopened: EffectNode =
            serde_json::from_slice(&serde_json::to_vec(&effect).unwrap()).unwrap();
        let birth = program(&reopened, origin);
        assert!(waves(&birth.evaluate(origin).unwrap()).is_empty());
        let graph = birth.evaluate(second).unwrap();
        let marks = waves(&graph);
        assert_eq!(marks.len(), 2);
        assert_eq!((marks[0].birth, marks[1].birth), (first, second));
        assert_eq!(marks[0].radius, 12.0);
        assert!((marks[0].offset[0]).abs() < 1.0e-6);
        assert_eq!(marks[0].offset[1], 2.0);
        assert_eq!(marks[0].color[3], 0.5);
        assert_eq!(marks[0].wave.unwrap().half_width, 2.0);
        assert_eq!(marks[0].wave.unwrap().position, [12.0, 8.0]);
        assert_eq!(marks[1].wave.unwrap().position, [16.0, 10.0]);
        set(
            &mut effect,
            "capture",
            PropertyValue::Enum("current".into()),
        );
        let graph = program(&effect, origin).evaluate(second).unwrap();
        assert_eq!(waves(&graph)[0].radius, 32.0);
        assert_eq!(waves(&graph)[0].wave.unwrap().position, [12.0, 8.0]);
        let end = first.checked_add(TimelineTime::ONE).unwrap();
        assert_eq!(waves(&birth.evaluate(end).unwrap())[0].birth, second);
    }

    #[test]
    fn radio_waves_rate_integrates_through_a_silent_interval_and_reverse_seek() {
        let mut effect = instantiate_effect_node(EffectType::RadioWaves).unwrap();
        for (at, rate, interpolation) in [
            (TimelineTime::ZERO, 0.0, InterpolationType::Linear),
            (TimelineTime::ONE, 2.0, InterpolationType::Linear),
            (time(3, 2), 0.0, InterpolationType::Hold),
            (time(2, 1), 2.0, InterpolationType::Hold),
        ] {
            key(
                &mut effect,
                "frequency",
                at,
                PropertyValue::Float(rate),
                interpolation,
            );
        }
        let program = program(&effect, TimelineTime::ZERO);
        let births = |at| {
            waves(&program.evaluate(at).unwrap())
                .iter()
                .map(|wave| wave.birth)
                .collect::<Vec<_>>()
        };
        assert!(births(time(3, 4)).is_empty());
        assert_eq!(
            births(time(5, 2)),
            [TimelineTime::ONE, time(3, 2), time(5, 2)]
        );
        assert_eq!(births(time(7, 4)), [TimelineTime::ONE, time(3, 2)]);
        assert_eq!(births(TimelineTime::ONE), [TimelineTime::ONE]);
    }
}
