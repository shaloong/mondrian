//! COL-23 Color Compressor: schema, registry/tags, authored graph execution,
//! validation, animation, placement, working-space independence, CPU-only
//! admission and CMT-08 non-regression.
//!
//! The pixel model is the disclosed Mondrian clean-room contract in
//! `color_compressor.rs`: standard HSL on clamped straight working RGB with
//! shortest-arc hue interpolation and linear saturation/luminance
//! interpolation toward one target color. It is not an Adobe/Resolve parity
//! claim; see the module docs for every chosen formula and endpoint rule.

use std::collections::BTreeSet;
use std::hash::Hasher;

use crate::{
    apply_compiled_effect_graph, apply_compiled_effect_graph_rgba_f32, build_effect_render_graph,
    color_compressor_frame_f32, color_compressor_grade_from_node, compile_clip_effect_graph,
    compiled_effect_graph_supports_rgba_f32, effect_definition, effect_library_types,
    instantiate_effect_node, lower_effect_graph_to_gpu_plan, ColorCompressorError,
    ColorCompressorGrade, ColorCompressorParameters, EffectColorDomain, EffectDeterminism,
    EffectExecutionModes, EffectFloatFrameView, EffectFrameExtent, EffectGraphBuildError,
    EffectGraphNodeId, EffectGraphNodeKind, EffectNode, EffectNodeExt, EffectProcessingBackend,
    EffectRenderGraph, EffectRenderOp, EffectResourceLifetime, EffectRoiPropagation,
    EffectTemporalInputExtent, EffectType, EffectValueFormat, EffectWorkingPrecision,
    COLOR_COMPRESSOR_PARAMETER_IDS,
};
use mondrian_core::{
    automation::Keyframe, ColorFrameAlpha, ImageSampling, ParameterUnit, PropertyValue,
    PropertyValueType, TimelineTime, WorkingColorSpace,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("time")
}

fn path(parameter: &str) -> String {
    EffectType::ColorCompressor.property_path(parameter)
}

fn id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::ColorCompressor
        .parameter_id(parameter)
        .expect("Color Compressor parameter id")
}

fn float(value: f32) -> PropertyValue {
    PropertyValue::Float(value)
}

fn parameters(target: [f32; 3], strengths: [f32; 3]) -> ColorCompressorParameters {
    ColorCompressorParameters {
        target_red: target[0],
        target_green: target[1],
        target_blue: target[2],
        hue_compression: strengths[0],
        saturation_compression: strengths[1],
        luminance_compression: strengths[2],
    }
}

fn grade(target: [f32; 3], strengths: [f32; 3]) -> ColorCompressorGrade {
    ColorCompressorGrade::new(parameters(target, strengths)).expect("valid Color Compressor grade")
}

fn fresh_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::ColorCompressor);
    for (parameter, value) in params {
        effect
            .set_static_value_by_parameter(&id(parameter), value.clone())
            .expect("set fresh Color Compressor parameter");
    }
    effect
}

fn remove(effect: &EffectNode, parameter: &str) -> EffectNode {
    let mut value = serde_json::to_value(effect).expect("serialize effect");
    let bag = value
        .get_mut("properties")
        .expect("properties")
        .get_mut("properties")
        .expect("property map")
        .as_object_mut()
        .expect("property object");
    assert!(
        bag.remove(&path(parameter)).is_some(),
        "missing {parameter}"
    );
    serde_json::from_value(value).expect("deserialize partial effect")
}

fn replace(effect: &EffectNode, parameter: &str, value: serde_json::Value) -> EffectNode {
    let mut serialized = serde_json::to_value(effect).expect("serialize effect");
    let property = serialized
        .get_mut("properties")
        .expect("properties")
        .get_mut("properties")
        .expect("property map")
        .get_mut(path(parameter))
        .expect("property path")
        .as_object_mut()
        .expect("property object");
    property.insert("static_value".into(), value);
    serde_json::from_value(serialized).expect("deserialize replacement effect")
}

fn with_unknown_key(effect: &EffectNode) -> EffectNode {
    let mut node = effect.clone();
    let descriptor = mondrian_core::automation::PropertyDescriptor::new(
        EffectType::ColorCompressor.property_path("bogus"),
        "Bogus",
        PropertyValue::Float(0.0),
    );
    node.define_property(descriptor);
    node
}

fn with_duplicate_identity(effect: &EffectNode) -> EffectNode {
    let mut node = effect.clone();
    let descriptor = mondrian_core::automation::PropertyDescriptor::new(
        EffectType::ColorCompressor.property_path("target_red_duplicate"),
        "Duplicate target red",
        PropertyValue::Float(1.0),
    )
    .with_parameter_id(id("target_red"));
    node.define_property(descriptor);
    node
}

fn build(effect: &EffectNode) -> Result<EffectRenderGraph, EffectGraphBuildError> {
    build_effect_render_graph(std::slice::from_ref(effect), tt(0), WS)
}

fn build_at(
    effect: &EffectNode,
    time: TimelineTime,
) -> Result<EffectRenderGraph, EffectGraphBuildError> {
    build_effect_render_graph(std::slice::from_ref(effect), time, WS)
}

fn color_op(graph: &EffectRenderGraph) -> Option<ColorCompressorGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::ColorCompressor { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::ColorCompressor { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn color_op_count(graph: &EffectRenderGraph) -> usize {
    graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ColorCompressor { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::ColorCompressor { .. },
                        ..
                    }
            )
        })
        .count()
}

fn node_grade(effect: &EffectNode) -> ColorCompressorGrade {
    color_compressor_grade_from_node(effect, tt(0)).expect("Color Compressor grade at t=0")
}

fn node_grade_at(effect: &EffectNode, time: TimelineTime) -> ColorCompressorGrade {
    color_compressor_grade_from_node(effect, time).expect("Color Compressor grade at time")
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

fn op_hash_bytes(op: &EffectRenderOp) -> Vec<u8> {
    let mut hasher = RecordingHasher::default();
    op.hash_signature(&mut hasher);
    hasher.bytes
}

fn signature_in(effect: &EffectNode, time: TimelineTime, space: WorkingColorSpace) -> u64 {
    compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, space)
        .expect("compile")
        .signature_hash()
}

