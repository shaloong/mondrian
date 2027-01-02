use std::sync::Arc;

use mondrian_core::{
    automation::{ParameterUnit, PropertyBag, PropertyValue},
    ParameterId,
};

use super::{
    builtin_parameter_id, define_builtin_property, EffectGraphBuildError, EffectGraphBuilder,
};
use crate::film_damage::{Dirt, FilmDamage, FilmWear, Parameters, Scratch, Vignette, MAX_FIBERS};
use crate::{EffectRenderOp, EffectType};

const BASE: &str = "胶片模糊与偏色";
const VIGNETTE: &str = "胶片暗角";
const DIRT: &str = "胶片污迹";
const WEAR: &str = "胶片纤维与曝光";
const SCRATCH_GROUPS: [&str; 5] = [
    "胶片划痕 1",
    "胶片划痕 2",
    "胶片划痕 3",
    "胶片划痕 4",
    "胶片划痕 5",
];

struct Control {
    key: &'static str,
    label: &'static str,
    default: PropertyValue,
    limits: Option<[f64; 2]>,
}

impl Control {
    const fn scalar(
        key: &'static str,
        label: &'static str,
        default: f32,
        limits: [f64; 2],
    ) -> Self {
        Self {
            key,
            label,
            default: PropertyValue::Float(default),
            limits: Some(limits),
        }
    }

    const fn flag(key: &'static str, label: &'static str, default: bool) -> Self {
        Self {
            key,
            label,
            default: PropertyValue::Bool(default),
            limits: None,
        }
    }

    fn with_scratch_default(&self, index: usize) -> PropertyValue {
        if matches!(self.key, "add" | "enabled" | "moving") {
            PropertyValue::Bool(index == 0)
        } else {
            self.default.clone()
        }
    }

    fn define(
        &self,
        bag: &mut PropertyBag,
        kind: &EffectType,
        key: &str,
        group: &str,
        default: PropertyValue,
    ) {
        let (minimum, maximum, step) = match (&default, self.limits) {
            (PropertyValue::Int(_), Some([min, max])) => (Some(min), Some(max), Some(1.0)),
            (_, Some([min, max])) => (Some(min), Some(max), Some(0.001)),
            (_, None) => (None, None, None),
        };
        define_builtin_property(
            bag, kind, key, group, self.label, default, minimum, maximum, step,
        );
    }
}

