//! Prepare automation once. Each replay reads the original curve at each
//! simulation tick, including after a reverse seek.
use super::*;
use crate::wave_world::history::{TerrainHistory, TerrainReplay, TerrainStep};
use crate::wave_world::{
    solve::{Basin, Driver, Forces, SurfaceModel, HZ},
    WaveError, WaveWorldGrade,
};
use mondrian_core::{
    automation::{AutomationQueryTime, ParameterEnumOption, PreparedPropertyQuery},
    TimeScale, TimelineTime, VisualSourceReference,
};
use sha2::{Digest, Sha256};

pub(super) static WAVE_WORLD: Builtin = Builtin {
    define,
    factory: Factory::Prepared(|_| Arc::new(|effect, _, _| prepare(effect))),
};

const GROUP: &str = "波形环境";

fn define(properties: &mut PropertyBag, kind: &EffectType) {
    for (key, label, default, min, max) in [
        ("yaw", "水平旋转", 12f32, None, None),
        ("pitch", "垂直旋转", 20f32, None, None),
        (
            "vertical_scale",
            "垂直缩放",
            0.5f32,
            Some(0f32 as f64),
            Some(1f32 as f64),
        ),
        (
            "brightness",
            "亮度",
            0.5f32,
            Some(-5f32 as f64),
            Some(5f32 as f64),
        ),
        (
            "contrast",
            "对比度",
            0.25f32,
            Some(0f32 as f64),
            Some(2f32 as f64),
        ),
        (
            "gamma",
            "灰度系数调整",
            1f32,
            Some(0.3f32 as f64),
            Some(3f32 as f64),
        ),
        (
            "transparency",
            "透明度",
            0.009995f32,
            Some(0f32 as f64),
            Some(1f32 as f64),
        ),
        (
            "resolution",
            "网格分辨率",
            40f32,
            Some(10f32 as f64),
            Some(1000f32 as f64),
        ),
        (
            "downsample",
            "网格分辨率降低采样",
            1f32,
            Some(0f32 as f64),
            Some(1f32 as f64),
        ),
        (
            "speed",
            "波形速度",
            0.5f32,
            Some(0.009995f32 as f64),
            Some(10f32 as f64),
        ),
        (
            "damping",
            "阻尼",
            0.009995f32,
            Some(0f32 as f64),
            Some(1f32 as f64),
        ),
        (
            "edges",
            "反射边缘",
            1f32,
            Some(1f32 as f64),
            Some(16f32 as f64),
        ),
        (
            "preroll",
            "预滚动（秒）",
            0f32,
            Some(0f32 as f64),
            Some(60f32 as f64),
        ),
        (
            "steepness",
            "陡度",
            0.25f32,
            Some(0f32 as f64),
            Some(1f32 as f64),
        ),
        (
            "height",
            "高度",
            0.3f32,
            Some(0f32 as f64),
            Some(1f32 as f64),
        ),
        (
            "wave_strength",
            "波形强度",
            0f32,
            Some(0f32 as f64),
            Some(1f32 as f64),
        ),
        (
            "source_1_length",
            "造波器 1·高度/长度",
            0.09999f32,
            Some(0.0009918f32 as f64),
            Some(100f32 as f64),
        ),
        (
            "source_1_width",
            "造波器 1·宽度",
            0.09999f32,
            Some(0.0009918f32 as f64),
            Some(100f32 as f64),
        ),
        ("source_1_angle", "造波器 1·角度", 0f32, None, None),
        (
            "source_1_amplitude",
            "造波器 1·振幅",
            0.5f32,
            Some(0f32 as f64),
            Some(5f32 as f64),
        ),
        (
            "source_1_frequency",
            "造波器 1·频率",
            1f32,
            Some(0f32 as f64),
            Some(20f32 as f64),
        ),
        ("source_1_phase", "造波器 1·相位", 0f32, None, None),
        (
            "source_2_length",
            "造波器 2·高度/长度",
            0.5f32,
            Some(0.0009918f32 as f64),
            Some(100f32 as f64),
        ),
        (
            "source_2_width",
            "造波器 2·宽度",
            0.5f32,
            Some(0.0009918f32 as f64),
            Some(100f32 as f64),
        ),
        ("source_2_angle", "造波器 2·角度", 0f32, None, None),
        (
            "source_2_amplitude",
            "造波器 2·振幅",
            0f32,
            Some(0f32 as f64),
            Some(5f32 as f64),
        ),
        (
            "source_2_frequency",
            "造波器 2·频率",
            1f32,
            Some(0f32 as f64),
            Some(20f32 as f64),
        ),
        ("source_2_phase", "造波器 2·相位", 0f32, None, None),
    ] {
        let step = match key {
            "edges" | "resolution" => Some(1.),
            _ => None,
        };
        define_builtin_property(
            properties,
            kind,
            key,
            GROUP,
            label,
            PropertyValue::Float(default),
            min,
            max,
            step,
        );
    }
    for (key, label, options) in [
        (
            "view",
            "渲染采光井作为",
            [("height", "高度图"), ("light", "光照")],
        ),
        (
            "source_1_type",
            "造波器 1·类型",
            [("point", "点源"), ("line", "线源")],
        ),
        (
            "source_2_type",
            "造波器 2·类型",
            [("point", "点源"), ("line", "线源")],
        ),
    ] {
        define_builtin_enum_property(
            properties,
            kind,
            key,
            GROUP,
            label,
            options[0].0,
            options
                .into_iter()
                .map(|(value, name)| {
                    ParameterEnumOption::new(
                        value,
                        name,
                        format!("mondrian.effect.wave_world.{key}.{value}"),
                    )
                })
                .collect(),
        );
    }
    for (key, label) in [
        ("source_1_position", "造波器 1·位置"),
        ("source_2_position", "造波器 2·位置"),
    ] {
        define_builtin_property(
            properties,
            kind,
            key,
            GROUP,
            label,
            PropertyValue::Vec2(glam::Vec2::splat(128.)),
            None,
            None,
            None,
        );
    }
    define_builtin_property(
        properties,
        kind,
        "ground",
        GROUP,
        "地面",
        PropertyValue::VisualSource(VisualSourceReference::Unbound),
        None,
        None,
        None,
    );
}

