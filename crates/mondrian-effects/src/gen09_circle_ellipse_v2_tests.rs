//! GEN-09 Circle & Ellipse v2 additive dialect: schema, frozen legacy, hashes,
//! CPU graph execution and GPU lowering.
//!
//! The v2 contract is a disclosed clean-room Mondrian product contract:
//! homothetic ellipse levels measured along the centre ray, fixed 0.5 px AA
//! half-width, a five-mode Edge menu and a Contextual Slider that is pixels in
//! `edge_radius`/`thickness` and percent of the X semi-axis in the scaled
//! modes. It is not an Adobe pixel-parity claim.

use std::collections::HashMap;
use std::hash::{Hash as _, Hasher};

use crate::{
    apply_compiled_effect_graph, apply_compiled_effect_graph_rgba_f32, build_effect_render_graph,
    compile_clip_effect_graph, compiled_effect_graph_supports_rgba_f32, effect_definition,
    lower_effect_graph_to_gpu_plan, EffectFloatFrameView, EffectFrameExtent, EffectGpuPointOp,
    EffectGraphBuildError, EffectGraphNodeKind, EffectNode, EffectNodeExt, EffectProcessingBackend,
    EffectRenderGraph, EffectRenderOp, EffectRoiPropagation, EffectType, EffectValueFormat,
    EffectWorkingPrecision,
};
use mondrian_core::{
    automation::Keyframe, Color, ColorFrameAlpha, ImageSampling, ParameterUnit, PropertyValue,
    PropertyValueType, TimelineTime, WorkingColorSpace,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;
const WIDTH: u32 = 96;
const HEIGHT: u32 = 72;

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("time")
}
fn path(p: &str) -> String {
    EffectType::CircleEllipse.property_path(p)
}
fn id(p: &str) -> mondrian_core::ParameterId {
    EffectType::CircleEllipse.parameter_id(p).expect("param id")
}
fn float(value: f32) -> PropertyValue {
    PropertyValue::Float(value)
}
fn enum_value(key: &str) -> PropertyValue {
    PropertyValue::Enum(key.to_owned())
}
fn point(x: f32, y: f32) -> PropertyValue {
    PropertyValue::Vec2(glam::Vec2::new(x, y))
}
fn color(r: f32, g: f32, b: f32) -> PropertyValue {
    PropertyValue::Color(Color { r, g, b, a: 1.0 })
}

fn v2_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::CircleEllipse);
    for (p, v) in params {
        effect.set_static_value_by_parameter(&id(p), v.clone()).expect("set v2 param");
    }
    effect
}

fn legacy_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::CircleEllipse);
    effect.properties = crate::effect::legacy_circle_ellipse_properties();
    for (p, v) in params {
        effect
            .set_static_value_by_parameter(&id(p), v.clone())
            .expect("set legacy param");
    }
    effect
}

fn remove(effect: &EffectNode, p: &str) -> EffectNode {
    let mut v = serde_json::to_value(effect).unwrap();
    let bag = v
        .get_mut("properties")
        .unwrap()
        .get_mut("properties")
        .unwrap()
        .as_object_mut()
        .unwrap();
    assert!(bag.remove(&path(p)).is_some(), "missing {p}");
    serde_json::from_value(v).unwrap()
}

fn replace(effect: &EffectNode, p: &str, value: serde_json::Value) -> EffectNode {
    let mut v = serde_json::to_value(effect).unwrap();
    let prop = v
        .get_mut("properties")
        .unwrap()
        .get_mut("properties")
        .unwrap()
        .get_mut(path(p))
        .unwrap()
        .as_object_mut()
        .unwrap();
    prop.insert("static_value".into(), value);
    serde_json::from_value(v).unwrap()
}

fn copy_property(target: &EffectNode, donor: &EffectNode, p: &str) -> EffectNode {
    let donor_json = serde_json::to_value(donor).unwrap();
    let prop = donor_json["properties"]["properties"][path(p)].clone();
    let mut v = serde_json::to_value(target).unwrap();
    v["properties"]["properties"].as_object_mut().unwrap().insert(path(p), prop);
    serde_json::from_value(v).unwrap()
}

fn build(effect: &EffectNode) -> Result<EffectRenderGraph, EffectGraphBuildError> {
    build_effect_render_graph(std::slice::from_ref(effect), tt(0), WS)
}

fn build_at(effect: &EffectNode, time: TimelineTime) -> EffectRenderGraph {
    build_effect_render_graph(std::slice::from_ref(effect), time, WS).expect("build at time")
}

fn v2_grade(graph: &EffectRenderGraph) -> crate::CircleEllipseV2Grade {
    graph
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::CircleEllipseV2 { grade },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::CircleEllipseV2 { grade },
                ..
            } => Some(*grade),
            _ => None,
        })
        .expect("v2 circle ellipse grade")
}

fn legacy_grade(graph: &EffectRenderGraph) -> crate::CircleEllipseGrade {
    graph
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::CircleEllipse { grade },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::CircleEllipse { grade },
                ..
            } => Some(*grade),
            _ => None,
        })
        .expect("legacy circle ellipse grade")
}

fn node_grade(effect: &EffectNode) -> crate::CircleEllipseV2Grade {
    v2_grade(&build(effect).expect("v2 node compiles"))
}

/// Recorder for the exact bytes written by `hash_signature`.
#[derive(Default)]
struct RecordingHasher {
    bytes: Vec<u8>,
}

impl Hasher for RecordingHasher {
    fn finish(&self) -> u64 {
        0
    }
    fn write(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }
}

fn hash_tag(op: &EffectRenderOp) -> u8 {
    let mut hasher = RecordingHasher::default();
    op.hash_signature(&mut hasher);
    *hasher.bytes.first().expect("hash tag byte")
}

fn shape_tag(op: &EffectRenderOp) -> u8 {
    crate::heterogeneous_execution::effect_operation_shape_tag(op)
}

fn signature(effect: &EffectNode) -> u64 {
    compile_clip_effect_graph(std::slice::from_ref(effect), &[], tt(0), WS)
        .expect("compile")
        .signature_hash()
}

fn invalid(error: &EffectGraphBuildError, needle: &str) {
    match error {
        EffectGraphBuildError::InvalidAuthorState { reason, .. } => assert!(
            reason.to_ascii_lowercase().contains(&needle.to_ascii_lowercase()),
            "reason {reason:?} should mention {needle:?}"
        ),
        other => panic!("expected InvalidAuthorState mentioning {needle:?}, got {other:?}"),
    }
}

fn run_frame(
    effect: &EffectNode,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
    time: TimelineTime,
) -> Vec<[f32; 4]> {
    let compiled = compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, WS)
        .expect("compile run");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    let view = EffectFloatFrameView::new(
        EffectFrameExtent::new(width, height),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            crate::EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        pixels,
    );
    apply_compiled_effect_graph_rgba_f32(view, &compiled, 0)
        .expect("execute")
        .pixels()
        .to_vec()
}

fn base_frame(width: u32, height: u32) -> Vec<[f32; 4]> {
    let mut pixels = Vec::with_capacity((width * height) as usize);
    for row in 0..height {
        for column in 0..width {
            let u = column as f32 / (width - 1) as f32;
            let v = row as f32 / (height - 1) as f32;
            pixels.push([0.2 + 0.3 * u, 0.3 + 0.2 * v, 0.4, 0.5]);
        }
    }
    pixels
}

fn assert_pixels_close(actual: &[[f32; 4]], expected: &[[f32; 4]], tolerance: f32, label: &str) {
    assert_eq!(actual.len(), expected.len(), "{label}: length");
    for (index, (a, e)) in actual.iter().zip(expected).enumerate() {
        for channel in 0..4 {
            assert!(
                (a[channel] - e[channel]).abs() <= tolerance,
                "{label}: pixel {index} channel {channel}: expected {e:?}, got {a:?}"
            );
        }
    }
}