fn signature(effect: &EffectNode) -> u64 {
    signature_in(effect, tt(0), WS)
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

fn run_frame_in(
    effect: &EffectNode,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
    time: TimelineTime,
    working: WorkingColorSpace,
) -> Vec<[f32; 4]> {
    let compiled = compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, working)
        .expect("compile run");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    let view = EffectFloatFrameView::new(
        EffectFrameExtent::new(width, height),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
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

fn run_frame(
    effect: &EffectNode,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
    time: TimelineTime,
) -> Vec<[f32; 4]> {
    run_frame_in(effect, pixels, width, height, time, WS)
}

fn test_frame(width: usize, height: usize) -> Vec<[f32; 4]> {
    let mut frame = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            let u = x as f32 / (width.saturating_sub(1)).max(1) as f32;
            let v = y as f32 / (height.saturating_sub(1)).max(1) as f32;
            let alpha = match (x + 2 * y) % 8 {
                0 => 0.0,
                1 => 0.000_001,
                2 => 0.25,
                3 => 0.5,
                _ => 1.0,
            };
            frame.push([0.04 + 0.9 * u, 0.08 + 0.8 * v, 0.12 + 0.7 * (u * v), alpha]);
        }
    }
    frame
}

fn assert_rgb_bits(actual: [f32; 3], expected: [f32; 3], context: &str) {
    for channel in 0..3 {
        assert_eq!(
            actual[channel].to_bits(),
            expected[channel].to_bits(),
            "{context}: channel {channel} actual={actual:?} expected={expected:?}"
        );
    }
}

fn default_grouped_schema() -> Vec<(String, String, String)> {
    let fresh = EffectNode::with_defaults(EffectType::ColorCompressor);
    let mut ordered = fresh.properties.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|(_, p)| p.descriptor.ui_metadata.display_order.unwrap_or(u32::MAX));
    ordered
        .iter()
        .map(|(_, p)| {
            (
                p.descriptor.schema.parameter_id.as_str().rsplit('.').next().unwrap().to_owned(),
                p.descriptor.display_name.clone(),
                p.descriptor.ui_metadata.group_name.clone().unwrap_or_default(),
            )
        })
        .collect()
}

fn validate_prepared(effect: &EffectNode) -> Result<(), EffectGraphBuildError> {
    let definition = effect_definition(&EffectType::ColorCompressor).expect("definition");
    crate::prepared::validate_effect_schema_in_project(effect, &definition, None)
}

// ---------------------------------------------------------------------------
// Schema, identity and registration
// ---------------------------------------------------------------------------

#[test]
fn fresh_schema_has_exactly_six_workbook_controls_in_order() {
    let fresh = EffectNode::with_defaults(EffectType::ColorCompressor);
    let ordered = default_grouped_schema();
    let expected = [
        ("target_red", "目标色彩 Red"),
        ("target_green", "目标色彩 Green"),
        ("target_blue", "目标色彩 Blue"),
        ("hue_compression", "压缩色相"),
        ("saturation_compression", "压缩饱和度"),
        ("luminance_compression", "压缩亮度"),
    ];
    assert_eq!(
        ordered,
        expected
            .iter()
            .map(|(parameter, label)| {
                (
                    parameter.to_string(),
                    label.to_string(),
                    "色彩压缩".to_string(),
                )
            })
            .collect::<Vec<_>>(),
        "six workbook-order rows under the new 色彩压缩 group"
    );
    assert_eq!(ordered.len(), 6);
    assert_eq!(fresh.properties.iter().count(), 6);
    assert_eq!(
        instantiate_effect_node(EffectType::ColorCompressor)
            .expect("instantiate")
            .properties
            .iter()
            .count(),
        6
    );

    // A new effect key with its own namespace/category and no legacy rows.
    assert_eq!(
        EffectType::ColorCompressor.key(),
        "builtin.color_compressor"
    );
    assert_eq!(
        EffectType::from_key("builtin.color_compressor"),
        EffectType::ColorCompressor
    );
    assert_eq!(EffectType::ColorCompressor.display_name(), "色彩压缩");
    assert_eq!(
        EffectType::ColorCompressor.property_namespace(),
        "color_compressor"
    );
    assert_eq!(
        EffectType::ColorCompressor.category_path(),
        ["颜色", "调色"]
    );
    for absent in [
        "amount",
        "intensity",
        "compression",
        "target_color",
        "target",
        "eyedropper",
        "current_gamut",
        "limiting_gamut",
    ] {
        assert!(
            fresh.properties.property(&path(absent)).is_none(),
            "Color Compressor must not expose {absent}"
        );
    }
    assert!(
        fresh
            .properties
            .iter()
            .all(|(_, property)| { property.descriptor.schema.enum_options.is_empty() }),
        "no enum options are added"
    );

    let rows: [(&str, f32, ParameterUnit); 6] = [
        ("target_red", 1.0, ParameterUnit::Unitless),
        ("target_green", 1.0, ParameterUnit::Unitless),
        ("target_blue", 1.0, ParameterUnit::Unitless),
        ("hue_compression", 0.0, ParameterUnit::Unitless),
        ("saturation_compression", 0.0, ParameterUnit::Unitless),
        ("luminance_compression", 0.0, ParameterUnit::Unitless),
    ];
    for (parameter, default, unit) in rows {
        let descriptor = &fresh
            .properties
            .property(&path(parameter))
            .unwrap_or_else(|| panic!("fresh property {parameter}"))
            .descriptor;
        let schema = &descriptor.schema;
        assert_eq!(
            descriptor.display_name,
            expected.iter().find(|(key, _)| *key == parameter).unwrap().1
        );
        assert_eq!(
            descriptor.ui_metadata.group_name.as_deref(),
            Some("色彩压缩")
        );
        assert_eq!(
            schema.parameter_id.as_str(),
            format!("mondrian.effect.builtin.color_compressor.{parameter}"),
            "{parameter} definition-stable identity"
        );
        assert_eq!(
            schema.message_id,
            format!("mondrian.effect.builtin.color_compressor.{parameter}.label")
        );
        assert_eq!(schema.value_type, PropertyValueType::Float, "{parameter}");
        assert_eq!(schema.default_value, float(default), "{parameter} default");
        assert_eq!(schema.unit, unit, "{parameter} unit");
        assert!(schema.is_animatable, "{parameter} must be animatable");
        assert!(
            schema.enum_options.is_empty(),
            "{parameter} adds no options"
        );
        let numeric = schema
            .numeric
            .as_ref()
            .unwrap_or_else(|| panic!("{parameter} numeric contract"));
        assert_eq!(numeric.len(), 1, "{parameter} channels");
        assert_eq!(numeric[0].hard_range.min, 0.0, "{parameter} min");
        assert_eq!(numeric[0].hard_range.max, 1.0, "{parameter} max");
        assert_eq!(numeric[0].step, Some(0.001), "{parameter} UI step");
    }

    let definition = effect_definition(&EffectType::ColorCompressor).expect("definition");
    assert_eq!(definition.key(), "builtin.color_compressor");
    assert!(definition.supports_visual_evaluation());
    validate_prepared(&fresh).expect("fresh schema validates");

    // Fresh serialization round-trips with the same descriptors and defaults.
    let serialized = serde_json::to_value(&fresh).expect("serialize fresh");
    let reopened: EffectNode = serde_json::from_value(serialized).expect("reopen fresh");
    assert_eq!(reopened, fresh);
    validate_prepared(&reopened).expect("reopened fresh validates");
    assert_eq!(node_grade(&reopened), ColorCompressorGrade::default());
}

