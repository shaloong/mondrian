//! Texture and environment use the render instant. Only a bound flow map
//! has a replay recipe, with the same frozen controls as procedural motion.
use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectGraphBuildError, PreparedEffectEvaluator,
};
use crate::foam::history::{FlowHistory, FlowProgram, FlowReplay};
use crate::{foam::*, EffectNode, EffectType, MultiSourceEffect};
use mondrian_core::{
    automation::{
        AutomationQueryError, AutomationQueryTime, ParameterEnumOption, ParameterUnit,
        PreparedPropertyQuery, PropertyBag, PropertyValue,
    },
    TimeScale, TimelineTime, TimelineTimeError, VisualSourceReference,
};
use sha2::{Digest, Sha256};
use std::sync::Arc;

const GROUP: &str = "泡沫";
const PORTS: [&str; 3] = ["texture_layer", "environment", "flow_map"];

#[derive(Clone, Copy)]
enum Input {
    Position,
    Toggle,
    Number {
        default: f32,
        range: Option<[f32; 2]>,
        field: fn(&mut Controls) -> &mut f32,
    },
    Choice(fn(&mut PropertyBag, &EffectType, &str, &str)),
    Picture,
}
use Input::*;

struct Menu<T: Copy + PartialEq + 'static> {
    choices: &'static [(&'static str, &'static str, T)],
    initial: T,
}

impl<T: Copy + PartialEq> Menu<T> {
    fn define(&self, bag: &mut PropertyBag, kind: &EffectType, key: &str, label: &str) {
        let initial =
            self.choices.iter().find(|row| row.2 == self.initial).expect("default choice").0;
        let options = self
            .choices
            .iter()
            .map(|&(id, label, _)| {
                ParameterEnumOption::new(id, label, format!("mondrian.effect.foam.{key}.{id}"))
            })
            .collect();
        define_builtin_enum_property(bag, kind, key, GROUP, label, initial, options);
    }
    fn read(&self, node: &EffectNode, key: &'static str) -> Result<T, EvalError> {
        let value = node.evaluate_enum_parameter(
            &builtin_parameter_id(&EffectType::Foam, key),
            TimelineTime::ZERO,
        );
        self.choices
            .iter()
            .find(|row| Some(row.0) == value.as_deref())
            .map(|row| row.2)
            .ok_or(EvalError::Invalid(key))
    }
}

const BLEND: Menu<Blend> = Menu {
    initial: Blend::Over,
    choices: &[
        ("over", "原图上方", Blend::Over),
        ("isolate", "仅泡沫", Blend::Isolate),
        ("add", "加亮", Blend::Add),
    ],
};
const TEXTURE: Menu<Texture> = Menu {
    initial: Texture::Soap,
    choices: &[
        ("pearl", "珍珠", Texture::Pearl),
        ("glass", "玻璃", Texture::Glass),
        ("soap", "皂膜", Texture::Soap),
        ("mist", "雾面", Texture::Mist),
        ("ice", "冰晶", Texture::Ice),
        ("amber", "琥珀", Texture::Amber),
        ("emerald", "翠绿", Texture::Emerald),
        ("sapphire", "蓝宝石", Texture::Sapphire),
        ("copper", "铜色", Texture::Copper),
        ("ink", "墨滴", Texture::Ink),
        ("chalk", "白垩", Texture::Chalk),
        ("neon", "霓虹", Texture::Neon),
        ("opal", "蛋白石", Texture::Opal),
        ("smoke", "烟色", Texture::Smoke),
        ("honey", "蜂蜜", Texture::Honey),
        ("coral", "珊瑚", Texture::Coral),
        ("mercury", "水银", Texture::Mercury),
        ("ring", "空心环", Texture::Ring),
        ("solid", "实心", Texture::Solid),
    ],
};
const ORIENTATION: Menu<Orientation> = Menu {
    initial: Orientation::Fixed,
    choices: &[
        ("fixed", "固定", Orientation::Fixed),
        ("random", "随机", Orientation::Random),
        ("velocity", "随运动", Orientation::Velocity),
    ],
};
const FLOW_FIT: Menu<FlowFit> = Menu {
    initial: FlowFit::Stretch,
    choices: &[
        ("stretch", "拉伸适配", FlowFit::Stretch),
        ("center", "居中原尺寸", FlowFit::Center),
    ],
};
const QUALITY: Menu<Quality> = Menu {
    initial: Quality::Standard,
    choices: &[
        ("standard", "标准", Quality::Standard),
        ("fine", "精细", Quality::Fine),
        ("ultra", "超精细", Quality::Ultra),
    ],
};
const fn scalar(default: f32, min: f32, max: f32, field: fn(&mut Controls) -> &mut f32) -> Input {
    Number { default, range: Some([min, max]), field }
}
const fn angle(default: f32, field: fn(&mut Controls) -> &mut f32) -> Input {
    Number { default, range: None, field }
}