#[test]
fn fresh_v2_schema_has_eleven_controls_options_units_and_ranges() {
    let effect = v2_node(&[]);
    let props: HashMap<String, _> = effect
        .properties
        .iter()
        .map(|(_, p)| {
            (
                p.descriptor.schema.parameter_id.as_str().rsplit('.').next().unwrap().to_owned(),
                p.descriptor.clone(),
            )
        })
        .collect();
    assert_eq!(props.len(), 11);
    let mut ordered = effect.properties.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|(_, p)| p.descriptor.ui_metadata.display_order.unwrap_or(u32::MAX));
    let names: Vec<_> = ordered
        .iter()
        .map(|(_, p)| {
            p.descriptor.schema.parameter_id.as_str().rsplit('.').next().unwrap().to_owned()
        })
        .collect();
    assert_eq!(
        names,
        [
            "center",
            "radius",
            "radius_y",
            "edge_mode",
            "context_slider",
            "feather_outer",
            "feather_inner",
            "invert",
            "color",
            "opacity",
            "blend_mode",
        ]
    );
    let expected_units = [
        ("center", ParameterUnit::Pixels, "中心"),
        ("radius", ParameterUnit::Pixels, "半径"),
        ("radius_y", ParameterUnit::Pixels, "半径 Y"),
        ("edge_mode", ParameterUnit::Unitless, "边缘"),
        ("context_slider", ParameterUnit::Unitless, "上下文滑块"),
        ("feather_outer", ParameterUnit::Pixels, "外侧羽化"),
        ("feather_inner", ParameterUnit::Pixels, "内侧羽化"),
        ("invert", ParameterUnit::Unitless, "反转"),
        ("color", ParameterUnit::Unitless, "颜色"),
        ("opacity", ParameterUnit::Percent, "不透明度"),
        ("blend_mode", ParameterUnit::Unitless, "混合模式"),
    ];
    for (order, (parameter, unit, display)) in expected_units.iter().enumerate() {
        let descriptor = &props[*parameter];
        assert_eq!(descriptor.display_name, *display, "{parameter}");
        assert_eq!(descriptor.schema.unit, *unit, "{parameter}");
        assert_eq!(
            descriptor.ui_metadata.group_name.as_deref(),
            Some("圆形与椭圆"),
            "{parameter}"
        );
        assert_eq!(
            descriptor.ui_metadata.display_order,
            Some(order as u32),
            "{parameter}"
        );
        assert!(descriptor
            .schema
            .message_id
            .starts_with("mondrian.effect.builtin.circle_ellipse."));
    }
    assert!(
        !props.contains_key("edge"),
        "fresh schema retires numeric edge"
    );

    // Defaults and value types.
    assert_eq!(
        props["center"].schema.default_value,
        PropertyValue::Vec2(glam::Vec2::new(128.0, 128.0))
    );
    assert_eq!(props["center"].schema.value_type, PropertyValueType::Vec2);
    assert_eq!(props["radius"].schema.default_value, float(75.0));
    assert_eq!(props["radius_y"].schema.default_value, float(75.0));
    assert_eq!(props["edge_mode"].schema.default_value, enum_value("none"));
    assert_eq!(props["context_slider"].schema.default_value, float(10.0));
    assert_eq!(props["feather_outer"].schema.default_value, float(0.0));
    assert_eq!(props["feather_inner"].schema.default_value, float(0.0));
    assert_eq!(
        props["invert"].schema.default_value,
        PropertyValue::Bool(false)
    );
    assert_eq!(
        props["color"].schema.default_value,
        PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 })
    );
    assert_eq!(props["opacity"].schema.default_value, float(100.0));
    assert_eq!(
        props["blend_mode"].schema.default_value,
        enum_value("normal")
    );
    assert_eq!(
        props["radius_y"].schema.value_type,
        PropertyValueType::Float
    );

    // Inclusive ranges, per-channel numeric contracts and animation flags.
    for (parameter, default, min, max) in [
        ("radius", 75.0, -10_000.0, 10_000.0),
        ("radius_y", 75.0, -10_000.0, 10_000.0),
        ("context_slider", 10.0, 0.0, 10_000.0),
        ("feather_outer", 0.0, 0.0, 10_000.0),
        ("feather_inner", 0.0, 0.0, 10_000.0),
        ("opacity", 100.0, 0.0, 100.0),
    ] {
        let schema = &props[parameter].schema;
        assert_eq!(schema.value_type, PropertyValueType::Float, "{parameter}");
        assert_eq!(schema.default_value, float(default), "{parameter}");
        assert!(schema.is_animatable, "{parameter}");
        let contract = schema.numeric.as_ref().unwrap().first().unwrap();
        assert_eq!(
            (
                contract.hard_range.min,
                contract.hard_range.max,
                contract.step
            ),
            (min, max, Some(1.0)),
            "{parameter}"
        );
    }
    let center_numeric = props["center"].schema.numeric.as_ref().unwrap();
    assert_eq!(center_numeric.len(), 2);
    for contract in center_numeric.iter() {
        assert_eq!(
            (
                contract.hard_range.min,
                contract.hard_range.max,
                contract.step
            ),
            (-1_000_000.0, 1_000_000.0, Some(1.0))
        );
    }
    assert!(props["radius_y"].schema.is_animatable);
    assert!(props["context_slider"].schema.is_animatable);
    assert!(props["invert"].schema.is_animatable);
    assert!(props["color"].schema.is_animatable);
    assert!(!props["edge_mode"].schema.is_animatable);
    assert!(!props["blend_mode"].schema.is_animatable);

    // Five Edge options in host menu order with stable keys and message ids.
    let edge_mode = &props["edge_mode"].schema;
    assert_eq!(edge_mode.value_type, PropertyValueType::Enum);
    let expected_options = [
        (
            "none",
            "无",
            "mondrian.effect.circle_ellipse.edge_mode.none",
        ),
        (
            "edge_radius",
            "边缘半径",
            "mondrian.effect.circle_ellipse.edge_mode.edge_radius",
        ),
        (
            "thickness",
            "厚度",
            "mondrian.effect.circle_ellipse.edge_mode.thickness",
        ),
        (
            "thickness_radius",
            "厚度 × 半径",
            "mondrian.effect.circle_ellipse.edge_mode.thickness_radius",
        ),
        (
            "thickness_feather_radius",
            "厚度与羽化 × 半径",
            "mondrian.effect.circle_ellipse.edge_mode.thickness_feather_radius",
        ),
    ];
    assert_eq!(edge_mode.enum_options.len(), 5);
    for (option, (key, display, message)) in edge_mode.enum_options.iter().zip(expected_options) {
        assert_eq!(option.key, key);
        assert_eq!(option.display_name, display);
        assert_eq!(option.message_id, message);
        assert_eq!(
            crate::CircleEllipseEdgeMode::from_key(key).map(|mode| mode.display_name()),
            Some(display)
        );
    }
    assert_eq!(
        crate::CircleEllipseEdgeMode::ALL.map(|mode| mode.key()),
        [
            "none",
            "edge_radius",
            "thickness",
            "thickness_radius",
            "thickness_feather_radius",
        ]
    );

    // Blend mode keeps the v1 26-option menu (Dissolve excluded); message ids
    // and keys match the frozen legacy descriptor exactly.
    let legacy = crate::effect::legacy_circle_ellipse_properties();
    let legacy_blend = legacy.property(&path("blend_mode")).expect("legacy blend mode");
    let blend = &props["blend_mode"].schema;
    assert_eq!(blend.enum_options.len(), 26);
    assert_eq!(
        blend.enum_options,
        legacy_blend.descriptor.schema.enum_options
    );
    assert!(blend.enum_options.iter().all(|option| option.key != "dissolve"));
    assert_eq!(
        blend.enum_options.iter().map(|option| option.key.as_str()).collect::<Vec<_>>(),
        legacy_blend
            .descriptor
            .schema
            .enum_options
            .iter()
            .map(|option| option.key.as_str())
            .collect::<Vec<_>>()
    );

    // The frozen legacy schema keeps exactly ten descriptors.
    let mut legacy_ordered = legacy.iter().collect::<Vec<_>>();
    legacy_ordered.sort_by_key(|(_, p)| p.descriptor.ui_metadata.display_order.unwrap_or(u32::MAX));
    let legacy_names = legacy_ordered
        .iter()
        .map(|(_, p)| {
            p.descriptor.schema.parameter_id.as_str().rsplit('.').next().unwrap().to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        legacy_names,
        [
            "center",
            "radius",
            "edge",
            "context_slider",
            "feather_outer",
            "feather_inner",
            "invert",
            "color",
            "opacity",
            "blend_mode",
        ]
    );
    let legacy_edge = legacy.property(&path("edge")).expect("legacy numeric edge");
    assert_eq!(
        legacy_edge.descriptor.schema.value_type,
        PropertyValueType::Float
    );
    assert_eq!(legacy_edge.descriptor.display_name, "边缘");
    assert_eq!(
        legacy_edge.descriptor.schema.message_id,
        "mondrian.effect.builtin.circle_ellipse.edge.label"
    );
    assert_eq!(legacy_edge.descriptor.schema.default_value, float(1.0));
    let contract = legacy_edge.descriptor.schema.numeric.as_ref().unwrap().first().unwrap();
    assert_eq!(
        (
            contract.hard_range.min,
            contract.hard_range.max,
            contract.step
        ),
        (1.0, 5.0, Some(1.0))
    );
    assert_eq!(legacy_edge.descriptor.schema.unit, ParameterUnit::Pixels);
    assert_eq!(legacy.iter().count(), 10);
}