#[test]
fn registration_counters_tags_cost_scratch_and_requirements_are_the_reserved_free_pair() {
    let builtins = effect_library_types()
        .into_iter()
        .filter(|effect_type| !matches!(effect_type, EffectType::External(_)))
        .map(|effect_type| effect_type.key())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        builtins.len(),
        191,
        "COL-23 adds the 189th builtin effect; CMT-07 the 190th, COL-01 the 191st"
    );
    assert!(builtins.contains("builtin.color_compressor"));
    assert!(builtins.contains("builtin.gamut_compression"));
    assert_eq!(
        effect_library_types()
            .into_iter()
            .filter(|effect_type| !matches!(effect_type, EffectType::External(_)))
            .count(),
        191,
        "EffectType universe is 191 builtins"
    );
    let colors = crate::effect_category_tree();
    let color = colors.iter().find(|node| node.name == "颜色").expect("颜色 category root");
    let grading = color
        .children
        .iter()
        .find(|node| node.name == "调色")
        .expect("颜色 / 调色 category");
    assert!(grading.effects.contains(&EffectType::ColorCompressor));

    let default_grade = ColorCompressorGrade::default();
    let op = EffectRenderOp::ColorCompressor { grade: default_grade };
    assert_eq!(
        hash_tag(&op),
        199,
        "COL-23 takes the next free hash tag after 198"
    );
    assert_eq!(
        shape_tag(&op),
        199,
        "COL-23 takes the next free shape tag after 198"
    );
    assert_eq!(op.estimated_cost(), 2);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        0
    );
    assert_eq!(op.cache_policy(), crate::EffectCachePolicy::Deterministic);
    assert!(crate::gpu_pipeline::spatial_pass_for(&op).is_none());

    // The previous maximum pair is still COL-14's 198; 199 is free and unique
    // among the already-consumed tags.
    let previous =
        EffectRenderOp::ShadowHighlight { grade: crate::ShadowHighlightGrade::default() };
    assert_eq!(hash_tag(&previous), 198);
    assert_eq!(shape_tag(&previous), 198);
    assert_eq!(hash_tag(&op), hash_tag(&previous) + 1);
    assert_eq!(shape_tag(&op), shape_tag(&previous) + 1);
    for consumed in [1u8, 5, 6, 17, 18, 19, 20, 194, 195, 196, 197, 198] {
        assert_ne!(
            hash_tag(&op),
            consumed,
            "hash tag {consumed} is already used"
        );
        assert_ne!(
            shape_tag(&op),
            consumed,
            "shape tag {consumed} is already used"
        );
    }

    // CPU Float32 only, PixelLocal, deterministic, stateless and current-frame.
    let requirements = crate::graph::render_op_requirements(&op);
    assert_eq!(requirements.execution_modes, EffectExecutionModes::CPU_F32);
    assert_eq!(
        requirements.roi_from_effect_input,
        EffectRoiPropagation::PixelLocal
    );
    assert_eq!(
        requirements.temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(requirements.determinism, EffectDeterminism::Deterministic);
    assert_eq!(
        requirements.resource_lifetime,
        EffectResourceLifetime::Frame
    );
}

#[test]
fn default_and_identity_configurations_emit_no_op_and_keep_pixels_bitwise() {
    let fresh = fresh_node(&[]);
    let graph = build(&fresh).expect("default builds");
    assert_eq!(color_op_count(&graph), 0, "default node emits no op");
    assert_eq!(color_op(&graph), None);
    validate_prepared(&fresh).expect("default prepared");

    let width = 7usize;
    let height = 5usize;
    let pixels = test_frame(width, height);
    let output = run_frame(&fresh, &pixels, width as u32, height as u32, tt(0));
    for (index, (left, right)) in output.iter().zip(pixels.iter()).enumerate() {
        for channel in 0..4 {
            assert_eq!(
                left[channel].to_bits(),
                right[channel].to_bits(),
                "default pixel {index} channel {channel}"
            );
        }
    }

    // Target-only edits with all strengths zero are still the exact identity:
    // no op is emitted and the compiled signature is unchanged.
    let target_only = fresh_node(&[
        ("target_red", float(0.2)),
        ("target_green", float(0.7)),
        ("target_blue", float(0.4)),
    ]);
    assert_eq!(
        color_op_count(&build(&target_only).expect("target-only builds")),
        0
    );
    assert_eq!(signature(&target_only), signature(&fresh));

    // Achromatic target with hue-only compression is identity and emits no op.
    let neutral = fresh_node(&[
        ("target_red", float(0.25)),
        ("target_green", float(0.25)),
        ("target_blue", float(0.25)),
        ("hue_compression", float(1.0)),
    ]);
    assert_eq!(
        color_op_count(&build(&neutral).expect("neutral hue-only builds")),
        0
    );
    assert!(node_grade(&neutral).is_identity());

    // Animating the white default target to a chromatic value wakes a
    // previously inert hue-only node at the exact frame where it becomes
    // chromatic.
    let mut hue_only = fresh_node(&[("hue_compression", float(1.0))]);
    for (parameter, end) in [
        ("target_red", 0.2_f32),
        ("target_green", 0.1),
        ("target_blue", 0.1),
    ] {
        hue_only
            .properties
            .set_keyframe(&path(parameter), Keyframe::linear(tt(0), float(1.0)))
            .expect("white start keyframe");
        hue_only
            .properties
            .set_keyframe(&path(parameter), Keyframe::linear(tt(10), float(end)))
            .expect("chromatic end keyframe");
    }
    let at0 = build_at(&hue_only, tt(0)).expect("t0 builds");
    assert_eq!(
        color_op_count(&at0),
        0,
        "t0 target is white: hue-only is inert"
    );
    let at10 = build_at(&hue_only, tt(10)).expect("t10 builds");
    assert_eq!(
        color_op_count(&at10),
        1,
        "t10 target is chromatic: hue-only is active"
    );
    assert_eq!(
        color_op(&at10),
        Some(grade([0.2, 0.1, 0.1], [1.0, 0.0, 0.0]))
    );
}