const INPUTS: [(&str, &str, Input); 35] = [
    ("position", "产生点", Position),
    (
        "producer_x",
        "产生 X 大小",
        scalar(0.03, 0., 0.45, |c| &mut c.producer_x),
    ),
    (
        "producer_y",
        "产生 Y 大小",
        scalar(0.03, 0., 0.45, |c| &mut c.producer_y),
    ),
    (
        "producer_angle",
        "产生方向",
        angle(0., |c| &mut c.producer_angle),
    ),
    ("scale_producer", "缩放产生点", Toggle),
    ("rate", "产生速率", scalar(1., 0., 100., |c| &mut c.rate)),
    ("size", "大小", scalar(0.5, 0.04999, 4., |c| &mut c.size)),
    (
        "variation",
        "大小差异",
        scalar(0.5, 0., 4., |c| &mut c.variation),
    ),
    ("life", "寿命", scalar(300., 0., 1000., |c| &mut c.life)),
    (
        "growth",
        "气泡增长速度",
        scalar(0.09999, 0.009995, 1., |c| &mut c.growth),
    ),
    (
        "strength",
        "强度",
        scalar(10., 0., 100., |c| &mut c.strength),
    ),
    ("speed", "初始速度", scalar(0., 0., 10., |c| &mut c.speed)),
    ("direction", "初始方向", angle(0., |c| &mut c.direction)),
    ("wind", "风速", scalar(0.5, 0., 10., |c| &mut c.wind)),
    ("wind_angle", "风向", angle(90., |c| &mut c.wind_angle)),
    (
        "turbulence",
        "湍流",
        scalar(0.5, 0., 2., |c| &mut c.turbulence),
    ),
    (
        "wobble",
        "摇摆量",
        scalar(0.04999, 0., 0.4, |c| &mut c.wobble),
    ),
    (
        "repulsion",
        "排斥力",
        scalar(1., 0., 1., |c| &mut c.repulsion),
    ),
    ("bounce", "弹跳速度", scalar(0., 0., 10., |c| &mut c.bounce)),
    (
        "viscosity",
        "粘度",
        scalar(0.09999, 0., 4., |c| &mut c.viscosity),
    ),
    (
        "stickiness",
        "粘性",
        scalar(0.75, 0., 4., |c| &mut c.stickiness),
    ),
    ("zoom", "缩放", scalar(1., 0.00499, 10., |c| &mut c.zoom)),
    (
        "composite_size",
        "综合大小",
        scalar(1., 0.09999, 50., |c| &mut c.composite_size),
    ),
    (
        "blend",
        "混合模式",
        Choice(|b, t, k, l| BLEND.define(b, t, k, l)),
    ),
    (
        "texture",
        "气泡纹理",
        Choice(|b, t, k, l| TEXTURE.define(b, t, k, l)),
    ),
    ("texture_layer", "气泡纹理图层", Picture),
    (
        "orientation",
        "气泡方向",
        Choice(|b, t, k, l| ORIENTATION.define(b, t, k, l)),
    ),
    ("environment", "环境映射", Picture),
    (
        "reflection",
        "反射强度",
        scalar(0., 0., 1., |c| &mut c.reflection),
    ),
    (
        "reflection_mix",
        "反射融合",
        scalar(0.8, 0., 1., |c| &mut c.reflection_mix),
    ),
    ("flow_map", "流动映射", Picture),
    (
        "contrast",
        "流动映射黑白对比",
        scalar(5., 0., 100., |c| &mut c.contrast),
    ),
    (
        "flow_fit",
        "流动映射匹配",
        Choice(|b, t, k, l| FLOW_FIT.define(b, t, k, l)),
    ),
    (
        "quality",
        "模拟品质",
        Choice(|b, t, k, l| QUALITY.define(b, t, k, l)),
    ),
    ("seed", "随机种子", scalar(1., 0., 16., |c| &mut c.seed)),
];