#[test]
fn legacy_v1_bag_is_frozen_in_serialization_build_hash_gpu_and_pixels() {
    let legacy = legacy_node(&[
        ("center", point(16.0, 16.0)),
        ("radius", float(20.0)),
        ("edge", float(3.0)),
        ("context_slider", float(123.0)),
        ("feather_outer", float(2.0)),
        ("feather_inner", float(1.0)),
        ("color", color(0.9, 0.6, 0.3)),
        ("opacity", float(73.0)),
        ("blend_mode", enum_value("multiply")),
    ]);
    assert_eq!(legacy.properties.iter().count(), 10);
    assert!(legacy.properties.iter().all(|(_, p)| {
        let name = p.descriptor.schema.parameter_id.as_str();
        !name.ends_with(".radius_y") && !name.ends_with(".edge_mode")
    }));

    let graph = build(&legacy).expect("frozen legacy bag compiles");
    assert!(graph.nodes.iter().all(|node| !matches!(
        &node.kind,
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::CircleEllipseV2 { .. }, .. }
            | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::CircleEllipseV2 { .. }, .. }
    )));
    let grade = legacy_grade(&graph);
    let expected = crate::CircleEllipseGrade::new(
        [16.0, 16.0],
        20.0,
        3.0,
        2.0,
        1.0,
        false,
        [0.9, 0.6, 0.3],
        73.0,
        mondrian_core::BlendMode::Multiply,
    )
    .expect("reference legacy grade");
    assert_eq!(grade, expected);
    let op = EffectRenderOp::CircleEllipse { grade };
    assert_eq!(hash_tag(&op), 94, "legacy hash tag stays 94");
    assert_eq!(shape_tag(&op), 95, "legacy shape tag stays 95");
    assert_eq!(op.estimated_cost(), 1);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
    let requirements = crate::graph::render_op_requirements(&op);
    assert_eq!(
        requirements.execution_modes,
        crate::EffectExecutionModes::CPU_F32.union(crate::EffectExecutionModes::GPU_F32)
    );
    assert_eq!(
        requirements.roi_from_effect_input,
        EffectRoiPropagation::PixelLocal
    );
    assert_eq!(
        requirements.temporal_input,
        crate::EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert!(crate::gpu_pipeline::spatial_pass_for(&op).is_none());

    // GPU admission and lowering stay on the old point kind 38 op.
    let compiled =
        compile_clip_effect_graph(std::slice::from_ref(&legacy), &[], tt(0), WS).expect("compile");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    assert!(compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        )
        .is_ok());
    let plan = lower_effect_graph_to_gpu_plan(&compiled).expect("legacy GPU plan");
    assert_eq!(plan.operations().len(), 1);
    assert!(matches!(
        &plan.operations()[0],
        EffectGpuPointOp::CircleEllipse { grade: lowered } if *lowered == grade
    ));

    // Serialize -> deserialize keeps the ten stored descriptors untouched and
    // never backfills v2-exclusive keys.
    let json = serde_json::to_value(&legacy).expect("serialize legacy");
    let bag = json["properties"]["properties"].as_object().expect("property map");
    assert_eq!(bag.len(), 10);
    assert!(bag.contains_key(&path("edge")));
    assert!(!bag.contains_key(&path("radius_y")));
    assert!(!bag.contains_key(&path("edge_mode")));
    let reopened: EffectNode = serde_json::from_value(json).expect("deserialize legacy");
    assert_eq!(reopened.properties.iter().count(), 10);
    assert!(reopened.properties.property(&path("radius_y")).is_none());
    assert!(reopened.properties.property(&path("edge_mode")).is_none());
    assert!(reopened.properties.property(&path("edge")).is_some());
    let reopened_graph = build(&reopened).expect("reopened legacy compiles");
    assert_eq!(legacy_grade(&reopened_graph), grade);
    assert_eq!(signature(&legacy), signature(&reopened));

    // Frozen schema validation accepts the legacy bag.
    let definition = effect_definition(&EffectType::CircleEllipse).expect("definition");
    crate::prepared::validate_effect_schema_in_project(&legacy, &definition, None)
        .expect("frozen legacy validates");
    crate::prepared::validate_effect_schema_in_project(&v2_node(&[]), &definition, None)
        .expect("fresh v2 validates");

    // CPU graph execution still goes through the v1 kernel.
    let pixels = base_frame(32, 32);
    let expected_v1: Vec<_> = pixels
        .iter()
        .enumerate()
        .map(|(index, pixel)| grade.apply(*pixel, (index % 32) as u32, (index / 32) as u32))
        .collect();
    let actual = run_frame(&legacy, &pixels, 32, 32, tt(0));
    assert_pixels_close(&actual, &expected_v1, 1.0e-6, "legacy graph pixels");

    // All five legacy numeric edge widths stay on the old op.
    for edge in [1.0_f32, 2.0, 3.0, 4.0, 5.0] {
        let graph = build(&legacy_node(&[("edge", float(edge))])).expect("legacy edge compiles");
        assert_eq!(legacy_grade(&graph).edge(), edge);
    }
}

