//! Authoring and graph lowering for Advanced Lightning.

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectGraphBuildError, EffectGraphBuilder,
};
use crate::{
    advanced_lightning::{AdvancedLightningGrade, AdvancedLightningParameters, Fractal, Mode},
    EffectNode, EffectRenderOp, EffectType,
};
use glam::Vec2;
use mondrian_core::{
    automation::{ParameterEnumOption, PropertyBag, PropertyValue},
    Color, ParameterId, TimelineTime,
};
use std::sync::Arc;

const BOLT: &str = "高级闪电";
const CORE: &str = "闪电光核";
const GLOW: &str = "闪电辉光";
const PATH: &str = "闪电路径";
const EXPERT: &str = "闪电细节";

type Menu<T> = &'static [(&'static str, &'static str, T)];
const MODES: Menu<Mode> = &[
    ("direction", "定向", Mode::Direction),
    ("strike", "落雷", Mode::Strike),
    ("breaking", "分裂", Mode::Breaking),
    ("bounce", "反弹", Mode::Bounce),
    ("omni", "全向", Mode::Omni),
    ("anywhere", "从各处", Mode::Anywhere),
    ("vertical", "垂直", Mode::Vertical),
    ("two_way_strike", "双向落雷", Mode::TwoWayStrike),
];
const FRACTALS: Menu<Fractal> = &[
    ("linear", "线性", Fractal::Linear),
    ("semi_linear", "半线性", Fractal::SemiLinear),
    ("spline", "样条", Fractal::Spline),
];

#[derive(Clone, Copy)]
struct Scalar {
    key: &'static str,
    group: &'static str,
    label: &'static str,
    limits: (f32, f32),
    step: f64,
    value: fn(AdvancedLightningParameters) -> f32,
}

const SCALARS: [Scalar; 14] = [
    Scalar {
        key: "core_radius",
        group: CORE,
        label: "核心半径",
        limits: (0.0, 40.0),
        step: 0.1,
        value: |p| p.core_radius,
    },
    Scalar {
        key: "core_opacity",
        group: CORE,
        label: "核心不透明度",
        limits: (0.0, 100.0),
        step: 0.1,
        value: |p| p.core_opacity,
    },
    Scalar {
        key: "glow_radius",
        group: GLOW,
        label: "发光半径",
        limits: (1.0, 400.0),
        step: 0.1,
        value: |p| p.glow_radius,
    },
    Scalar {
        key: "glow_opacity",
        group: GLOW,
        label: "发光不透明度",
        limits: (0.0, 100.0),
        step: 0.1,
        value: |p| p.glow_opacity,
    },
    Scalar {
        key: "alpha_obstacle",
        group: PATH,
        label: "Alpha 障碍",
        limits: (-100.0, 100.0),
        step: 0.1,
        value: |p| p.alpha_obstacle,
    },
    Scalar {
        key: "turbulence",
        group: PATH,
        label: "湍流",
        limits: (0.0, 10.0),
        step: 0.1,
        value: |p| p.turbulence,
    },
    Scalar {
        key: "forking",
        group: PATH,
        label: "分叉",
        limits: (0.0, 1.0),
        step: 0.01,
        value: |p| p.fork_density,
    },
    Scalar {
        key: "decay",
        group: PATH,
        label: "衰减",
        limits: (0.0, 100.0),
        step: 0.1,
        value: |p| p.decay,
    },
    Scalar {
        key: "decay_main_core",
        group: PATH,
        label: "主核心衰减",
        limits: (0.0, 1.0),
        step: 0.01,
        value: |p| p.decay_main_core,
    },
    Scalar {
        key: "minimum_fork_distance",
        group: EXPERT,
        label: "最小分叉距离",
        limits: (8.0, 1024.0),
        step: 1.0,
        value: |p| p.minimum_fork_distance,
    },
    Scalar {
        key: "termination_threshold",
        group: EXPERT,
        label: "终止阈值",
        limits: (0.25, 100.0),
        step: 0.1,
        value: |p| p.stop_percent,
    },
    Scalar {
        key: "core_drain",
        group: EXPERT,
        label: "核心消耗",
        limits: (0.0, 100.0),
        step: 0.1,
        value: |p| p.core_drain,
    },
    Scalar {
        key: "fork_strength",
        group: EXPERT,
        label: "分叉强度",
        limits: (0.0, 100.0),
        step: 0.1,
        value: |p| p.fork_strength,
    },
    Scalar {
        key: "fork_variation",
        group: EXPERT,
        label: "分叉变化",
        limits: (0.0, 100.0),
        step: 0.1,
        value: |p| p.fork_variation,
    },
];

fn define_menu<T>(
    bag: &mut PropertyBag,
    kind: &EffectType,
    key: &str,
    group: &str,
    label: &str,
    choices: Menu<T>,
) {
    define_builtin_enum_property(
        bag,
        kind,
        key,
        group,
        label,
        choices[0].0,
        choices
            .iter()
            .map(|(value, label, _)| {
                ParameterEnumOption::new(
                    *value,
                    *label,
                    format!("mondrian.effect.advanced_lightning.{key}.{value}"),
                )
            })
            .collect(),
    );
}