pub(super) fn parameter_unit(key: &str) -> ParameterUnit {
    match key {
        "position" => ParameterUnit::Pixels,
        "producer_angle" | "direction" | "wind_angle" => ParameterUnit::Degrees,
        "producer_x" | "producer_y" | "growth" | "wobble" | "repulsion" | "reflection"
        | "reflection_mix" => ParameterUnit::Normalized,
        _ => ParameterUnit::Unitless,
    }
}
pub(super) fn define_properties(bag: &mut PropertyBag, kind: &EffectType) {
    for (key, label, input) in INPUTS {
        let (value, range, step) = match input {
            Position => (PropertyValue::Vec2(glam::Vec2::splat(128.)), None, None),
            Toggle => (PropertyValue::Bool(true), None, None),
            Picture => (
                PropertyValue::VisualSource(VisualSourceReference::Unbound),
                None,
                None,
            ),
            Number { default, range, .. } => (
                PropertyValue::Float(default),
                range,
                Some(match key {
                    "producer_x" | "producer_y" | "wobble" | "growth" => 0.001,
                    "life" | "seed" => 1.,
                    _ => 0.01,
                }),
            ),
            Choice(define) => {
                define(bag, kind, key, label);
                continue;
            }
        };
        define_builtin_property(
            bag,
            kind,
            key,
            GROUP,
            label,
            value,
            range.map(|r| f64::from(r[0])),
            range.map(|r| f64::from(r[1])),
            step,
        );
    }
}