#[test]
fn v2_default_and_legacy_default_frames_are_bit_identical() {
    let legacy_default = legacy_node(&[]);
    let v2_default = v2_node(&[]);
    let width = 256u32;
    let height = 256u32;
    let pixels = vec![[0.0_f32; 4]; (width * height) as usize];
    let legacy_out = run_frame(&legacy_default, &pixels, width, height, tt(0));
    let v2_out = run_frame(&v2_default, &pixels, width, height, tt(0));
    assert_eq!(legacy_out.len(), v2_out.len());
    for (index, (left, right)) in legacy_out.iter().zip(&v2_out).enumerate() {
        for channel in 0..4 {
            assert_eq!(
                left[channel].to_bits(),
                right[channel].to_bits(),
                "default frame mismatch at pixel {index} channel {channel}: {left:?} vs {right:?}"
            );
        }
    }
    // Both default graphs emit their own op, and the tags are distinct.
    let legacy_graph = build(&legacy_default).expect("legacy default");
    let v2_graph = build(&v2_default).expect("v2 default");
    let legacy_op = EffectRenderOp::CircleEllipse { grade: legacy_grade(&legacy_graph) };
    let v2_op = EffectRenderOp::CircleEllipseV2 { grade: v2_grade(&v2_graph) };
    assert_eq!(hash_tag(&legacy_op), 94);
    assert_eq!(hash_tag(&v2_op), 194);
    assert_eq!(shape_tag(&v2_op), 194);
    assert_ne!(hash_tag(&v2_op), hash_tag(&legacy_op));

    // The kernel-level reference numbers from the design.
    let v2 = v2_grade(&v2_graph);
    assert!((v2.coverage(202, 128) - 0.998_322).abs() <= 1.0e-5);
    assert_eq!(v2.coverage(203, 128), 0.0);
    let legacy = legacy_grade(&legacy_graph);
    assert_eq!(
        legacy.coverage(202, 128).to_bits(),
        v2.coverage(202, 128).to_bits()
    );
    assert_eq!(
        legacy.coverage(203, 128).to_bits(),
        v2.coverage(203, 128).to_bits()
    );
}

#[test]
fn mixed_partial_and_wrong_type_bags_fail_closed() {
    let base = v2_node(&[]);
    // Removing any v2 key is rejected and names the missing control.
    for p in [
        "center",
        "radius",
        "radius_y",
        "edge_mode",
        "context_slider",
        "feather_outer",
        "feather_inner",
        "invert",
        "color",
        "opacity",
        "blend_mode",
    ] {
        let error = build(&remove(&base, p)).expect_err("missing v2 key must fail");
        invalid(&error, p);
        invalid(&error, "circle & ellipse");
    }

    // Mixed bags: v2 + legacy edge, legacy + any v2-exclusive key.
    let legacy = legacy_node(&[]);
    let mixed = copy_property(&base, &legacy, "edge");
    invalid(&build(&mixed).unwrap_err(), "mixes");
    let with_radius_y = copy_property(&legacy, &base, "radius_y");
    invalid(&build(&with_radius_y).unwrap_err(), "mixes");
    let with_edge_mode = copy_property(&legacy, &base, "edge_mode");
    invalid(&build(&with_edge_mode).unwrap_err(), "mixes");

    // Partial bags: only one v2-exclusive key, and a legacy bag without edge.
    let only_radius_y = remove(&copy_property(&legacy, &base, "radius_y"), "edge");
    invalid(&build(&only_radius_y).unwrap_err(), "radius_y");
    let only_edge_mode = remove(&copy_property(&legacy, &base, "edge_mode"), "edge");
    invalid(&build(&only_edge_mode).unwrap_err(), "edge_mode");
    let no_edge_no_v2 = remove(&legacy, "edge");
    invalid(
        &build(&no_edge_no_v2).unwrap_err(),
        "either the legacy edge bag",
    );
    // Legacy bag missing a non-dialect key is rejected by the frozen contract.
    invalid(&build(&remove(&legacy, "radius")).unwrap_err(), "radius");
    // A v2 bag without radius_y/edge_mode but with only some other schema
    // subset cannot be mistaken for a legacy v1 bag.
    let partial = v2_node(&[("opacity", float(50.0))]);
    let stripped = ["radius", "radius_y", "edge_mode"]
        .into_iter()
        .fold(partial, |acc, p| remove(&acc, p));
    let error = build(&stripped).unwrap_err();
    invalid(&error, "circle & ellipse");

    // Wrong value types fail closed with the parameter named.
    let cases: [(&str, serde_json::Value, &str); 13] = [
        ("center", serde_json::json!({"Float": 1.0}), "center"),
        (
            "center",
            serde_json::json!({"DoubleVec2": [1.0, 2.0]}),
            "center",
        ),
        ("radius", serde_json::json!({"Bool": true}), "radius"),
        ("radius_y", serde_json::json!({"Bool": true}), "radius_y"),
        ("edge_mode", serde_json::json!({"Float": 1.0}), "edge_mode"),
        (
            "context_slider",
            serde_json::json!({"Bool": true}),
            "context_slider",
        ),
        (
            "feather_outer",
            serde_json::json!({"Bool": true}),
            "feather_outer",
        ),
        (
            "feather_inner",
            serde_json::json!({"Bool": true}),
            "feather_inner",
        ),
        ("invert", serde_json::json!({"Float": 1.0}), "invert"),
        ("color", serde_json::json!({"Float": 1.0}), "color"),
        ("opacity", serde_json::json!({"Bool": true}), "opacity"),
        (
            "blend_mode",
            serde_json::json!({"Float": 1.0}),
            "blend_mode",
        ),
        ("edge_mode", serde_json::json!({"Enum": "bogus"}), "bogus"),
    ];
    for (p, value, needle) in cases {
        let error = build(&replace(&base, p, value)).expect_err("wrong type must fail");
        invalid(&error, needle);
    }
    // Unknown blend mode key names the key; Dissolve is rejected by the grade.
    invalid(
        &build(&replace(
            &base,
            "blend_mode",
            serde_json::json!({"Enum": "bogus"}),
        ))
        .unwrap_err(),
        "bogus",
    );
    invalid(
        &build(&replace(
            &base,
            "blend_mode",
            serde_json::json!({"Enum": "dissolve"}),
        ))
        .unwrap_err(),
        "dissolve",
    );
}

