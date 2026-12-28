//! Five authored lights and an optional typed bump source.

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectColorDomainContract, EffectGraphBuildError, EffectGraphBuilder,
};
use crate::{
    lighting_effects::{
        BumpChannel, LightParameters, LightType, LightingGrade, LightingParameters,
        SurfaceParameters,
    },
    AuxiliaryRole, AuxiliarySampling, EffectColorDomain, EffectNode, EffectRenderOp, EffectType,
    EffectValueFormat, EffectWorkingPrecision,
};
use glam::Vec2;
use mondrian_core::{
    automation::{ParameterEnumOption, ParameterUnit, PropertyBag, PropertyValue},
    Color, ColorFrameAlpha, ParameterId, TimelineTime, VisualSourceReference,
};
use std::sync::Arc;

const LIGHT_GROUPS: [&str; 5] = ["光照 1", "光照 2", "光照 3", "光照 4", "光照 5"];
const SURFACE: &str = "光照环境";
const MAP: &str = "光照凹凸图";

// Persist stable string keys independent of the shader's numeric light codes.
trait LightingChoice: Copy + 'static {
    const OPTIONS: &'static [Self];
    fn descriptor(self) -> (&'static str, &'static str);
}

impl LightingChoice for LightType {
    const OPTIONS: &'static [Self] = &[Self::None, Self::Directional, Self::Omni, Self::Spotlight];

    fn descriptor(self) -> (&'static str, &'static str) {
        match self {
            Self::None => ("none", "无"),
            Self::Directional => ("directional", "平行光"),
            Self::Omni => ("omni", "全向光"),
            Self::Spotlight => ("spotlight", "聚光灯"),
        }
    }
}

impl LightingChoice for BumpChannel {
    const OPTIONS: &'static [Self] = &[Self::Red, Self::Green, Self::Blue, Self::Alpha];

    fn descriptor(self) -> (&'static str, &'static str) {
        match self {
            Self::Red => ("red", "红色"),
            Self::Green => ("green", "绿色"),
            Self::Blue => ("blue", "蓝色"),
            Self::Alpha => ("alpha", "Alpha"),
        }
    }
}

#[derive(Clone, Copy)]
struct Number<T> {
    name: &'static str,
    label: &'static str,
    bounds: Option<[f64; 2]>,
    read: fn(T) -> f32,
}

const LIGHT_NUMBERS: [Number<LightParameters>; 5] = [
    Number {
        name: "major_radius",
        label: "主要半径",
        bounds: Some([0.0, 100.0]),
        read: |p| p.major_radius,
    },
    Number {
        name: "minor_radius",
        label: "次要半径",
        bounds: Some([0.0, 100.0]),
        read: |p| p.minor_radius,
    },
    Number {
        name: "angle",
        label: "角度",
        bounds: None,
        read: |p| p.angle_degrees,
    },
    Number {
        name: "intensity",
        label: "强度",
        bounds: Some([-100.0, 100.0]),
        read: |p| p.intensity,
    },
    Number {
        name: "focus",
        label: "聚焦",
        bounds: Some([0.0, 100.0]),
        read: |p| p.focus,
    },
];
const SURFACE_NUMBERS: [Number<SurfaceParameters>; 4] = [
    Number {
        name: "ambient_intensity",
        label: "环境光照强度",
        bounds: Some([-100.0, 100.0]),
        read: |p| p.ambient_intensity,
    },
    Number {
        name: "surface_gloss",
        label: "表面光泽",
        bounds: Some([-100.0, 100.0]),
        read: |p| p.gloss,
    },
    Number {
        name: "surface_material",
        label: "表面材质",
        bounds: Some([-100.0, 100.0]),
        read: |p| p.material,
    },
    Number {
        name: "exposure",
        label: "曝光",
        bounds: Some([-100.0, 100.0]),
        read: |p| p.exposure,
    },
];

fn light_key(index: usize, field: &str) -> String {
    format!("light_{}_{field}", index + 1)
}

fn define_menu<T: LightingChoice>(
    bag: &mut PropertyBag,
    kind: &EffectType,
    key: &str,
    group: &str,
    label: &str,
    default: T,
) {
    define_builtin_enum_property(
        bag,
        kind,
        key,
        group,
        label,
        default.descriptor().0,
        T::OPTIONS
            .iter()
            .map(|choice| {
                let (val, label) = choice.descriptor();
                ParameterEnumOption::new(
                    val,
                    label,
                    format!("mondrian.effect.lighting_effects.{key}.{val}"),
                )
            })
            .collect(),
    );
}