#[derive(Debug, thiserror::Error)]
enum EvalError {
    #[error("invalid foam parameter {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Query(#[from] AutomationQueryError),
    #[error(transparent)]
    Time(#[from] TimelineTimeError),
    #[error(transparent)]
    Simulation(#[from] FoamError),
}
fn invalid(node: &EffectNode, e: EvalError) -> EffectGraphBuildError {
    EffectGraphBuildError::InvalidAuthorState {
        effect_key: node.effect_type.key(),
        effect_id: node.id,
        reason: e.to_string(),
    }
}

fn appearance(node: &EffectNode) -> Result<Appearance, EvalError> {
    Ok(Appearance {
        blend: BLEND.read(node, "blend")?,
        texture: TEXTURE.read(node, "texture")?,
        orientation: ORIENTATION.read(node, "orientation")?,
        flow_fit: FLOW_FIT.read(node, "flow_fit")?,
        quality: QUALITY.read(node, "quality")?,
    })
}

struct ControlCurves {
    base: Controls,
    animated: Vec<(&'static str, Input, PreparedPropertyQuery)>,
}
impl ControlCurves {
    fn assign(
        out: &mut Controls,
        key: &'static str,
        input: Input,
        value: PropertyValue,
    ) -> Result<(), EvalError> {
        match (input, value) {
            (Position, PropertyValue::Vec2(p)) if p.is_finite() => out.position = p,
            (Toggle, PropertyValue::Bool(v)) => out.scale_producer = v,
            (Number { range, field, .. }, PropertyValue::Float(v))
                if v.is_finite() && range.is_none_or(|[lo, hi]| (lo..=hi).contains(&v)) =>
            {
                *field(out) = v
            }
            _ => return Err(EvalError::Invalid(key)),
        }
        Ok(())
    }
    fn new(node: &EffectNode) -> Result<Self, EvalError> {
        let mut result = Self { base: Controls::default(), animated: Vec::new() };
        for (key, _, input) in INPUTS {
            if matches!(input, Choice(_) | Picture) {
                continue;
            }
            let id = builtin_parameter_id(&EffectType::Foam, key);
            let property = node
                .properties
                .iter()
                .map(|(_, p)| p)
                .find(|p| p.descriptor.parameter_id() == &id)
                .ok_or(EvalError::Invalid(key))?;
            let query = PreparedPropertyQuery::prepare(property, TimeScale::ONE)?;
            if query.key_times().is_empty() {
                Self::assign(
                    &mut result.base,
                    key,
                    input,
                    query.evaluate(AutomationQueryTime::new(0.)?)?,
                )?;
            } else {
                result.animated.push((key, input, query));
            }
        }
        Ok(result)
    }
    fn evaluate(&self, time: TimelineTime) -> Result<Controls, EvalError> {
        let mut c = self.base;
        if !self.animated.is_empty() {
            let at = AutomationQueryTime::new(time.to_f64())?;
            for (key, input, query) in &self.animated {
                Self::assign(&mut c, key, *input, query.evaluate(at)?)?;
            }
        }
        Ok(c)
    }
}

pub(super) fn prepare(node: &EffectNode) -> Result<PreparedEffectEvaluator, EffectGraphBuildError> {
    let appearance = appearance(node).map_err(|e| invalid(node, e))?;
    let curves = Arc::new(ControlCurves::new(node).map_err(|e| invalid(node, e))?);
    let bank = Cache::new(2 * 1024 * 1024);
    let curve_bytes = size_of::<ControlCurves>()
        + size_of::<[usize; 2]>()
        + curves.animated.capacity() * size_of::<(&str, Input, PreparedPropertyQuery)>()
        + curves
            .animated
            .iter()
            .map(|(_, _, q)| q.retained_bytes_estimate())
            .sum::<usize>();
    let ports = PORTS.map(|key| builtin_parameter_id(&EffectType::Foam, key));
    let flow = if node
        .evaluate_visual_source_parameter(&ports[2])
        .is_some_and(|reference| reference != VisualSourceReference::Unbound)
    {
        let mut digest = Sha256::new();
        digest.update(b"mondrian.foam-flow.v1");
        for (key, _, input) in INPUTS {
            if matches!(input, Picture | Choice(_)) {
                continue;
            }
            let id = builtin_parameter_id(&EffectType::Foam, key);
            let property = node
                .properties
                .iter()
                .map(|(_, p)| p)
                .find(|p| p.descriptor.parameter_id() == &id)
                .ok_or_else(|| invalid(node, EvalError::Invalid(key)))?;
            let payload = serde_json::to_vec(&(property.static_value(), property.channels()))
                .map_err(|_| invalid(node, EvalError::Invalid(key)))?;
            digest.update((payload.len() as u64).to_le_bytes());
            digest.update(payload);
        }
        let frozen = curves.clone();
        Some(Arc::new(FlowProgram::new(
            move |time| frozen.evaluate(time).map_err(|e| e.to_string()),
            digest.finalize().into(),
            curve_bytes,
        )))
    } else {
        None
    };
    let retained = bank.capacity_bytes()
        + curve_bytes
        + flow.as_ref().map_or(0, |p| p.bank_bytes() + size_of::<[usize; 2]>());
    Ok(
        PreparedEffectEvaluator::new(Arc::new(move |effect, context, graph| {
            let env = Environment {
                origin: context
                    .frame_context
                    .map_or(TimelineTime::ZERO, |f| f.available_range().start),
                geometry: context.frame_context.map(|f| f.project_geometry()),
            };
            let mut grade = simulate(
                &bank,
                env,
                context.time,
                appearance,
                context.working_color_space.luminance_coefficients(),
                |t| curves.evaluate(t),
            )
            .map_err(|e| invalid(effect, e))?;
            if let Some(program) = &flow {
                grade.history = FlowHistory::Pending(Arc::new(FlowReplay {
                    env,
                    now: context.time,
                    program: program.clone(),
                }));
            }
            let op = MultiSourceEffect::Foam(Arc::new(grade));
            let sources = super::visual_source_ports(graph, effect, &op, ports.each_ref())?;
            graph.append_multi_source(op, sources);
            Ok(())
        }))
        .with_retained_resource_bytes(retained),
    )
}

#[cfg(test)]
mod tests;