const UNIT: [f64; 2] = [0.0, 1.0];
const SIGNED: [f64; 2] = [-1.0, 1.0];
const DEFAULT_WEAR: FilmWear = FilmWear::DEFAULT;
const WEAR_CONTROLS: [Control; 9] = [
    Control {
        key: "wear_seed",
        label: "纤维与曝光种子",
        default: PropertyValue::Int(DEFAULT_WEAR.seed as i64),
        limits: Some([0., 65535.]),
    },
    Control {
        key: "fiber_count",
        label: "纤维数量",
        default: PropertyValue::Int(DEFAULT_WEAR.fiber_count as i64),
        limits: Some([0., MAX_FIBERS as f64]),
    },
    Control::scalar(
        "fiber_length",
        "纤维长度",
        DEFAULT_WEAR.fiber_length,
        [1., 30.],
    ),
    Control::scalar(
        "fiber_width",
        "纤维宽度",
        DEFAULT_WEAR.fiber_width,
        [0.1, 6.],
    ),
    Control::scalar(
        "fiber_opacity",
        "纤维不透明度",
        DEFAULT_WEAR.fiber_opacity,
        UNIT,
    ),
    Control::scalar(
        "edge_exposure",
        "边缘曝光",
        DEFAULT_WEAR.edge_exposure,
        [0., 4.],
    ),
    Control::scalar(
        "edge_width",
        "曝光边缘宽度",
        DEFAULT_WEAR.edge_width,
        [1., 50.],
    ),
    Control::scalar(
        "flicker_stops",
        "全局闪烁幅度",
        DEFAULT_WEAR.flicker_stops,
        [0., 2.],
    ),
    Control::scalar(
        "flicker_hz",
        "全局闪烁频率（Hz）",
        DEFAULT_WEAR.flicker_hz,
        [0., 24.],
    ),
];
const GLOBAL: [(&str, Control); 17] = [
    (BASE, Control::scalar("blur", "胶片模糊", 0.15, UNIT)),
    (
        BASE,
        Control::scalar("temperature", "色温变化", 0.25, SIGNED),
    ),
    (BASE, Control::scalar("tint", "色调变化", -0.1, SIGNED)),
    (VIGNETTE, Control::flag("vignette", "添加暗角", true)),
    (
        VIGNETTE,
        Control::scalar("vignette_focal", "焦点系数", 0.1, UNIT),
    ),
    (
        VIGNETTE,
        Control::scalar("vignette_geometry", "几何系数", 0.25, UNIT),
    ),
    (
        VIGNETTE,
        Control::scalar("vignette_tilt", "倾斜数量", 0.0, UNIT),
    ),
    (
        VIGNETTE,
        Control::scalar("vignette_angle", "倾斜角度", 0.0, [-180.0, 180.0]),
    ),
    (DIRT, Control::flag("dirt", "添加污迹", true)),
    (DIRT, Control::scalar("dirt_red", "污迹颜色 Red", 0.0, UNIT)),
    (
        DIRT,
        Control::scalar("dirt_green", "污迹颜色 Green", 0.0, UNIT),
    ),
    (
        DIRT,
        Control::scalar("dirt_blue", "污迹颜色 Blue", 0.0, UNIT),
    ),
    (DIRT, Control::flag("dirt_changing", "更改污迹", true)),
    (
        DIRT,
        Control::scalar("dirt_density", "污迹密度", 2.0, [0.0, 64.0]),
    ),
    (
        DIRT,
        Control::scalar("dirt_size", "污迹大小", 1.758, [0.0, 10.0]),
    ),
    (DIRT, Control::scalar("dirt_blur", "污迹模糊", 0.245, UNIT)),
    (
        DIRT,
        Control {
            key: "dirt_seed",
            label: "污迹分布",
            default: PropertyValue::Int(5),
            limits: Some([0.0, 65535.0]),
        },
    ),
];
const SCRATCH: [Control; 14] = [
    Control::flag("add", "添加划痕", false),
    Control::flag("enabled", "启用", false),
    Control::scalar("red", "划痕颜色 Red", 0.0, UNIT),
    Control::scalar("green", "划痕颜色 Green", 0.0, UNIT),
    Control::scalar("blue", "划痕颜色 Blue", 0.0, UNIT),
    Control::scalar("position", "划痕位置", 0.159, UNIT),
    Control::scalar("width", "划痕宽度", 0.044, UNIT),
    Control::scalar("strength", "划痕强度", 0.5, UNIT),
    Control::scalar("blur", "划痕模糊", 0.35, UNIT),
    Control::flag("moving", "移动划痕", false),
    Control::scalar("amplitude", "移动幅度", 0.049, UNIT),
    Control::scalar("speed", "移动速度", 0.154, UNIT),
    Control::scalar("randomness", "移动随机性", 0.123, UNIT),
    Control::scalar("flicker", "闪烁速度", 0.7, UNIT),
];

fn scratch_key(index: usize, key: &str) -> String {
    format!("scratch_{}_{key}", index + 1)
}

pub(super) fn define_properties(bag: &mut PropertyBag, kind: &EffectType) {
    for (group, control) in GLOBAL {
        control.define(bag, kind, control.key, group, control.default.clone());
    }
    for control in WEAR_CONTROLS {
        control.define(bag, kind, control.key, WEAR, control.default.clone());
    }
    let [r, g, b, a] = DEFAULT_WEAR.edge_color;
    define_builtin_property(
        bag,
        kind,
        "edge_color",
        WEAR,
        "边缘漏光颜色",
        PropertyValue::Color(mondrian_core::types::Color { r, g, b, a }),
        Some(0.),
        Some(1.),
        None,
    );
    for (index, group) in SCRATCH_GROUPS.into_iter().enumerate() {
        for control in SCRATCH {
            control.define(
                bag,
                kind,
                &scratch_key(index, control.key),
                group,
                control.with_scratch_default(index),
            );
        }
    }
}

fn number(value: PropertyValue) -> f32 {
    match value {
        PropertyValue::Bool(flag) => f32::from(u8::from(flag)),
        PropertyValue::Int(value) => value as f32,
        value => value.as_f32().unwrap_or(f32::NAN),
    }
}

pub(super) fn parameter_unit(key: &str) -> ParameterUnit {
    match key {
        "vignette_angle" => ParameterUnit::Degrees,
        "fiber_width" => ParameterUnit::Pixels,
        "fiber_length" | "edge_width" => ParameterUnit::Percent,
        "fiber_opacity" => ParameterUnit::Normalized,
        "edge_exposure" | "flicker_stops" => ParameterUnit::Stops,
        _ => ParameterUnit::Unitless,
    }
}