type Curves = std::collections::BTreeMap<&'static str, PreparedPropertyQuery>;

struct WaveProgram {
    curves: Arc<Curves>,
    model: Arc<SurfaceModel>,
    digest: [u8; 32],
    retained_bytes: usize,
}

struct Sample<'a> {
    curves: &'a Curves,
    time: AutomationQueryTime,
}
impl Sample<'_> {
    fn value(&self, key: &'static str) -> Result<PropertyValue, WaveError> {
        let q = self.curves.get(key).ok_or(WaveError::Parameter(key))?;
        Ok(q.evaluate(self.time)?)
    }
    fn number(&self, key: &'static str) -> Result<f32, WaveError> {
        self.value(key)?
            .as_f32()
            .filter(|v| v.is_finite())
            .ok_or(WaveError::Parameter(key))
    }
    fn option(&self, key: &'static str, a: &str, b: &str) -> Result<bool, WaveError> {
        match self.value(key)? {
            PropertyValue::Enum(k) if k.as_str() == a => Ok(false),
            PropertyValue::Enum(k) if k.as_str() == b => Ok(true),
            _ => Err(WaveError::Parameter(key)),
        }
    }
    fn driver(&self, keys: [&'static str; 8], size: [u32; 2]) -> Result<Driver, WaveError> {
        let [kind, position, length, width, angle, amplitude, frequency, phase] = keys;
        let PropertyValue::Vec2(p) = self.value(position)? else {
            return Err(WaveError::Parameter(position));
        };
        if !p.is_finite() {
            return Err(WaveError::Parameter(position));
        }
        Ok(Driver {
            line: self.option(kind, "point", "line")?,
            center: [p.x / size[0] as f32, p.y / size[1] as f32],
            scale: [self.number(width)?, self.number(length)?],
            angle: self.number(angle)?.rem_euclid(360.),
            amplitude: self.number(amplitude)?,
            frequency: self.number(frequency)?,
            phase: self.number(phase)?,
        })
    }
    fn forces(&self, size: [u32; 2]) -> Result<Forces, WaveError> {
        Ok(Forces {
            speed: self.number("speed")?,
            damping: self.number("damping")?,
            absorbing: (self.number("edges")?.round() as u8).saturating_sub(1),
            drivers: [
                self.driver(
                    [
                        "source_1_type",
                        "source_1_position",
                        "source_1_length",
                        "source_1_width",
                        "source_1_angle",
                        "source_1_amplitude",
                        "source_1_frequency",
                        "source_1_phase",
                    ],
                    size,
                )?,
                self.driver(
                    [
                        "source_2_type",
                        "source_2_position",
                        "source_2_length",
                        "source_2_width",
                        "source_2_angle",
                        "source_2_amplitude",
                        "source_2_frequency",
                        "source_2_phase",
                    ],
                    size,
                )?,
            ],
        })
    }
}