fn define_number<T: Copy>(
    bag: &mut PropertyBag,
    kind: &EffectType,
    key: &str,
    group: &str,
    number: Number<T>,
    defaults: T,
) {
    let (min, max) = number.bounds.map_or((None, None), |[min, max]| (Some(min), Some(max)));
    define_builtin_property(
        bag,
        kind,
        key,
        group,
        number.label,
        PropertyValue::Float((number.read)(defaults)),
        min,
        max,
        Some(0.1),
    );
}

fn color_value([r, g, b, a]: [f32; 4]) -> PropertyValue {
    PropertyValue::Color(Color { r, g, b, a })
}

pub(super) fn define_properties(bag: &mut PropertyBag, kind: &EffectType) {
    let defaults = LightingParameters::default();
    for (index, light) in defaults.lights.into_iter().enumerate() {
        let group = LIGHT_GROUPS[index];
        for (key, label, value) in [
            ("enabled", "启用光照", PropertyValue::Bool(light.enabled)),
            ("color", "光照颜色", color_value(light.color)),
            (
                "center",
                "中央",
                PropertyValue::Vec2(Vec2::from_array(light.center)),
            ),
        ] {
            define_builtin_property(
                bag,
                kind,
                &light_key(index, key),
                group,
                label,
                value,
                None,
                None,
                None,
            );
        }
        define_menu(
            bag,
            kind,
            &light_key(index, "type"),
            group,
            "光照类型",
            light.kind,
        );
        for control in LIGHT_NUMBERS {
            define_number(
                bag,
                kind,
                &light_key(index, control.name),
                group,
                control,
                light,
            );
        }
    }
    define_builtin_property(
        bag,
        kind,
        "ambient_color",
        SURFACE,
        "周围光照颜色",
        color_value(defaults.surface.ambient_color),
        None,
        None,
        None,
    );
    for control in SURFACE_NUMBERS {
        define_number(bag, kind, control.name, SURFACE, control, defaults.surface);
    }
    define_builtin_property(
        bag,
        kind,
        "bump_layer",
        MAP,
        "凹凸层",
        PropertyValue::VisualSource(VisualSourceReference::Unbound),
        None,
        None,
        None,
    );
    define_menu(
        bag,
        kind,
        "bump_channel",
        MAP,
        "凹凸通道",
        defaults.bump_channel,
    );
    define_builtin_property(
        bag,
        kind,
        "bump_height",
        MAP,
        "凹凸高度",
        PropertyValue::Float(defaults.surface.bump_height),
        Some(-100.0),
        Some(100.0),
        Some(0.1),
    );
}

pub(super) fn parameter_unit(key: &str) -> ParameterUnit {
    if key.ends_with("_center") {
        return ParameterUnit::Normalized;
    }
    if key.ends_with("_angle") {
        return ParameterUnit::Degrees;
    }
    if key.ends_with("_radius")
        || key.ends_with("_intensity")
        || key.ends_with("_focus")
        || matches!(
            key,
            "surface_gloss" | "surface_material" | "exposure" | "bump_height"
        )
    {
        return ParameterUnit::Percent;
    }
    ParameterUnit::Unitless
}

fn invalid(effect: &EffectNode, reason: impl Into<String>) -> EffectGraphBuildError {
    EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason: reason.into(),
    }
}

fn read_menu<T: LightingChoice>(
    effect: &EffectNode,
    time: TimelineTime,
    id: &ParameterId,
) -> Result<T, EffectGraphBuildError> {
    let chosen = effect.evaluate_enum_parameter(id, time);
    T::OPTIONS
        .iter()
        .copied()
        .find(|choice| Some(choice.descriptor().0) == chosen.as_deref())
        .ok_or_else(|| invalid(effect, format!("invalid Lighting Effects menu {id}")))
}

fn read_color(
    effect: &EffectNode,
    time: TimelineTime,
    id: &ParameterId,
) -> Result<[f32; 4], EffectGraphBuildError> {
    match effect.evaluate_parameter(id, time) {
        Some(PropertyValue::Color(Color { r, g, b, a })) => Ok([r, g, b, a]),
        _ => Err(invalid(
            effect,
            format!("invalid Lighting Effects color {id}"),
        )),
    }
}