pub(super) fn graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let wear =
        WEAR_CONTROLS.map(|control| (builtin_parameter_id(kind, control.key), control.default));
    let edge_color = builtin_parameter_id(kind, "edge_color");
    let global =
        GLOBAL.map(|(_, control)| (builtin_parameter_id(kind, control.key), control.default));
    let scratches: [[(ParameterId, PropertyValue); 14]; 5] = std::array::from_fn(|index| {
        SCRATCH.map(|control| {
            (
                builtin_parameter_id(kind, &scratch_key(index, control.key)),
                control.with_scratch_default(index),
            )
        })
    });
    Arc::new(move |effect, context, graph| {
        let time = context.time;
        let read = |(id, default): &(ParameterId, PropertyValue)| {
            number(effect.evaluate_parameter(id, time).unwrap_or_else(|| default.clone()))
        };
        let [blur, temperature, tint, vignette, focal, geometry, tilt, angle, dirt, r, g, b, changing, density, size, dirt_blur, seed] =
            std::array::from_fn(|i| read(&global[i]));
        let [wear_seed, fiber_count, fiber_length, fiber_width, fiber_opacity, edge_exposure, edge_width, flicker_stops, flicker_hz] =
            std::array::from_fn(|i| read(&wear[i]));
        let Some(PropertyValue::Color(light)) = effect.evaluate_parameter(&edge_color, time) else {
            return Err(EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: "invalid film edge color".into(),
            });
        };
        let scratches = std::array::from_fn(|index| {
            let [group, enabled, r, g, b, position, width, strength, blur, moving, amplitude, speed, randomness, flicker] =
                std::array::from_fn(|i| read(&scratches[index][i]));
            Scratch {
                group: group != 0.0,
                enabled: enabled != 0.0,
                color: [r, g, b],
                position,
                width,
                strength,
                blur,
                moving: moving != 0.0,
                amplitude,
                speed,
                randomness,
                flicker,
            }
        });
        let tick =
            (i128::from(time.numerator()) * 24).div_euclid(i128::from(time.denominator())) as i64;
        let grade = FilmDamage::new(
            Parameters {
                wear: FilmWear {
                    seed: wear_seed as u16,
                    fiber_count: fiber_count as u8,
                    fiber_length,
                    fiber_width,
                    fiber_opacity,
                    edge_exposure,
                    edge_width,
                    edge_color: [light.r, light.g, light.b, light.a],
                    flicker_stops,
                    flicker_hz,
                },
                blur,
                temperature,
                tint,
                vignette: Vignette {
                    enabled: vignette != 0.0,
                    focal,
                    geometry,
                    tilt,
                    angle_degrees: angle,
                },
                dirt: Dirt {
                    enabled: dirt != 0.0,
                    color: [r, g, b],
                    changing: changing != 0.0,
                    density,
                    size,
                    blur: dirt_blur,
                    seed: seed as u16,
                },
                scratches,
            },
            time.to_f64(),
            tick,
            context.working_color_space.luminance_coefficients(),
        )
        .map_err(|reason| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason: reason.to_string(),
        })?;
        if !grade.is_identity() {
            graph.append_unary(EffectRenderOp::FilmDamage { grade: Arc::new(grade) });
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compile_clip_effect_graph, effect_definition, instantiate_effect_node,
        lower_effect_graph_to_gpu_pipeline, EffectExecutionModes, EffectFrameExtent,
        EffectGpuSpatialPass, EffectGpuStage, EffectRasterBounds, EffectRoiPropagation,
    };
    use mondrian_core::{ImageSampling, TimelineTime, WorkingColorSpace};

    #[test]
    fn film_damage_defaults_lower_all_97_controls_to_the_float32_pass() {
        let kind = EffectType::FilmDamage;
        let node = instantiate_effect_node(kind.clone()).unwrap();
        assert_eq!(node.properties.iter().count(), 97);
        let contract = effect_definition(&kind).unwrap().execution_contract();
        assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
        assert_eq!(
            contract.execution_modes,
            EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
        );
        let working = WorkingColorSpace::AcesCg;
        let graph = compile_clip_effect_graph(&[node], &[], TimelineTime::ZERO, working).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        assert!(pipeline.requires_image_sampling());
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::FilmDamage { grade, sampling: None },
            ..
        }] = pipeline.stages()
        else {
            panic!("expected the dedicated Film Damage pass");
        };
        let default = FilmDamage::new(
            Parameters::default(),
            0.0,
            0,
            working.luminance_coefficients(),
        )
        .unwrap();
        let size = EffectFrameExtent::new(19, 17);
        let controls = |grade| {
            crate::film_damage::film_damage_gpu_controls(
                grade,
                size,
                EffectRasterBounds::from_extent(size),
                ImageSampling::UNIT_SQUARE,
            )
            .unwrap()
        };
        assert_eq!(controls(**grade), controls(default));
    }

    #[test]
    fn film_damage_graph_freezes_seeded_curves_colored_edges_and_exposure_frames() {
        let kind = EffectType::FilmDamage;
        let mut node = instantiate_effect_node(kind.clone()).unwrap();
        let set = |node: &mut crate::EffectNode, key: &str, value| {
            node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap()
        };
        for (key, value) in [
            ("dirt", PropertyValue::Bool(false)),
            ("scratch_1_enabled", PropertyValue::Bool(false)),
            ("wear_seed", PropertyValue::Int(45)),
            ("fiber_count", PropertyValue::Int(5)),
            ("fiber_opacity", PropertyValue::Float(0.5)),
            ("fiber_length", PropertyValue::Float(24.)),
            ("fiber_width", PropertyValue::Float(2.)),
            ("edge_exposure", PropertyValue::Float(1.)),
            ("edge_width", PropertyValue::Float(25.)),
            (
                "edge_color",
                PropertyValue::Color(mondrian_core::types::Color {
                    r: 0.75,
                    g: 0.4,
                    b: 0.25,
                    a: 0.5,
                }),
            ),
        ] {
            set(&mut node, key, value);
        }
        let compile = |node: &crate::EffectNode, frame| {
            compile_clip_effect_graph(
                std::slice::from_ref(node),
                &[],
                TimelineTime::new(frame, 24).unwrap(),
                WorkingColorSpace::LinearRec709,
            )
            .unwrap()
        };
        let original = compile(&node, -1);
        assert_eq!(original.identity(), compile(&node, 3).identity());
        let pipeline = lower_effect_graph_to_gpu_pipeline(&original).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::FilmDamage { grade, .. },
            ..
        }] = pipeline.stages()
        else {
            panic!("missing film damage pass")
        };
        let extent = EffectFrameExtent::new(48, 32);
        let packet = crate::film_damage::film_damage_gpu_controls(
            **grade,
            extent,
            EffectRasterBounds::from_extent(extent),
            ImageSampling::UNIT_SQUARE,
        )
        .unwrap();
        assert_eq!(packet[16].map(f32::from_bits), [0.375, 0.2, 0.125, 8.]);
        assert_eq!(f32::from_bits(packet[17][1]), 5.);
        assert_eq!(f32::from_bits(packet[19][2]), 1.);
        assert_eq!(f32::from_bits(packet[19][3]), 0.5);
        assert_eq!(packet[28], [0; 4]);
        set(&mut node, "wear_seed", PropertyValue::Int(55));
        assert_ne!(original.identity(), compile(&node, -1).identity());
        set(&mut node, "flicker_stops", PropertyValue::Float(0.25));
        set(&mut node, "flicker_hz", PropertyValue::Float(12.));
        assert_ne!(compile(&node, -1).identity(), compile(&node, 0).identity());
        let restored: crate::EffectNode =
            serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
        assert_eq!(
            compile(&node, -1).identity(),
            compile(&restored, -1).identity()
        );
    }

    #[test]
    fn film_damage_graph_identity_uses_the_frozen_dirt_tick_and_elides_identity() {
        let kind = EffectType::FilmDamage;
        let mut node = instantiate_effect_node(kind.clone()).unwrap();
        let mut set = |key: &str, value| {
            node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        };
        set("blur", PropertyValue::Float(0.0));
        set("temperature", PropertyValue::Float(0.0));
        set("tint", PropertyValue::Float(0.0));
        set("vignette", PropertyValue::Bool(false));
        set("scratch_1_enabled", PropertyValue::Bool(false));
        let compile = |node: &crate::EffectNode, numerator| {
            compile_clip_effect_graph(
                std::slice::from_ref(node),
                &[],
                TimelineTime::new(numerator, 96).unwrap(),
                WorkingColorSpace::LinearRec709,
            )
            .unwrap()
        };
        assert_eq!(compile(&node, -4).identity(), compile(&node, -1).identity());
        assert_ne!(compile(&node, -1).identity(), compile(&node, 0).identity());
        node.set_static_value_by_parameter(
            &kind.parameter_id("dirt_changing").unwrap(),
            PropertyValue::Bool(false),
        )
        .unwrap();
        assert_eq!(compile(&node, -1).identity(), compile(&node, 0).identity());
        node.set_static_value_by_parameter(
            &kind.parameter_id("dirt").unwrap(),
            PropertyValue::Bool(false),
        )
        .unwrap();
        assert!(compile(&node, 0).graph().is_identity());
    }
}