#[test]
fn out_of_range_non_finite_unknown_and_endpoint_values() {
    let base = v2_node(&[]);
    // Out-of-range values injected through stored JSON (author mutation paths
    // would reject them before storage).
    let cases: [(&str, serde_json::Value, &str); 18] = [
        ("radius", serde_json::json!({"Float": 10001.0}), "radius"),
        ("radius", serde_json::json!({"Float": -10001.0}), "radius"),
        (
            "radius_y",
            serde_json::json!({"Float": 10001.0}),
            "radius_y",
        ),
        (
            "radius_y",
            serde_json::json!({"Float": -10001.0}),
            "radius_y",
        ),
        (
            "context_slider",
            serde_json::json!({"Float": 10001.0}),
            "context_slider",
        ),
        (
            "context_slider",
            serde_json::json!({"Float": -1.0}),
            "context_slider",
        ),
        (
            "feather_outer",
            serde_json::json!({"Float": 10001.0}),
            "feather_outer",
        ),
        (
            "feather_outer",
            serde_json::json!({"Float": -1.0}),
            "feather_outer",
        ),
        (
            "feather_inner",
            serde_json::json!({"Float": 10001.0}),
            "feather_inner",
        ),
        (
            "feather_inner",
            serde_json::json!({"Float": -1.0}),
            "feather_inner",
        ),
        ("opacity", serde_json::json!({"Float": 100.1}), "opacity"),
        ("opacity", serde_json::json!({"Float": -1.0}), "opacity"),
        (
            "center",
            serde_json::json!({"Vec2": [1000001.0, 0.0]}),
            "center",
        ),
        (
            "center",
            serde_json::json!({"Vec2": [0.0, -1000001.0]}),
            "center",
        ),
        (
            "color",
            serde_json::json!({"Color": {"r": 1.1, "g": 0.0, "b": 0.0, "a": 1.0}}),
            "color",
        ),
        (
            "color",
            serde_json::json!({"Color": {"r": 0.0, "g": -0.1, "b": 0.0, "a": 1.0}}),
            "color",
        ),
        // Non-finite f32 arrives when a stored JSON number overflows f32.
        ("radius", serde_json::json!({"Float": 1.0e39}), "radius"),
        ("radius_y", serde_json::json!({"Float": 1.0e39}), "radius_y"),
    ];
    for (p, value, needle) in cases {
        let error = build(&replace(&base, p, value)).expect_err("out-of-range must fail");
        invalid(&error, needle);
    }
    // Unknown Edge key and wrong value kinds.
    invalid(
        &build(&replace(
            &base,
            "edge_mode",
            serde_json::json!({"Enum": "bogus"}),
        ))
        .unwrap_err(),
        "bogus",
    );
    // The frozen legacy numeric edge range still fails closed as its old op.
    let legacy_out_of_range = replace(&legacy_node(&[]), "edge", serde_json::json!({"Float": 6.0}));
    invalid(&build(&legacy_out_of_range).unwrap_err(), "edge");

    // Inclusive endpoints and every mode build acceptably.
    for value in [-10_000.0_f32, 10_000.0] {
        assert!(build(&v2_node(&[
            ("radius", float(value)),
            ("radius_y", float(value))
        ]))
        .is_ok());
    }
    assert!(build(&v2_node(&[
        ("center", point(-1_000_000.0, 1_000_000.0)),
        ("context_slider", float(0.0)),
        ("feather_outer", float(10_000.0)),
        ("feather_inner", float(10_000.0)),
        ("opacity", float(100.0)),
        ("color", color(0.0, 1.0, 0.0)),
    ]))
    .is_ok());
    assert!(build(&v2_node(&[
        ("context_slider", float(10_000.0)),
        ("edge_mode", enum_value("thickness_feather_radius")),
    ]))
    .is_ok());
    for mode in crate::CircleEllipseEdgeMode::ALL {
        assert!(build(&v2_node(&[("edge_mode", enum_value(mode.key()))])).is_ok());
    }
    for key in ["normal", "screen", "luminosity", "divide", "hard_mix"] {
        assert!(
            build(&v2_node(&[("blend_mode", enum_value(key))])).is_ok(),
            "{key}"
        );
    }
    // -0 radii and zero context canonicalise to the same grade and hash as +0.
    let negative_zero = node_grade(&v2_node(&[
        ("radius", float(-0.0)),
        ("radius_y", float(-0.0)),
    ]));
    let positive_zero = node_grade(&v2_node(&[
        ("radius", float(0.0)),
        ("radius_y", float(0.0)),
    ]));
    assert_eq!(negative_zero, positive_zero);
    assert_eq!(negative_zero.radius().to_bits(), 0.0f32.to_bits());
    assert_eq!(negative_zero.radius_y().to_bits(), 0.0f32.to_bits());
    // Negative radius values are accepted and collapse to their magnitude.
    assert_eq!(
        node_grade(&v2_node(&[
            ("radius", float(-25.0)),
            ("radius_y", float(-12.5))
        ])),
        node_grade(&v2_node(&[
            ("radius", float(25.0)),
            ("radius_y", float(12.5))
        ]))
    );
    // Context is validated even when `none` ignores it.
    invalid(
        &build(&replace(
            &base,
            "context_slider",
            serde_json::json!({"Float": 10001.0}),
        ))
        .unwrap_err(),
        "context_slider",
    );
}

#[test]
fn hash_tags_shape_point_kind_contract_cost_scratch_and_gpu_lowering() {
    let effect = v2_node(&[]);
    let graph = build(&effect).expect("default v2 compiles");
    let grade = v2_grade(&graph);
    let op = EffectRenderOp::CircleEllipseV2 { grade };

    assert_eq!(hash_tag(&op), 194, "v2 hash tag is 194 (COL-18 owns 193)");
    assert_eq!(shape_tag(&op), 194, "v2 shape tag is 194");
    assert_eq!(op.estimated_cost(), 1);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
    assert_eq!(
        crate::adjustment::render_op_tile_scratch_bytes(&op, WIDTH, HEIGHT),
        0
    );
    let debug = format!("{op:?}");
    assert!(debug.contains("CircleEllipseV2"), "{debug}");
    assert!(debug.contains("grade"), "{debug}");

    let requirements = crate::graph::render_op_requirements(&op);
    assert_eq!(
        requirements.execution_modes,
        crate::EffectExecutionModes::CPU_F32.union(crate::EffectExecutionModes::GPU_F32)
    );
    assert!(!requirements.execution_modes.contains(
        EffectProcessingBackend::Cpu,
        EffectWorkingPrecision::NormalizedU8
    ));
    assert!(!requirements.execution_modes.contains(
        EffectProcessingBackend::Gpu,
        EffectWorkingPrecision::NormalizedU8
    ));
    assert_eq!(
        requirements.roi_from_effect_input,
        EffectRoiPropagation::PixelLocal
    );
    assert_eq!(
        requirements.temporal_input,
        crate::EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(
        requirements.determinism,
        crate::EffectDeterminism::Deterministic
    );
    assert!(crate::gpu_pipeline::spatial_pass_for(&op).is_none());

    let compiled = compile_clip_effect_graph(std::slice::from_ref(&effect), &[], tt(0), WS)
        .expect("compile v2");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    assert!(compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        )
        .is_ok());

    // GPU plan lowering carries the grade to the new fused point op.
    let plan = lower_effect_graph_to_gpu_plan(&compiled).expect("v2 GPU plan");
    assert_eq!(plan.operations().len(), 1);
    assert!(matches!(
        &plan.operations()[0],
        EffectGpuPointOp::CircleEllipseV2 { grade: lowered } if *lowered == grade
    ));
    let pipeline = crate::gpu_pipeline::lower_effect_graph_to_gpu_pipeline(&compiled)
        .expect("fused point pipeline");
    assert_eq!(pipeline.point_operation_count(), 1);
    assert_eq!(pipeline.stages().len(), 1);

    // U8 boundary refuses explicitly with requires_float32.
    let u8_error = apply_compiled_effect_graph(&[0u8; 4], 1, 1, &compiled, 0)
        .expect_err("u8 path must refuse the v2 generator");
    let _ = u8_error;
    let mut u8_buffer = vec![0u8; 4];
    let render_error = crate::adjustment::apply_render_op(&mut u8_buffer, 1, 1, &op, 0)
        .expect_err("u8 render op must refuse");
    match render_error {
        crate::EffectExecutionError::InvalidRenderParameter { op, parameter } => {
            assert_eq!(op, "circle_ellipse_v2");
            assert_eq!(parameter, "requires_float32");
        }
        other => panic!("unexpected u8 error: {other:?}"),
    }

    // The old tags are left alone by the v2 registration.
    let legacy = legacy_node(&[]);
    let legacy_graph = build(&legacy).unwrap();
    let legacy_op = EffectRenderOp::CircleEllipse { grade: legacy_grade(&legacy_graph) };
    assert_eq!(hash_tag(&legacy_op), 94);
    assert_eq!(shape_tag(&legacy_op), 95);
    assert_ne!(hash_tag(&op), hash_tag(&legacy_op));
    assert_ne!(shape_tag(&op), shape_tag(&legacy_op));
}