pub(super) fn define_properties(bag: &mut PropertyBag, kind: &EffectType) {
    let p = AdvancedLightningParameters::default();
    define_menu(bag, kind, "mode", BOLT, "闪电类型", MODES);
    define_menu(bag, kind, "fractal", EXPERT, "分形类型", FRACTALS);
    for scalar in SCALARS {
        define_builtin_property(
            bag,
            kind,
            scalar.key,
            scalar.group,
            scalar.label,
            PropertyValue::Float((scalar.value)(p)),
            Some(f64::from(scalar.limits.0)),
            Some(f64::from(scalar.limits.1)),
            Some(scalar.step),
        );
    }
    for (key, group, label, value, minimum, maximum) in [
        (
            "conductivity_state",
            BOLT,
            "传导率状态",
            p.conductivity_state,
            0.0,
            32767.0,
        ),
        ("complexity", EXPERT, "复杂度", p.complexity, 1.0, 10.0),
    ] {
        define_builtin_property(
            bag,
            kind,
            key,
            group,
            label,
            PropertyValue::Int(i64::from(value)),
            Some(minimum),
            Some(maximum),
            Some(1.0),
        );
    }
    let color = |[r, g, b, a]: [f32; 4]| PropertyValue::Color(Color { r, g, b, a });
    for (key, group, label, value) in [
        (
            "origin",
            BOLT,
            "源点",
            PropertyValue::Vec2(Vec2::from_array(p.origin)),
        ),
        (
            "context",
            BOLT,
            "上下文控制",
            PropertyValue::Vec2(Vec2::from_array(p.context)),
        ),
        ("core_color", CORE, "核心颜色", color(p.core_color)),
        ("glow_color", GLOW, "发光颜色", color(p.glow_color)),
        (
            "composite_on_original",
            BOLT,
            "在原始图像上合成",
            PropertyValue::Bool(p.composite_on_original),
        ),
        (
            "main_core_collision_only",
            EXPERT,
            "仅主核心碰撞",
            PropertyValue::Bool(p.main_core_collision_only),
        ),
    ] {
        define_builtin_property(bag, kind, key, group, label, value, None, None, None);
    }
}

fn invalid(effect: &EffectNode, reason: impl Into<String>) -> EffectGraphBuildError {
    EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason: reason.into(),
    }
}

fn read_menu<T: Copy>(
    effect: &EffectNode,
    time: TimelineTime,
    id: &ParameterId,
    choices: Menu<T>,
) -> Result<T, EffectGraphBuildError> {
    let chosen = effect.evaluate_enum_parameter(id, time);
    choices
        .iter()
        .find_map(|&(key, _, value)| (chosen.as_deref() == Some(key)).then_some(value))
        .ok_or_else(|| invalid(effect, format!("invalid Advanced Lightning parameter {id}")))
}

pub(super) fn graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let p = AdvancedLightningParameters::default();
    let numbers =
        SCALARS.map(|control| (builtin_parameter_id(kind, control.key), (control.value)(p)));
    let [mode, fractal, origin, context, conductivity, complexity, core_color, glow_color, composite, main_only] =
        [
            "mode",
            "fractal",
            "origin",
            "context",
            "conductivity_state",
            "complexity",
            "core_color",
            "glow_color",
            "composite_on_original",
            "main_core_collision_only",
        ]
        .map(|key| builtin_parameter_id(kind, key));
    Arc::new(move |effect, build, graph| {
        let time = build.time;
        let [core_radius, core_opacity, glow_radius, glow_opacity, alpha_obstacle, turbulence, fork_density, decay, decay_main_core, minimum_fork_distance, stop_percent, core_drain, fork_strength, fork_variation] =
            std::array::from_fn(|i| {
                let (id, default) = &numbers[i];
                effect.evaluate_f32_parameter(id, time, *default)
            });
        let wrong_value = |id: &ParameterId| {
            invalid(effect, format!("invalid Advanced Lightning parameter {id}"))
        };
        let point = |id: &ParameterId| match effect.evaluate_parameter(id, time) {
            Some(PropertyValue::Vec2(value)) => Ok(value.to_array()),
            _ => Err(wrong_value(id)),
        };
        let rgba = |id: &ParameterId| match effect.evaluate_parameter(id, time) {
            Some(PropertyValue::Color(Color { r, g, b, a })) => Ok([r, g, b, a]),
            _ => Err(wrong_value(id)),
        };
        let integer = |id: &ParameterId| match effect.evaluate_parameter(id, time) {
            Some(PropertyValue::Int(value)) => u32::try_from(value).map_err(|_| wrong_value(id)),
            _ => Err(wrong_value(id)),
        };
        let flag = |id| effect.evaluate_parameter(id, time) == Some(PropertyValue::Bool(true));
        let grade = AdvancedLightningGrade::new(AdvancedLightningParameters {
            mode: read_menu(effect, time, &mode, MODES)?,
            fractal: read_menu(effect, time, &fractal, FRACTALS)?,
            origin: point(&origin)?,
            context: point(&context)?,
            conductivity_state: integer(&conductivity)?,
            complexity: integer(&complexity)?,
            core_color: rgba(&core_color)?,
            glow_color: rgba(&glow_color)?,
            composite_on_original: flag(&composite),
            main_core_collision_only: flag(&main_only),
            core_radius,
            core_opacity,
            glow_radius,
            glow_opacity,
            alpha_obstacle,
            turbulence,
            fork_density,
            decay,
            decay_main_core,
            minimum_fork_distance,
            stop_percent,
            core_drain,
            fork_strength,
            fork_variation,
        })
        .map_err(|error| {
            invalid(
                effect,
                format!("invalid Advanced Lightning controls: {error:?}"),
            )
        })?;
        if !grade.is_identity() {
            graph.append_unary(EffectRenderOp::AdvancedLightning { grade: Arc::new(grade) });
        }
        Ok(())
    })
}