struct LightBindings {
    enabled: ParameterId,
    kind: ParameterId,
    center: ParameterId,
    color: ParameterId,
    numbers: [(ParameterId, f32); 5],
}

impl LightBindings {
    fn new(kind: &EffectType, index: usize, defaults: LightParameters) -> Self {
        let id = |field| builtin_parameter_id(kind, &light_key(index, field));
        Self {
            enabled: id("enabled"),
            kind: id("type"),
            center: id("center"),
            color: id("color"),
            numbers: LIGHT_NUMBERS.map(|n| (id(n.name), (n.read)(defaults))),
        }
    }

    fn evaluate(
        &self,
        effect: &EffectNode,
        time: TimelineTime,
    ) -> Result<LightParameters, EffectGraphBuildError> {
        let Some(PropertyValue::Vec2(center)) = effect.evaluate_parameter(&self.center, time)
        else {
            return Err(invalid(
                effect,
                format!("invalid Lighting Effects center {}", self.center),
            ));
        };
        let [major_radius, minor_radius, angle_degrees, intensity, focus] =
            std::array::from_fn(|i| {
                let (id, default) = &self.numbers[i];
                effect.evaluate_f32_parameter(id, time, *default)
            });
        Ok(LightParameters {
            enabled: effect.evaluate_parameter(&self.enabled, time)
                == Some(PropertyValue::Bool(true)),
            kind: read_menu(effect, time, &self.kind)?,
            color: read_color(effect, time, &self.color)?,
            center: center.to_array(),
            major_radius,
            minor_radius,
            angle_degrees,
            intensity,
            focus,
        })
    }
}

pub(super) fn graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let defaults = LightingParameters::default();
    let lights: [LightBindings; 5] =
        std::array::from_fn(|i| LightBindings::new(kind, i, defaults.lights[i]));
    let surface = SURFACE_NUMBERS.map(|n| {
        (
            builtin_parameter_id(kind, n.name),
            (n.read)(defaults.surface),
        )
    });
    let [ambient_color, bump_layer, bump_channel, bump_height] =
        ["ambient_color", "bump_layer", "bump_channel", "bump_height"]
            .map(|key| builtin_parameter_id(kind, key));
    Arc::new(move |effect, context, graph| {
        let time = context.time;
        let mut params = [LightParameters::default(); 5];
        for (value, binding) in params.iter_mut().zip(&lights) {
            *value = binding.evaluate(effect, time)?;
        }
        let [ambient_intensity, gloss, material, exposure] = std::array::from_fn(|i| {
            let (id, default) = &surface[i];
            effect.evaluate_f32_parameter(id, time, *default)
        });
        let grade = LightingGrade::new(LightingParameters {
            lights: params,
            surface: SurfaceParameters {
                ambient_color: read_color(effect, time, &ambient_color)?,
                ambient_intensity,
                gloss,
                material,
                exposure,
                bump_height: effect.evaluate_f32_parameter(
                    &bump_height,
                    time,
                    defaults.surface.bump_height,
                ),
            },
            bump_channel: read_menu(effect, time, &bump_channel)?,
            luminance: context.working_color_space.luminance_coefficients(),
        })
        .map_err(|error| {
            invalid(
                effect,
                format!("invalid Lighting Effects controls: {error:?}"),
            )
        })?;
        if grade.is_identity() {
            return Ok(());
        }
        let op = EffectRenderOp::LightingEffects { grade: Arc::new(grade) };
        let reference = if grade.uses_bump() {
            effect
                .evaluate_visual_source_parameter(&bump_layer)
                .ok_or_else(|| invalid(effect, "invalid Lighting Effects bump layer"))?
        } else {
            VisualSourceReference::Unbound
        };
        if reference == VisualSourceReference::Unbound {
            graph.append_unary(op);
        } else {
            let producer = graph.append_visual_source_input(
                effect,
                &bump_layer,
                EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    ColorFrameAlpha::StraightCoverage,
                ),
                EffectColorDomainContract::SCENE_LINEAR,
            )?;
            let output = graph.add_auxiliary_effect(
                graph.current_output(),
                producer,
                op,
                AuxiliaryRole::Map,
                AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
            );
            graph.set_current_output(output);
        }
        Ok(())
    })
}