#[test]
fn hash_and_signature_are_sensitive_to_every_active_field() {
    let default_effect = v2_node(&[]);
    let default_grade = node_grade(&default_effect);
    let default_hash = signature(&default_effect);
    assert_eq!(default_grade.context_slider(), 0.0);
    assert_eq!(default_grade.gpu_controls().2[0], 0.0);

    // In `none`, the Contextual Slider is validated but canonicalised before
    // grade, uniform and cache key: editing it changes neither pixels nor hash.
    let slid_effect = v2_node(&[("context_slider", float(9_999.0))]);
    let slid_grade = node_grade(&slid_effect);
    assert_eq!(slid_grade, default_grade);
    assert_eq!(slid_grade.gpu_controls(), default_grade.gpu_controls());
    assert_eq!(signature(&slid_effect), default_hash);
    let pixels = base_frame(32, 32);
    let default_pixels = run_frame(&default_effect, &pixels, 32, 32, tt(0));
    let slid_pixels = run_frame(&slid_effect, &pixels, 32, 32, tt(0));
    assert_eq!(default_pixels, slid_pixels);

    // Every ring mode hashes and renders the active context.
    for mode in [
        crate::CircleEllipseEdgeMode::EdgeRadius,
        crate::CircleEllipseEdgeMode::Thickness,
        crate::CircleEllipseEdgeMode::ThicknessRadius,
        crate::CircleEllipseEdgeMode::ThicknessFeatherRadius,
    ] {
        let low = v2_node(&[
            ("center", point(16.5, 16.5)),
            ("radius", float(12.0)),
            ("radius_y", float(8.0)),
            ("edge_mode", enum_value(mode.key())),
            ("context_slider", float(3.0)),
        ]);
        let high = v2_node(&[
            ("center", point(16.5, 16.5)),
            ("radius", float(12.0)),
            ("radius_y", float(8.0)),
            ("edge_mode", enum_value(mode.key())),
            ("context_slider", float(8.0)),
        ]);
        let low_grade = node_grade(&low);
        let high_grade = node_grade(&high);
        assert_eq!(low_grade.context_slider(), 3.0);
        assert_eq!(high_grade.context_slider(), 8.0);
        assert_eq!(low_grade.gpu_controls().2[0], 3.0);
        assert_eq!(high_grade.gpu_controls().2[0], 8.0);
        let mut low_hasher = std::collections::hash_map::DefaultHasher::new();
        EffectRenderOp::CircleEllipseV2 { grade: low_grade }.hash_signature(&mut low_hasher);
        let mut high_hasher = std::collections::hash_map::DefaultHasher::new();
        EffectRenderOp::CircleEllipseV2 { grade: high_grade }.hash_signature(&mut high_hasher);
        assert_ne!(
            low_hasher.finish(),
            high_hasher.finish(),
            "{mode:?} context hash"
        );
        assert_ne!(
            signature(&low),
            signature(&high),
            "{mode:?} context signature"
        );
        let low_pixels = run_frame(&low, &pixels, 32, 32, tt(0));
        let high_pixels = run_frame(&high, &pixels, 32, 32, tt(0));
        assert_ne!(low_pixels, high_pixels, "{mode:?} context pixels");
    }

    // Changing any active geometry, feather, colour, opacity, blend or invert
    // changes the graph signature and therefore the cache key.
    let variants: Vec<(&str, EffectNode)> = vec![
        ("radius", v2_node(&[("radius", float(91.0))])),
        ("radius_y", v2_node(&[("radius_y", float(41.0))])),
        (
            "edge_mode",
            v2_node(&[("edge_mode", enum_value("edge_radius"))]),
        ),
        ("feather_outer", v2_node(&[("feather_outer", float(7.0))])),
        ("feather_inner", v2_node(&[("feather_inner", float(7.0))])),
        ("invert", v2_node(&[("invert", PropertyValue::Bool(true))])),
        ("color", v2_node(&[("color", color(0.8, 0.5, 0.2))])),
        ("opacity", v2_node(&[("opacity", float(43.0))])),
        (
            "blend_mode",
            v2_node(&[("blend_mode", enum_value("screen"))]),
        ),
        ("center", v2_node(&[("center", point(64.0, 80.0))])),
    ];
    let mut seen = std::collections::BTreeSet::new();
    for (label, variant) in variants {
        let hash = signature(&variant);
        assert_ne!(hash, default_hash, "{label} should change the signature");
        assert!(seen.insert(hash), "{label} collided with another variant");
        assert_ne!(node_grade(&variant), default_grade, "{label} grade");
    }
    // `none` vs an active ring is also a header/index change.
    let ring = v2_node(&[
        ("edge_mode", enum_value("thickness")),
        ("context_slider", float(10.0)),
    ]);
    assert_ne!(signature(&ring), default_hash);

    // Pin the hash byte layout: tag 194, then params, colour and extra0 bits,
    // then blend mode, edge mode index and invert. extra1 is not hashed.
    let pinned = circle_ellipse_v2_pinned_effect();
    let pinned_grade = node_grade(&pinned);
    let mut actual = RecordingHasher::default();
    EffectRenderOp::CircleEllipseV2 { grade: pinned_grade }.hash_signature(&mut actual);
    let mut expected = RecordingHasher::default();
    194u8.hash(&mut expected);
    let (params, colour, extra0, extra1) = pinned_grade.gpu_controls();
    assert_eq!(extra1, [0.0; 4]);
    for cell in [params, colour, extra0] {
        for value in cell {
            value.to_bits().hash(&mut expected);
        }
    }
    pinned_grade.blend_mode().hash(&mut expected);
    pinned_grade.edge_mode().index().hash(&mut expected);
    pinned_grade.invert().hash(&mut expected);
    assert_eq!(actual.bytes, expected.bytes);
    assert_eq!(actual.bytes[0], 194);
    let mut prefix = vec![194u8];
    for cell in [params, colour, extra0] {
        for value in cell {
            prefix.extend_from_slice(&value.to_bits().to_ne_bytes());
        }
    }
    assert_eq!(&actual.bytes[..prefix.len()], prefix.as_slice());
    assert_eq!(prefix.len(), 1 + 12 * 4);
    assert!(actual.bytes.len() > prefix.len());
}

fn circle_ellipse_v2_pinned_effect() -> EffectNode {
    v2_node(&[
        ("center", point(30.5, 20.5)),
        ("radius", float(25.0)),
        ("radius_y", float(12.5)),
        ("edge_mode", enum_value("thickness_feather_radius")),
        ("context_slider", float(15.0)),
        ("feather_outer", float(8.0)),
        ("feather_inner", float(4.0)),
        ("invert", PropertyValue::Bool(true)),
        ("color", color(0.9, 0.6, 0.3)),
        ("opacity", float(60.0)),
        ("blend_mode", enum_value("multiply")),
    ])
}

#[test]
fn cpu_graph_executes_ellipse_modes_feathers_invert_colour_opacity_blend() {
    let width = 64u32;
    let height = 48u32;
    let center = [30.5, 22.5];
    let pixels = base_frame(width, height);
    let cases = [
        ("none", 0.0_f32, 2.0_f32, 1.0_f32, false),
        ("edge_radius", 6.0, 1.0, 2.0, false),
        ("thickness", 8.0, 0.0, 0.0, false),
        ("thickness_radius", 20.0, 3.0, 2.0, false),
        ("thickness_feather_radius", 20.0, 25.0, 15.0, false),
        ("thickness_feather_radius", 20.0, 25.0, 15.0, true),
    ];
    for (mode, context, feather_outer, feather_inner, invert) in cases {
        let node = v2_node(&[
            ("center", point(center[0], center[1])),
            ("radius", float(20.0)),
            ("radius_y", float(12.0)),
            ("edge_mode", enum_value(mode)),
            ("context_slider", float(context)),
            ("feather_outer", float(feather_outer)),
            ("feather_inner", float(feather_inner)),
            ("invert", PropertyValue::Bool(invert)),
            ("color", color(0.9, 0.6, 0.3)),
            ("opacity", float(65.0)),
            ("blend_mode", enum_value("multiply")),
        ]);
        let grade = node_grade(&node);
        let expected: Vec<_> = pixels
            .iter()
            .enumerate()
            .map(|(index, pixel)| {
                grade.apply(
                    *pixel,
                    (index % width as usize) as u32,
                    (index / width as usize) as u32,
                )
            })
            .collect();
        let actual = run_frame(&node, &pixels, width, height, tt(0));
        assert_pixels_close(&actual, &expected, 1.0e-6, mode);
        assert!(
            actual.iter().zip(&pixels).any(|(a, b)| a != b),
            "{mode}/{invert} must paint something"
        );
        assert!(actual.iter().all(|pixel| pixel.iter().all(|c| c.is_finite())));
    }

    // Context semantics: `thickness` measures pixels on the X semi-axis while
    // `thickness_radius` measures percent of it (20% of 20 px = 4 px).
    let px = node_grade(&v2_node(&[
        ("center", point(32.5, 24.5)),
        ("radius", float(20.0)),
        ("radius_y", float(20.0)),
        ("edge_mode", enum_value("thickness")),
        ("context_slider", float(20.0)),
    ]));
    let pct = node_grade(&v2_node(&[
        ("center", point(32.5, 24.5)),
        ("radius", float(20.0)),
        ("radius_y", float(20.0)),
        ("edge_mode", enum_value("thickness_radius")),
        ("context_slider", float(100.0)),
    ]));
    // 100% of a 20 px radius is the same 20 px X-axis thickness as C=20 px.
    for column in [12u32, 14, 15, 22, 32, 42, 49, 50, 52] {
        let a = px.coverage(column, 24);
        let b = pct.coverage(column, 24);
        assert!((a - b).abs() <= 1.0e-4, "column {column}: {a} vs {b}");
    }
    // The default v2 node with a half-transparent base keeps blend/alpha sane.
    let default = v2_node(&[]);
    assert!(run_frame(&default, &pixels, width, height, tt(0))
        .iter()
        .all(|pixel| pixel.iter().all(|c| c.is_finite())));
}