fn evaluate(
    program: &WaveProgram,
    dynamic: bool,
    context: crate::EffectEvalContext,
) -> Result<WaveWorldGrade, WaveError> {
    let curves = program.curves.as_ref();
    let at = |time: TimelineTime| -> Result<Sample<'_>, WaveError> {
        Ok(Sample {
            curves,
            time: AutomationQueryTime::new(time.to_f64())?,
        })
    };
    let sample = at(context.time)?;
    let (origin, dimensions) =
        context.frame_context.map_or((TimelineTime::ZERO, [256, 256]), |frame| {
            let geometry = frame.project_geometry();
            (
                frame.available_range().start,
                [geometry.width(), geometry.height()],
            )
        });
    let side =
        (sample.number("resolution")? * sample.number("downsample")?).round().max(2.) as usize;
    let preroll = (sample.number("preroll")? * HZ as f32).round() as i64;
    let basin = Basin { origin, dimensions, side, preroll };
    let heights = program
        .model
        .surface(basin, context.time, |time| at(time)?.forces(dimensions))?;
    let (ax, az) = sample.number("yaw")?.rem_euclid(360.).to_radians().sin_cos();
    let (ay, tilt) = sample.number("pitch")?.rem_euclid(360.).to_radians().sin_cos();
    let scale = if sample.option("view", "height", "light")? {
        sample.number("vertical_scale")?
    } else {
        -1.
    };
    let [r, g, b] = context.working_color_space.luminance_coefficients();
    let mut grade = WaveWorldGrade::new(
        heights,
        [
            [
                side as f32,
                sample.number("brightness")?,
                sample.number("contrast")?,
                sample.number("gamma")?.recip(),
            ],
            [ax * tilt, ay, az * tilt, scale],
            [
                sample.number("steepness")?,
                sample.number("height")?,
                sample.number("wave_strength")?,
                sample.number("transparency")?,
            ],
            [r, g, b, 0.],
        ],
    );
    if dynamic {
        let curves = program.curves.clone();
        grade.history = TerrainHistory::Pending(Arc::new(TerrainReplay {
            basin,
            now: context.time,
            model: program.model.clone(),
            control_digest: program.digest,
            retained_bytes: program.retained_bytes,
            controls: Arc::new(move |time| {
                let sample = Sample {
                    curves: &curves,
                    time: AutomationQueryTime::new(time.to_f64())?,
                };
                Ok(TerrainStep {
                    forces: sample.forces(dimensions)?,
                    steepness: sample.number("steepness")?,
                    height: sample.number("height")?,
                    strength: sample.number("wave_strength")?,
                })
            }),
        }));
    }
    Ok(grade)
}

fn invalid(effect: &EffectNode, error: WaveError) -> EffectGraphBuildError {
    EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason: error.to_string(),
    }
}
fn prepare(effect: &EffectNode) -> Result<PreparedEffectEvaluator, EffectGraphBuildError> {
    let mut curves = Curves::new();
    let mut digest = Sha256::new();
    digest.update(b"mondrian.wave-terrain.v1");
    let ground = builtin_parameter_id(&EffectType::WaveWorld, "ground");
    for key in [
        "yaw",
        "pitch",
        "vertical_scale",
        "brightness",
        "contrast",
        "gamma",
        "view",
        "transparency",
        "resolution",
        "downsample",
        "speed",
        "damping",
        "edges",
        "preroll",
        "steepness",
        "height",
        "wave_strength",
        "source_1_type",
        "source_1_position",
        "source_1_length",
        "source_1_width",
        "source_1_angle",
        "source_1_amplitude",
        "source_1_frequency",
        "source_1_phase",
        "source_2_type",
        "source_2_position",
        "source_2_length",
        "source_2_width",
        "source_2_angle",
        "source_2_amplitude",
        "source_2_frequency",
        "source_2_phase",
    ] {
        let id = builtin_parameter_id(&EffectType::WaveWorld, key);
        let property = effect
            .properties
            .iter()
            .map(|(_, p)| p)
            .find(|p| p.descriptor.parameter_id() == &id)
            .ok_or_else(|| invalid(effect, WaveError::Parameter(key)))?;
        curves.insert(
            key,
            PreparedPropertyQuery::prepare(property, TimeScale::ONE)
                .map_err(|e| invalid(effect, e.into()))?,
        );
        let payload = serde_json::to_vec(&(property.static_value(), property.channels()))
            .map_err(|_| invalid(effect, WaveError::Parameter(key)))?;
        digest.update((payload.len() as u64).to_le_bytes());
        digest.update(payload);
    }
    let model = SurfaceModel::new();
    let retained = model.retained_bytes()
        + curves
            .values()
            .map(PreparedPropertyQuery::retained_bytes_estimate)
            .sum::<usize>();
    let program = WaveProgram {
        curves: Arc::new(curves),
        model: Arc::new(model),
        digest: digest.finalize().into(),
        retained_bytes: retained,
    };
    Ok(
        PreparedEffectEvaluator::new(Arc::new(move |effect, context, graph| {
            let dynamic = effect
                .evaluate_visual_source_parameter(&ground)
                .is_some_and(|v| v != VisualSourceReference::Unbound);
            let grade = evaluate(&program, dynamic, context).map_err(|e| invalid(effect, e))?;
            let op = crate::MultiSourceEffect::WaveWorld(Arc::new(grade));
            let inputs = super::super::visual_source_ports(graph, effect, &op, [&ground])?;
            graph.append_multi_source(op, inputs);
            Ok(())
        }))
        .with_retained_resource_bytes(retained),
    )
}

#[cfg(test)]
mod tests;