#[test]
fn full_strength_graph_returns_target_bits_for_eligible_pixels() {
    let width = 7usize;
    let height = 5usize;
    let pixels = test_frame(width, height);
    let cases = [
        ([0.9_f32, 0.1, 0.1], [1.0_f32; 3]),
        ([0.25_f32, 0.25, 0.25], [0.3_f32, 1.0, 1.0]),
        ([0.0_f32, 0.0, 0.0], [0.7_f32, 1.0, 1.0]),
    ];
    for (target, strengths) in cases {
        let node = fresh_node(&[
            ("target_red", float(target[0])),
            ("target_green", float(target[1])),
            ("target_blue", float(target[2])),
            ("hue_compression", float(strengths[0])),
            ("saturation_compression", float(strengths[1])),
            ("luminance_compression", float(strengths[2])),
        ]);
        assert_eq!(
            color_op(&build(&node).expect("full build")),
            Some(grade(target, strengths))
        );
        let output = run_frame(&node, &pixels, width as u32, height as u32, tt(0));
        for (index, (source, result)) in pixels.iter().zip(output.iter()).enumerate() {
            if source[3].clamp(0.0, 1.0) > 0.0 {
                assert_rgb_bits(
                    [result[0], result[1], result[2]],
                    target,
                    "full-strength eligible pixel target bits",
                );
            } else {
                for channel in 0..4 {
                    assert_eq!(
                        result[channel].to_bits(),
                        source[channel].to_bits(),
                        "zero-coverage pixel {index} must stay bit-identical"
                    );
                }
            }
            if source[3].clamp(0.0, 1.0) > 0.0 {
                assert_eq!(result[3].to_bits(), source[3].to_bits(), "alpha preserved");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Authored graph: direct oracle, animation, placement and hash
// ---------------------------------------------------------------------------

#[test]
fn authored_graph_matches_grade_and_frame_oracle_and_animated_controls_change_pixels() {
    let node = fresh_node(&[
        ("target_red", float(0.9)),
        ("target_green", float(0.1)),
        ("target_blue", float(0.1)),
        ("hue_compression", float(0.5)),
        ("saturation_compression", float(0.5)),
        ("luminance_compression", float(0.5)),
    ]);
    let grader = node_grade(&node);
    assert_eq!(grader, grade([0.9, 0.1, 0.1], [0.5, 0.5, 0.5]));
    let graph = build(&node).expect("active build");
    assert_eq!(color_op(&graph), Some(grader));
    assert_eq!(color_op_count(&graph), 1);

    let width = 7usize;
    let height = 5usize;
    let pixels = test_frame(width, height);
    let actual = run_frame(&node, &pixels, width as u32, height as u32, tt(0));
    let compiled = compile_clip_effect_graph(std::slice::from_ref(&node), &[], tt(0), WS)
        .expect("compile active node");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    let mut expected = pixels.clone();
    assert!(color_compressor_frame_f32(
        &mut expected,
        width,
        height,
        &grader
    ));
    assert_eq!(
        actual, expected,
        "graph CPU path equals the frame reference bitwise"
    );

    // Per-pixel: positive-coverage pixels match grade.apply and alpha is never
    // written; non-positive coverage pixels are bit-identical.
    for (index, (source, result)) in pixels.iter().zip(actual.iter()).enumerate() {
        assert_eq!(
            result[3].to_bits(),
            source[3].to_bits(),
            "alpha preserved at pixel {index}"
        );
        if source[3].clamp(0.0, 1.0) > 0.0 {
            let rgb = grader.apply([source[0], source[1], source[2]]);
            assert_rgb_bits([result[0], result[1], result[2]], rgb, "grade.apply oracle");
        } else {
            for channel in 0..4 {
                assert_eq!(
                    result[channel].to_bits(),
                    source[channel].to_bits(),
                    "non-positive coverage pixel {index} channel {channel}"
                );
            }
        }
    }

    // Two keyframed times with different target and strength values yield
    // different grades, signatures and pixels, and each time matches the
    // direct oracle at that exact time.
    let start = [
        ("target_red", 0.9_f32),
        ("target_green", 0.1),
        ("target_blue", 0.1),
        ("hue_compression", 0.5),
        ("saturation_compression", 0.5),
        ("luminance_compression", 0.5),
    ];
    let end = [
        ("target_red", 0.2_f32),
        ("target_green", 0.6),
        ("target_blue", 0.8),
        ("hue_compression", 0.9),
        ("saturation_compression", 0.1),
        ("luminance_compression", 0.95),
    ];
    let mut animated = fresh_node(&[]);
    for ((parameter, begin), (_, finish)) in start.into_iter().zip(end) {
        animated
            .properties
            .set_keyframe(&path(parameter), Keyframe::linear(tt(0), float(begin)))
            .expect("start keyframe");
        animated
            .properties
            .set_keyframe(&path(parameter), Keyframe::linear(tt(10), float(finish)))
            .expect("end keyframe");
    }
    let at0 = node_grade_at(&animated, tt(0));
    let at10 = node_grade_at(&animated, tt(10));
    assert_eq!(at0, grader, "animated start equals the static baseline");
    assert_eq!(
        at10,
        grade([0.2, 0.6, 0.8], [0.9, 0.1, 0.95]),
        "animated end evaluates the exact authored controls"
    );
    let mid = node_grade_at(&animated, tt(5));
    assert_ne!(mid, at0);
    assert_ne!(mid, at10);
    assert_ne!(
        signature_in(&animated, tt(0), WS),
        signature_in(&animated, tt(5), WS)
    );
    assert_ne!(
        signature_in(&animated, tt(5), WS),
        signature_in(&animated, tt(10), WS)
    );
    for (time, expected_grade) in [(tt(0), at0), (tt(5), mid), (tt(10), at10)] {
        let frame = run_frame(&animated, &pixels, width as u32, height as u32, time);
        let mut oracle = pixels.clone();
        assert!(color_compressor_frame_f32(
            &mut oracle,
            width,
            height,
            &expected_grade
        ));
        assert_eq!(frame, oracle, "animated frame matches oracle at {time:?}");
        assert_eq!(
            color_op(&build_at(&animated, time).expect("animated build")),
            Some(expected_grade)
        );
    }
    let frame0 = run_frame(&animated, &pixels, width as u32, height as u32, tt(0));
    let frame10 = run_frame(&animated, &pixels, width as u32, height as u32, tt(10));
    assert_ne!(frame0, frame10, "animated controls reach pixels");
}

#[test]
fn placement_namespacing_keeps_parameter_ids_evaluation_and_signature() {
    let unplaced = fresh_node(&[
        ("target_red", float(0.3)),
        ("target_green", float(0.6)),
        ("target_blue", float(0.2)),
        ("hue_compression", float(0.4)),
        ("saturation_compression", float(0.6)),
        ("luminance_compression", float(0.2)),
    ]);
    let mut placed = unplaced.clone();
    placed.instantiate_for_clip("色彩压缩".to_owned());
    assert!(
        placed
            .properties
            .iter()
            .all(|(stored_path, _)| *stored_path != path("target_red")
                && stored_path.contains("color_compressor")),
        "clip placement must namespace authoring paths"
    );
    for parameter in COLOR_COMPRESSOR_PARAMETER_IDS {
        assert_eq!(
            placed
                .properties
                .iter()
                .filter(|(_, property)| property.descriptor.parameter_id() == &id(parameter))
                .count(),
            1,
            "placed {parameter} keeps its definition-stable identity"
        );
    }
    validate_prepared(&placed).expect("placed node validates");
    assert_eq!(node_grade(&placed), node_grade(&unplaced));
    assert_eq!(signature(&placed), signature(&unplaced));
    let pixels = test_frame(5, 4);
    assert_eq!(
        run_frame(&placed, &pixels, 5, 4, tt(0)),
        run_frame(&unplaced, &pixels, 5, 4, tt(0)),
        "placement changes no pixels"
    );

    // Editing a placed node by stable parameter id is found and reaches the
    // grade/hash; there are no path-based aliases.
    let mut edited = placed.clone();
    edited
        .set_static_value_by_parameter(&id("target_red"), float(0.75))
        .expect("edit placed target_red");
    assert_eq!(node_grade(&edited).parameters().target_red, 0.75);
    assert_ne!(signature(&edited), signature(&placed));
    assert_eq!(
        color_op(&build(&edited).expect("edited placed build")),
        Some(node_grade(&edited))
    );
}

#[test]
fn hash_payload_is_tag_199_plus_six_bits_and_ignores_working_space() {
    let base = fresh_node(&[
        ("target_red", float(0.9)),
        ("target_green", float(0.15)),
        ("target_blue", float(0.1)),
        ("hue_compression", float(0.5)),
        ("saturation_compression", float(0.5)),
        ("luminance_compression", float(0.5)),
    ]);
    let base_grade = node_grade(&base);
    let base_op = EffectRenderOp::ColorCompressor { grade: base_grade };
    let bytes = op_hash_bytes(&base_op);
    assert_eq!(bytes.len(), 25, "tag byte + six f32 bit patterns");
    assert_eq!(bytes[0], 199);
    let expected_bits = [0.9_f32, 0.15, 0.1, 0.5, 0.5, 0.5]
        .into_iter()
        .flat_map(|value| value.to_bits().to_ne_bytes())
        .collect::<Vec<_>>();
    assert_eq!(
        &bytes[1..],
        expected_bits.as_slice(),
        "schema-order payload"
    );

    // Every one of the six controls changes the op hash and, because the base
    // grade is active, the compiled graph signature.
    let base_signature = signature(&base);
    let changed: [(&str, f32); 6] = [
        ("target_red", 0.8),
        ("target_green", 0.25),
        ("target_blue", 0.2),
        ("hue_compression", 0.6),
        ("saturation_compression", 0.4),
        ("luminance_compression", 0.7),
    ];
    for (parameter, value) in changed {
        let variant = fresh_node(&[
            (
                "target_red",
                float(if parameter == "target_red" {
                    value
                } else {
                    0.9
                }),
            ),
            (
                "target_green",
                float(if parameter == "target_green" {
                    value
                } else {
                    0.15
                }),
            ),
            (
                "target_blue",
                float(if parameter == "target_blue" {
                    value
                } else {
                    0.1
                }),
            ),
            (
                "hue_compression",
                float(if parameter == "hue_compression" {
                    value
                } else {
                    0.5
                }),
            ),
            (
                "saturation_compression",
                float(if parameter == "saturation_compression" {
                    value
                } else {
                    0.5
                }),
            ),
            (
                "luminance_compression",
                float(if parameter == "luminance_compression" {
                    value
                } else {
                    0.5
                }),
            ),
        ]);
        let variant_grade = node_grade(&variant);
        let variant_bytes =
            op_hash_bytes(&EffectRenderOp::ColorCompressor { grade: variant_grade });
        assert_ne!(
            variant_bytes, bytes,
            "{parameter} must change the hash payload"
        );
        assert_ne!(
            signature(&variant),
            base_signature,
            "{parameter} must change the graph signature"
        );
        assert_eq!(
            color_op(&build(&variant).expect("variant build")),
            Some(variant_grade),
            "{parameter} must reach the emitted op"
        );
    }

    // No working-space state is compiled: op bytes, compiled signature, grade
    // and pixels are identical under every WorkingColorSpace.
    let pixels = test_frame(6, 4);
    for space in [
        WorkingColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg,
    ] {
        let grade_in_space = color_compressor_grade_from_node(&base, tt(0)).expect("grade");
        assert_eq!(grade_in_space, base_grade);
        assert_eq!(
            op_hash_bytes(&EffectRenderOp::ColorCompressor { grade: grade_in_space }),
            bytes
        );
        assert_eq!(signature_in(&base, tt(0), space), base_signature);
        assert_eq!(
            run_frame_in(&base, &pixels, 6, 4, tt(0), space),
            run_frame_in(&base, &pixels, 6, 4, tt(0), WS),
            "pixels must be independent of the working space {space:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Fail-closed authoring, validation, requirements and CPU execution
// ---------------------------------------------------------------------------

#[test]
fn malformed_bags_fail_closed_at_grade_build_and_prepared_with_parameter_names() {
    let base = fresh_node(&[
        ("target_red", float(0.4)),
        ("target_green", float(0.5)),
        ("target_blue", float(0.6)),
        ("hue_compression", float(0.2)),
        ("saturation_compression", float(0.3)),
        ("luminance_compression", float(0.4)),
    ]);
    validate_prepared(&base).expect("base validates");
    assert!(color_op(&build(&base).expect("base build")).is_some());

    // Missing keys name themselves in the grade reader, the prepared schema
    // gate and graph build; nothing is defaulted or backfilled.
    for parameter in COLOR_COMPRESSOR_PARAMETER_IDS {
        let partial = remove(&base, parameter);
        assert_eq!(
            color_compressor_grade_from_node(&partial, tt(0)),
            Err(ColorCompressorError::MissingParameter { parameter })
        );
        let error = validate_prepared(&partial).expect_err("partial must fail prepared");
        invalid(&error, parameter);
        let error = build(&partial).expect_err("partial must fail graph build");
        invalid(&error, parameter);
    }

    // Extra keys are rejected by the exact-bound gate and named as unexpected.
    let extra = with_unknown_key(&base);
    let error = validate_prepared(&extra).expect_err("extra key must fail prepared");
    invalid(&error, "bogus");
    let error = build(&extra).expect_err("extra key must fail graph build");
    invalid(&error, "bogus");

    // Duplicate parameter identities fail the author-state gate and name the
    // duplicated parameter via the Color Compressor validation bridge.
    let duplicate = with_duplicate_identity(&base);
    let error = validate_prepared(&duplicate).expect_err("duplicate must fail prepared");
    invalid(&error, "target_red");
    let error = build(&duplicate).expect_err("duplicate must fail graph build");
    invalid(&error, "target_red");

    // Wrong value types, non-finite numbers and out-of-range values all fail
    // closed with the failing parameter named; authored values are never
    // clamped or replaced by defaults.
    for parameter in COLOR_COMPRESSOR_PARAMETER_IDS {
        for value in [
            serde_json::json!({"Bool": true}),
            serde_json::json!({"Enum": "x"}),
        ] {
            let wrong_type = replace(&base, parameter, value);
            assert_eq!(
                color_compressor_grade_from_node(&wrong_type, tt(0)),
                Err(ColorCompressorError::WrongType { parameter })
            );
            let error = validate_prepared(&wrong_type).expect_err("wrong type prepared");
            invalid(&error, parameter);
            let error = build(&wrong_type).expect_err("wrong type build");
            invalid(&error, parameter);
        }
        for raw in [1.0e39_f64, -1.0e39_f64] {
            let nonfinite = replace(&base, parameter, serde_json::json!({"Float": raw}));
            assert_eq!(
                color_compressor_grade_from_node(&nonfinite, tt(0)),
                Err(ColorCompressorError::NonFinite { parameter })
            );
            let error = validate_prepared(&nonfinite).expect_err("non-finite prepared");
            invalid(&error, parameter);
            let error = build(&nonfinite).expect_err("non-finite build");
            invalid(&error, parameter);
        }
        for raw in [-0.000_1_f64, 1.000_1_f64, -1.0_f64, 2.0_f64] {
            let out_of_range = replace(&base, parameter, serde_json::json!({"Float": raw}));
            assert_eq!(
                color_compressor_grade_from_node(&out_of_range, tt(0)),
                Err(ColorCompressorError::OutOfRange { parameter })
            );
            let error = validate_prepared(&out_of_range).expect_err("out-of-range prepared");
            invalid(&error, parameter);
            let error = build(&out_of_range).expect_err("out-of-range build");
            invalid(&error, parameter);
        }
    }

    // Invalid targets still fail when all strengths are zero; an invalid
    // luminance strength still fails for an achromatic target that makes hue
    // compression inert.
    let zero_strength_bad_target = replace(
        &fresh_node(&[]),
        "target_red",
        serde_json::json!({"Float": 2.0}),
    );
    let error = build(&zero_strength_bad_target).expect_err("invalid target identity must fail");
    invalid(&error, "target_red");
    let inert_hue_bad_luminance = replace(
        &fresh_node(&[
            ("target_red", float(0.5)),
            ("target_green", float(0.5)),
            ("target_blue", float(0.5)),
            ("hue_compression", float(1.0)),
        ]),
        "luminance_compression",
        serde_json::json!({"Float": 2.0}),
    );
    let error = build(&inert_hue_bad_luminance).expect_err("invalid inert identity must fail");
    invalid(&error, "luminance_compression");

    // Several bad values fail on the first schema-order parameter.
    let mut multi_bad = serde_json::to_value(&base).expect("serialize base");
    {
        let bag = multi_bad["properties"]["properties"].as_object_mut().expect("property map");
        bag.get_mut(&path("target_red"))
            .expect("target_red path")
            .as_object_mut()
            .expect("property object")
            .insert("static_value".into(), serde_json::json!({"Float": 1.0e39}));
        bag.get_mut(&path("target_green"))
            .expect("target_green path")
            .as_object_mut()
            .expect("property object")
            .insert("static_value".into(), serde_json::json!({"Float": 2.0}));
    }
    let multi_bad: EffectNode = serde_json::from_value(multi_bad).expect("deserialize multi bad");
    assert_eq!(
        color_compressor_grade_from_node(&multi_bad, tt(0)),
        Err(ColorCompressorError::NonFinite { parameter: "target_red" })
    );
    let error = build(&multi_bad).expect_err("multi-bad build");
    invalid(&error, "target_red");

    // Another effect type is rejected before any property is read.
    let other = EffectNode::with_defaults(EffectType::BasicCorrection);
    assert_eq!(
        color_compressor_grade_from_node(&other, tt(0)),
        Err(ColorCompressorError::WrongEffectType)
    );
}

#[test]
fn invalid_animated_frames_fail_closed_at_the_exact_time() {
    let mut node = fresh_node(&[
        ("target_red", float(0.9)),
        ("target_green", float(0.1)),
        ("target_blue", float(0.1)),
        ("saturation_compression", float(0.5)),
    ]);
    node.properties
        .set_keyframe(
            &path("hue_compression"),
            Keyframe::linear(tt(0), float(0.0)),
        )
        .expect("valid start keyframe");
    node.properties
        .set_keyframe(
            &path("hue_compression"),
            Keyframe::linear(tt(10), float(0.2)),
        )
        .expect("valid end keyframe");
    // The public keyframe writer already rejects out-of-range values, so build
    // the malformed persisted state directly: a type-compatible Number(2.0)
    // keyframe outside the hard range. The exact-time reader must fail closed
    // at t=10 while t=0 still evaluates the authored 0.0, and the prepared
    // author-state gate must reject the bag with the parameter named.
    let mut serialized = serde_json::to_value(&node).expect("serialize animated node");
    let keyframes = serialized["properties"]["properties"][path("hue_compression")]["channels"][0]
        ["keyframes"]
        .as_array_mut()
        .expect("hue_compression keyframe array");
    keyframes
        .last_mut()
        .expect("hue_compression end keyframe")
        .as_object_mut()
        .expect("keyframe object")
        .insert(
            "value".to_owned(),
            serde_json::json!({"kind": "number", "value": 2.0}),
        );
    let node: EffectNode =
        serde_json::from_value(serialized).expect("deserialize out-of-range animated node");

    assert!(color_compressor_grade_from_node(&node, tt(0)).is_ok());
    assert_eq!(
        color_compressor_grade_from_node(&node, tt(10)),
        Err(ColorCompressorError::OutOfRange { parameter: "hue_compression" })
    );
    for time in [tt(0), tt(10)] {
        let error = build_at(&node, time).expect_err("prepared gate must reject the bad keyframe");
        invalid(&error, "hue_compression");
    }
    let error = validate_prepared(&node).expect_err("prepared schema gate rejects bad keyframe");
    invalid(&error, "hue_compression");
}

#[test]
fn requirements_names_gpu_refusal_and_u8_requires_float32_are_typed_and_cpu_only() {
    let fresh = fresh_node(&[
        ("target_red", float(0.9)),
        ("target_green", float(0.1)),
        ("target_blue", float(0.1)),
        ("hue_compression", float(0.5)),
        ("saturation_compression", float(0.5)),
        ("luminance_compression", float(0.5)),
    ]);
    let grade = node_grade(&fresh);
    let op = EffectRenderOp::ColorCompressor { grade };
    assert_eq!(op.estimated_cost(), 2);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        0
    );
    assert!(crate::gpu_pipeline::spatial_pass_for(&op).is_none());

    // Operation names for diagnostics and the execution/temporal registries.
    assert_eq!(
        crate::execution::effect_render_op_name(&op),
        "color_compressor"
    );
    assert_eq!(crate::gpu_plan::operation_name(&op), "color_compressor");
    assert_eq!(
        crate::temporal_execution::render_op_name(&op),
        "color_compressor"
    );

    // No GPU point kind exists: direct lowering reaches the typed unsupported
    // blocker with the op name, never a fused point op.
    let lowered = crate::gpu_plan::lower_point_op(EffectGraphNodeId(0), &op)
        .expect_err("Color Compressor must not lower to a GPU point op");
    assert!(matches!(
        lowered,
        crate::EffectGpuPlanBlocker::UnsupportedOperation { op: "color_compressor", .. }
    ));

    // The compiled fresh graph is CPU Float32 only: GPU admission and whole-
    // graph lowering fail, while the CPU Float32 path runs.
    let compiled = compile_clip_effect_graph(std::slice::from_ref(&fresh), &[], tt(0), WS)
        .expect("compile active Color Compressor");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    match compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32,
        )
        .expect_err("Color Compressor is CPU-only")
    {
        crate::EffectExecutionAdmissionError::ExecutionModeNotAdmitted { backend, .. } => {
            assert_eq!(backend, EffectProcessingBackend::Gpu);
        }
        other => panic!("unexpected GPU admission error: {other:?}"),
    }
    assert!(
        lower_effect_graph_to_gpu_plan(&compiled).is_err(),
        "CPU-only Color Compressor cannot lower to a whole-graph GPU point plan"
    );
    assert!(
        apply_compiled_effect_graph(&[0u8; 4], 1, 1, &compiled, 0).is_err(),
        "compiled U8 route refuses the CPU-only Float32 op"
    );

    // Raw RGBA8 op arm refuses explicitly with the op name and
    // `requires_float32`, without touching the buffer.
    let mut u8_buffer = vec![37u8; 4];
    let u8_error = crate::adjustment::apply_render_op(&mut u8_buffer, 1, 1, &op, 0)
        .expect_err("Color Compressor must refuse RGBA8");
    match u8_error {
        crate::EffectExecutionError::InvalidRenderParameter { op, parameter } => {
            assert_eq!(op, "color_compressor");
            assert_eq!(parameter, "requires_float32");
        }
        other => panic!("unexpected u8 error: {other:?}"),
    }
    assert_eq!(u8_buffer, vec![37u8; 4]);

    // Heterogeneous CPU scratch accounting charges zero frame-equivalents and
    // recognises the new op as a supported CPU scalar node.
    let graph = build(&fresh).expect("active graph");
    let node = graph
        .nodes
        .iter()
        .find(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ColorCompressor { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::ColorCompressor { .. },
                        ..
                    }
            )
        })
        .expect("Color Compressor graph node");
    assert_eq!(
        crate::heterogeneous_execution::cpu_node_scratch_frames(node).expect("scratch accounting"),
        0
    );
}

#[test]
fn cpu_graph_kernel_parity_honours_alpha_and_cancellation_checkpoints() {
    let node = fresh_node(&[
        ("target_red", float(0.9)),
        ("target_green", float(0.1)),
        ("target_blue", float(0.1)),
        ("hue_compression", float(0.5)),
        ("saturation_compression", float(0.5)),
        ("luminance_compression", float(0.5)),
    ]);
    let grader = node_grade(&node);
    let op = EffectRenderOp::ColorCompressor { grade: grader };

    // A valid finite frame with zero, tiny, fractional and full coverage; the
    // graph CPU path must equal the frame helper pixel for pixel, including
    // exact alpha preservation and untouched transparent pixels.
    let width = 7usize;
    let height = 5usize;
    let original = test_frame(width, height);
    let graph_output = run_frame(&node, &original, width as u32, height as u32, tt(0));
    let mut reference = original.clone();
    assert!(color_compressor_frame_f32(
        &mut reference,
        width,
        height,
        &grader
    ));
    assert_eq!(graph_output, reference);
    for (index, (source, result)) in original.iter().zip(graph_output.iter()).enumerate() {
        assert_eq!(
            result[3].to_bits(),
            source[3].to_bits(),
            "alpha at pixel {index}"
        );
        if source[3].clamp(0.0, 1.0) == 0.0 {
            for channel in 0..4 {
                assert_eq!(
                    result[channel].to_bits(),
                    source[channel].to_bits(),
                    "transparent pixel {index} channel {channel} untouched"
                );
            }
        }
    }

    // Cancellation: 5,000 pixels split into two 4,096-pixel checkpoint chunks;
    // the second checkpoint cancels and propagates the caller's error.
    let large = vec![[0.8_f32, 0.2, 0.1, 1.0]; 5_000];
    let mut chunked = large.clone();
    let mut checkpoint_calls = 0usize;
    let result = crate::adjustment::apply_render_op_f32_controlled(
        &mut chunked,
        100,
        50,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut || {
            checkpoint_calls += 1;
            if checkpoint_calls >= 2 {
                Err("cancel")
            } else {
                Ok(())
            }
        },
    );
    assert!(
        result.is_err(),
        "second checkpoint must cancel chunked execution"
    );
    assert_eq!(
        checkpoint_calls, 2,
        "5,000 pixels split into two 4096-chunk checkpoints"
    );

    // A non-cancelled controlled run equals the independent frame helper and is
    // deterministic; the cancelled buffer above was caller-owned and is not
    // published by the helper.
    let mut controlled = large.clone();
    let mut never_cancel = || Ok::<(), &'static str>(());
    let applied = crate::adjustment::apply_render_op_f32_controlled(
        &mut controlled,
        100,
        50,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut never_cancel,
    )
    .expect("controlled full run");
    assert!(applied);
    let mut frame = large.clone();
    assert!(color_compressor_frame_f32(&mut frame, 100, 50, &grader));
    assert_eq!(
        controlled, frame,
        "controlled op equals the frame helper bitwise"
    );

    // HDR/negative and non-finite samples through the raw controlled point
    // helper: non-identity grades clamp finite extended RGB and pass non-finite
    // RGB through untouched; alpha and non-positive coverage follow the shared
    // point-grade gate.
    let pixels = [
        [1.25, -0.1, 0.5, 1.0],
        [f32::NAN, 0.2, 0.3, 1.0],
        [0.2, f32::INFINITY, 0.3, 1.0],
        [0.2, 0.3, f32::NEG_INFINITY, 1.0],
        [1.25, -0.1, 0.5, 0.0],
        [1.25, -0.1, 0.5, -0.25],
        [1.25, -0.1, 0.5, f32::NAN],
        [0.8, 0.2, 0.1, 0.000_001],
    ];
    let mut raw = pixels.to_vec();
    let mut never_cancel = || Ok::<(), &'static str>(());
    assert!(crate::adjustment::apply_render_op_f32_controlled(
        &mut raw,
        8,
        1,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut never_cancel,
    )
    .expect("raw controlled op"));
    for index in 1..4 {
        for channel in 0..4 {
            assert_eq!(
                raw[index][channel].to_bits(),
                pixels[index][channel].to_bits(),
                "raw non-finite pixel {index} channel {channel}"
            );
        }
    }
    for index in [4, 5, 6] {
        for channel in 0..4 {
            assert_eq!(
                raw[index][channel].to_bits(),
                pixels[index][channel].to_bits(),
                "raw non-positive coverage pixel {index} channel {channel}"
            );
        }
    }
    let tiny_grade = grader.apply([0.8, 0.2, 0.1]);
    assert_eq!(
        raw[7],
        [tiny_grade[0], tiny_grade[1], tiny_grade[2], 0.000_001],
        "tiny positive coverage is processed and alpha preserved"
    );
    assert_eq!(
        [raw[0][0], raw[0][1], raw[0][2]],
        grader.apply([1.0, 0.0, 0.5]),
        "finite HDR/negative RGB is clamped before HSL"
    );
    assert_eq!(raw[0][3], 1.0);
    assert_eq!(
        raw[7][..3],
        grader.apply([0.8, 0.2, 0.1]),
        "positive coverage is processed"
    );
}

// ---------------------------------------------------------------------------
// CMT-08 / legacy Gamut Compression stay separate and untouched
// ---------------------------------------------------------------------------

#[test]
fn legacy_gamut_compression_and_cmt08_keep_their_own_bags_ops_and_tags() {
    // Fresh CMT-08 still has exactly its four-property bag and emits the
    // GamutLimiter op (hash/shape 196), never a Color Compressor op.
    let gamut = EffectNode::with_defaults(EffectType::GamutCompression);
    let names = gamut
        .properties
        .iter()
        .map(|(_, property)| property.descriptor.schema.parameter_id.as_str().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        names.len(),
        4,
        "CMT-08 fresh bag stays exactly four properties"
    );
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        [
            "mondrian.effect.builtin.gamut_compression.amount",
            "mondrian.effect.builtin.gamut_compression.current_gamma",
            "mondrian.effect.builtin.gamut_compression.current_gamut",
            "mondrian.effect.builtin.gamut_compression.limiting_gamut",
        ]
    );
    let gamut_graph = build_effect_render_graph(std::slice::from_ref(&gamut), tt(0), WS)
        .expect("fresh CMT-08 builds");
    // The fresh CMT-08 default is a non-identity Limiter; no Color Compressor
    // op may appear and the old four-property dialect is not classified as a
    // Color Compressor bag.
    assert_eq!(
        gamut_graph
            .nodes
            .iter()
            .filter(|node| matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ColorCompressor { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::ColorCompressor { .. },
                        ..
                    }
            ))
            .count(),
        0
    );
    assert!(gamut_graph.nodes.iter().any(|node| matches!(
        &node.kind,
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::GamutLimiter { .. }, .. }
            | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::GamutLimiter { .. }, .. }
    )));
    assert_eq!(
        effect_definition(&EffectType::GamutCompression)
            .expect("Gamut Compression definition")
            .key(),
        "builtin.gamut_compression"
    );

    // The frozen legacy amount-only bag still builds the legacy
    // GamutCompression op (hash 16 / shape 17) and never migrates to the new
    // effect or to the CMT-08 Limiter op.
    let mut legacy = EffectNode::with_defaults(EffectType::GamutCompression);
    legacy.properties = crate::effect::legacy_gamut_compression_properties();
    legacy
        .set_static_value_by_parameter(
            &EffectType::GamutCompression.parameter_id("amount").expect("amount id"),
            PropertyValue::Float(0.5),
        )
        .expect("legacy amount");
    let legacy_graph = build_effect_render_graph(std::slice::from_ref(&legacy), tt(0), WS)
        .expect("legacy gamut builds");
    let mut saw_legacy = false;
    for node in &legacy_graph.nodes {
        match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::GamutCompression { .. },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::GamutCompression { .. },
                ..
            } => saw_legacy = true,
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::GamutLimiter { .. }, ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::GamutLimiter { .. }, ..
            }
            | EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::ColorCompressor { .. }, ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::ColorCompressor { .. },
                ..
            } => panic!("legacy amount-only bag must not migrate to a Limiter/Compressor op"),
            _ => {}
        }
    }
    assert!(
        saw_legacy,
        "legacy amount-only bag keeps the legacy GamutCompression op"
    );

    // The new key does not share or alias any Gamut Compression property id,
    // and its six properties are self-contained under its own namespace.
    for parameter in COLOR_COMPRESSOR_PARAMETER_IDS {
        assert_eq!(
            id(parameter).as_str(),
            format!("mondrian.effect.builtin.color_compressor.{parameter}")
        );
        assert!(gamut
            .properties
            .property(&EffectType::GamutCompression.property_path(parameter))
            .is_none());
        assert!(fresh_node(&[]).properties.property(&path(parameter)).is_some());
    }
    assert_ne!(
        EffectType::ColorCompressor.key(),
        EffectType::GamutCompression.key(),
        "COL-23 is a separate builtin, not a CMT-08 dialect"
    );
}