#[test]
fn animated_radius_y_and_context_evaluate_at_exact_graph_time() {
    let mut node = v2_node(&[
        ("center", point(40.5, 40.5)),
        ("radius", float(40.0)),
        ("radius_y", float(10.0)),
        ("edge_mode", enum_value("thickness")),
        ("context_slider", float(2.0)),
        ("feather_inner", float(1.0)),
    ]);
    node.properties
        .set_keyframe(&path("radius_y"), Keyframe::linear(tt(0), float(10.0)))
        .expect("radius_y key 0");
    node.properties
        .set_keyframe(&path("radius_y"), Keyframe::linear(tt(10), float(30.0)))
        .expect("radius_y key 10");
    node.properties
        .set_keyframe(&path("context_slider"), Keyframe::linear(tt(0), float(2.0)))
        .expect("context key 0");
    node.properties
        .set_keyframe(
            &path("context_slider"),
            Keyframe::linear(tt(10), float(22.0)),
        )
        .expect("context key 10");

    let at0 = v2_grade(&build_at(&node, tt(0)));
    let at5 = v2_grade(&build_at(&node, tt(5)));
    let at10 = v2_grade(&build_at(&node, tt(10)));
    assert!((at0.radius_y() - 10.0).abs() <= 1.0e-4);
    assert!((at5.radius_y() - 20.0).abs() <= 1.0e-4);
    assert!((at10.radius_y() - 30.0).abs() <= 1.0e-4);
    assert!((at0.context_slider() - 2.0).abs() <= 1.0e-4);
    assert!((at5.context_slider() - 12.0).abs() <= 1.0e-4);
    assert!((at10.context_slider() - 22.0).abs() <= 1.0e-4);
    assert_eq!(at0.edge_mode(), crate::CircleEllipseEdgeMode::Thickness);

    // The animation reaches the rendered frame: with a larger Y semi-axis the
    // ring extends further along Y at frame 10 than at frame 0.
    let pixels = vec![[0.0_f32; 4]; 80 * 80];
    let frame0 = run_frame(&node, &pixels, 80, 80, tt(0));
    let frame10 = run_frame(&node, &pixels, 80, 80, tt(10));
    let alpha_at = |frame: &[[f32; 4]], column: usize, row: usize| frame[row * 80 + column][3];
    assert!(alpha_at(&frame0, 40, 40) < 0.5, "frame 0 centre is a hole");
    // At frame 10 the Y semi-axis is 30, so the ring crosses row 70; at frame
    // 0 the same pixel is far outside an ellipse whose Y semi-axis is 10.
    let frame0_vertical = alpha_at(&frame0, 40, 70);
    let frame10_vertical = alpha_at(&frame10, 40, 70);
    assert!(
        frame0_vertical < 0.25 && frame10_vertical > 0.75,
        "animated radius_y must widen the ring: {frame0_vertical} vs {frame10_vertical}"
    );

    // Same node evaluated through the clip graph signature changes by time,
    // and `radius_y` is animatable while `edge_mode` is not.
    assert!(node
        .properties
        .set_keyframe(
            &path("edge_mode"),
            Keyframe::linear(tt(0), enum_value("thickness"))
        )
        .is_err());
    let graph0 = compile_clip_effect_graph(std::slice::from_ref(&node), &[], tt(0), WS)
        .expect("compile frame 0");
    let graph10 = compile_clip_effect_graph(std::slice::from_ref(&node), &[], tt(10), WS)
        .expect("compile frame 10");
    assert_ne!(graph0.signature_hash(), graph10.signature_hash());
}

#[test]
fn v2_roundtrip_keeps_eleven_descriptors_and_frozen_validation_rejects_tampering() {
    let effect = circle_ellipse_v2_pinned_effect();
    let json = serde_json::to_value(&effect).expect("serialize v2");
    assert_eq!(
        json["properties"]["properties"].as_object().unwrap().len(),
        11
    );
    let reopened: EffectNode = serde_json::from_value(json).expect("deserialize v2");
    assert_eq!(reopened.properties.iter().count(), 11);
    assert!(reopened.properties.property(&path("radius_y")).is_some());
    assert!(reopened.properties.property(&path("edge_mode")).is_some());
    assert!(reopened.properties.property(&path("edge")).is_none());
    assert_eq!(node_grade(&reopened), node_grade(&effect));
    assert_eq!(signature(&reopened), signature(&effect));

    // A fresh instantiation and `with_defaults` both expose the v2 schema.
    assert_eq!(
        crate::instantiate_effect_node(EffectType::CircleEllipse)
            .expect("instantiate")
            .properties
            .iter()
            .count(),
        11
    );
    assert_eq!(
        EffectNode::with_defaults(EffectType::CircleEllipse).properties.iter().count(),
        11
    );

    let definition = effect_definition(&EffectType::CircleEllipse).expect("definition");
    crate::prepared::validate_effect_schema_in_project(&effect, &definition, None)
        .expect("v2 schema validates");

    // Tamper a v2 stored descriptor: the bound-definition check fails closed.
    let mut tampered_v2 = serde_json::to_value(&effect).unwrap();
    tampered_v2["properties"]["properties"][path("radius_y")]["descriptor"]["schema"]
        ["default_value"] = serde_json::json!({"Float": 99.0});
    let tampered_v2: EffectNode = serde_json::from_value(tampered_v2).unwrap();
    let error = crate::prepared::validate_effect_schema_in_project(&tampered_v2, &definition, None)
        .expect_err("tampered v2 schema must fail");
    match error {
        EffectGraphBuildError::InvalidAuthorState { reason, .. } => {
            assert!(
                reason.contains("differs from the bound definition"),
                "{reason}"
            );
        }
        other => panic!("unexpected error {other:?}"),
    }

    // Tamper a legacy stored descriptor: the frozen-contract check fails closed.
    let legacy = legacy_node(&[]);
    let mut tampered_legacy = serde_json::to_value(&legacy).unwrap();
    tampered_legacy["properties"]["properties"][path("edge")]["descriptor"]["schema"]
        ["default_value"] = serde_json::json!({"Float": 2.0});
    let tampered_legacy: EffectNode = serde_json::from_value(tampered_legacy).unwrap();
    let error =
        crate::prepared::validate_effect_schema_in_project(&tampered_legacy, &definition, None)
            .expect_err("tampered legacy schema must fail");
    match error {
        EffectGraphBuildError::InvalidAuthorState { reason, .. } => {
            assert!(reason.contains("frozen contract"), "{reason}");
            assert!(reason.contains("edge"), "{reason}");
        }
        other => panic!("unexpected error {other:?}"),
    }

    // A v2 descriptor whose key was replaced by the legacy `edge` descriptor
    // is detected as a mixed bag before schema comparison.
    let mut mixed_json = serde_json::to_value(v2_node(&[])).unwrap();
    let edge_prop = serde_json::to_value(legacy_node(&[])).unwrap()["properties"]["properties"]
        [path("edge")]
    .clone();
    mixed_json["properties"]["properties"][path("edge")] = edge_prop;
    let mixed: EffectNode = serde_json::from_value(mixed_json).unwrap();
    let error = crate::prepared::validate_effect_schema_in_project(&mixed, &definition, None)
        .expect_err("mixed bag must fail");
    invalid(&error, "mixes");

    // prepare() itself uses the same validation: a bad bag never reaches the
    // builder or a compiled plan.
    let bad = replace(
        &v2_node(&[]),
        "opacity",
        serde_json::json!({"Float": 100.5}),
    );
    let error = crate::PreparedEffectProgram::prepare(&[bad], &[], WS)
        .expect_err("prepare must reject out-of-range opacity");
    invalid(&error, "opacity");
}

#[test]
fn context_slider_ring_semantics_and_ellipse_orientation_are_visible_in_graphs() {
    // `edge_radius` C=10 on a 75 px circle leaves an outer 75 px / inner 10 px
    // ring; the slider is the inner edge radius in pixels.
    let edge = node_grade(&v2_node(&[
        ("center", point(100.5, 100.5)),
        ("radius", float(75.0)),
        ("radius_y", float(75.0)),
        ("edge_mode", enum_value("edge_radius")),
        ("context_slider", float(10.0)),
    ]));
    assert!((edge.coverage(175, 100) - 0.5).abs() <= 1.0e-4);
    assert!((edge.coverage(110, 100) - 0.5).abs() <= 1.0e-4);
    assert_eq!(edge.coverage(100, 100), 0.0);
    assert_eq!(edge.coverage(150, 100), 1.0);

    // `thickness` C=10 on a 75 px circle gives radii 70 / 80.
    let thickness = node_grade(&v2_node(&[
        ("center", point(100.5, 100.5)),
        ("radius", float(75.0)),
        ("radius_y", float(75.0)),
        ("edge_mode", enum_value("thickness")),
        ("context_slider", float(10.0)),
    ]));
    assert!((thickness.coverage(180, 100) - 0.5).abs() <= 1.0e-4);
    assert!((thickness.coverage(170, 100) - 0.5).abs() <= 1.0e-4);
    assert_eq!(thickness.coverage(100, 100), 0.0);
    assert_eq!(thickness.coverage(175, 100), 1.0);

    // `thickness_radius` C=10 is 10% of the 75 px X semi-axis: 71.25 / 78.75.
    let scaled = node_grade(&v2_node(&[
        ("center", point(100.5, 100.5)),
        ("radius", float(75.0)),
        ("radius_y", float(75.0)),
        ("edge_mode", enum_value("thickness_radius")),
        ("context_slider", float(10.0)),
    ]));
    assert!((scaled.coverage(179, 100) - 0.25).abs() <= 1.0e-3);
    assert!((scaled.coverage(171, 100) - 0.25).abs() <= 1.0e-3);

    // Ellipse a=100, b=50, C=20 homothetic ring (q = 1.1 / 0.9): the Y axis
    // crosses at 55 / 45, not at the X distances.
    let ellipse = node_grade(&v2_node(&[
        ("center", point(0.5, 0.5)),
        ("radius", float(100.0)),
        ("radius_y", float(50.0)),
        ("edge_mode", enum_value("thickness")),
        ("context_slider", float(20.0)),
    ]));
    assert!((ellipse.coverage(110, 0) - 0.5).abs() <= 1.0e-4);
    assert!((ellipse.coverage(0, 55) - 0.5).abs() <= 1.0e-4);
    assert!((ellipse.coverage(90, 0) - 0.5).abs() <= 1.0e-4);
    assert!((ellipse.coverage(0, 45) - 0.5).abs() <= 1.0e-4);
    assert_eq!(ellipse.coverage(0, 0), 0.0);

    // Degenerate ellipse vs both-zero circle soft dot.
    let degenerate = node_grade(&v2_node(&[
        ("center", point(0.5, 0.5)),
        ("radius", float(10.0)),
        ("radius_y", float(0.0)),
    ]));
    assert!(!degenerate.is_identity());
    assert_eq!(degenerate.coverage(0, 0), 0.0);
    let dot = node_grade(&v2_node(&[
        ("center", point(0.5, 0.5)),
        ("radius", float(0.0)),
        ("radius_y", float(0.0)),
    ]));
    assert_eq!(dot.coverage(0, 0), 0.5);
    assert_eq!(dot.coverage(1, 0), 0.0);

    // A ring with zero context is empty (not solid), and inverted it paints
    // the entire frame, including pixels far from the centre.
    let empty_ring = v2_node(&[
        ("center", point(8.5, 8.5)),
        ("radius", float(4.0)),
        ("radius_y", float(4.0)),
        ("edge_mode", enum_value("thickness")),
        ("context_slider", float(0.0)),
        ("invert", PropertyValue::Bool(true)),
        ("color", color(0.1, 0.2, 0.3)),
        ("opacity", float(100.0)),
    ]);
    let pixels = vec![[0.0_f32; 4]; 16 * 16];
    let output = run_frame(&empty_ring, &pixels, 16, 16, tt(0));
    for (index, pixel) in output.iter().enumerate() {
        assert!(
            (pixel[0] - 0.1).abs() <= 1.0e-6
                && (pixel[1] - 0.2).abs() <= 1.0e-6
                && (pixel[2] - 0.3).abs() <= 1.0e-6
                && pixel[3] == 1.0,
            "inverted empty ring should fill pixel {index}: {pixel:?}"
        );
    }
}

#[test]
fn blend_and_opacity_are_visible_in_cpu_graphs() {
    let pixels = base_frame(40, 40);
    let make = |blend: &str, opacity: f32, invert: bool| {
        v2_node(&[
            ("center", point(20.5, 20.5)),
            ("radius", float(12.0)),
            ("radius_y", float(8.0)),
            ("edge_mode", enum_value("none")),
            ("feather_outer", float(2.0)),
            ("feather_inner", float(2.0)),
            ("color", color(0.9, 0.6, 0.3)),
            ("opacity", float(opacity)),
            ("blend_mode", enum_value(blend)),
            ("invert", PropertyValue::Bool(invert)),
        ])
    };
    let normal = run_frame(&make("normal", 100.0, false), &pixels, 40, 40, tt(0));
    let half = run_frame(&make("normal", 50.0, false), &pixels, 40, 40, tt(0));
    let multiply = run_frame(&make("multiply", 50.0, false), &pixels, 40, 40, tt(0));
    let invert = run_frame(&make("normal", 100.0, true), &pixels, 40, 40, tt(0));
    let transparent_identity = run_frame(&make("normal", 0.0, true), &pixels, 40, 40, tt(0));
    // Zero opacity is an identity: it emits no op and leaves the input as is.
    assert_eq!(transparent_identity, pixels);
    // Different opacity / blend / invert produce visibly different pixels.
    assert_ne!(normal, half);
    assert_ne!(half, multiply);
    assert_ne!(normal, invert);
    // The centre is fully covered; inverted it is untouched transparent black /
    // base blend depending on invert. Compare against the direct grade too.
    let grade = node_grade(&make("multiply", 50.0, false));
    let expected: Vec<_> = pixels
        .iter()
        .enumerate()
        .map(|(index, pixel)| grade.apply(*pixel, (index % 40) as u32, (index / 40) as u32))
        .collect();
    assert_pixels_close(&multiply, &expected, 1.0e-6, "multiply graph");
    // Every non-identity variant changes at least one pixel.
    assert!(normal.iter().zip(&pixels).any(|(a, b)| a != b));
    assert!(invert.iter().zip(&pixels).any(|(a, b)| a != b));
}
