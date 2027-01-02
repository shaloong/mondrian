//! Shadow/Highlight authoring, validation, hashing, CPU graph execution,
//! placement, routing and fail-closed GPU admission.
//!
//! This is the disclosed Mondrian clean-room contract: luma-percentile trim
//! and stretch, repeat-edge clamped box means, linear tonal masks, a
//! frame-local histogram auto-amount heuristic, multiplicative shadow/
//! highlight gain, saturation of changed pixels, a midtone luma curve and a
//! final blend. All 14 controls are covered, including the two temporal controls.
//! Temporal execution is tested by `col14b_shadow_highlight_temporal_tests.rs`.

use std::hash::{Hash, Hasher};

use crate::{
    apply_compiled_effect_graph, apply_compiled_effect_graph_rgba_f32, build_effect_render_graph,
    compile_clip_effect_graph, compile_reference_effect_graph,
    compiled_effect_graph_supports_rgba_f32, effect_definition, instantiate_effect_node,
    lower_effect_graph_to_gpu_plan, shadow_highlight_frame_f32, shadow_highlight_grade_from_node,
    EffectColorDomain, EffectDeterminism, EffectExecutionModes, EffectFloatFrameView,
    EffectFrameExtent, EffectGraphBuildError, EffectGraphNodeId, EffectGraphNodeKind, EffectNode,
    EffectNodeExt, EffectProcessingBackend, EffectRenderGraph, EffectRenderOp, EffectRenderPlan,
    EffectRoiPropagation, EffectTemporalInputExtent, EffectType, EffectValueFormat,
    EffectWorkingPrecision, HighlightRecoveryGrade, ShadowHighlightError, ShadowHighlightGrade,
    ShadowHighlightParameters, SHADOW_HIGHLIGHT_DEFAULT_AUTO_AMOUNTS,
    SHADOW_HIGHLIGHT_DEFAULT_SCENE_DETECTION, SHADOW_HIGHLIGHT_DEFAULT_TEMPORAL_SMOOTHING,
    SHADOW_HIGHLIGHT_PARAMETER_IDS,
};
use mondrian_core::{
    automation::{Keyframe, PropertyDescriptor},
    ColorFrameAlpha, ImageSampling, ParameterUnit, PropertyValue, PropertyValueType, TimelineTime,
    WorkingColorSpace,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("time")
}

fn path(parameter: &str) -> String {
    EffectType::HighlightRecovery.property_path(parameter)
}

fn id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::HighlightRecovery
        .parameter_id(parameter)
        .expect("Highlight Recovery parameter id")
}

fn float(value: f32) -> PropertyValue {
    PropertyValue::Float(value)
}

fn boolean(value: bool) -> PropertyValue {
    PropertyValue::Bool(value)
}

fn fresh_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::HighlightRecovery);
    for (parameter, value) in params {
        effect
            .set_static_value_by_parameter(&id(parameter), value.clone())
            .expect("set fresh param");
    }
    effect
}

fn retired_controls() -> EffectNode {
    let mut effect = EffectNode::new(EffectType::HighlightRecovery);
    for (name, label, min, max) in [
        ("threshold", "起始阈值", 0., 16.),
        ("rolloff", "过渡宽度", 0.01, 16.),
        ("strength", "恢复强度", 0., 1.),
    ] {
        use mondrian_core::automation::{
            ParameterInvalidValuePolicy, ParameterNumericContract, ParameterNumericRange,
        };
        let range = ParameterNumericRange::new(min, max).unwrap();
        let contract = ParameterNumericContract::new(
            range,
            range,
            Some(0.01),
            ParameterInvalidValuePolicy::Reject,
        )
        .unwrap();
        let descriptor = PropertyDescriptor::new(path(name), label, float(1.))
            .with_parameter_id(id(name))
            .with_numeric_contract(ParameterUnit::Unitless, contract);
        effect.define_property(descriptor);
    }
    effect
}

fn reject_layout(node: &EffectNode) {
    let restored: EffectNode = serde_json::from_slice(&serde_json::to_vec(node).unwrap()).unwrap();
    assert!(shadow_highlight_grade_from_node(&restored, tt(0), WS).is_err());
    assert!(matches!(
        build(&restored),
        Err(EffectGraphBuildError::InvalidAuthorState { .. })
    ));
    assert!(matches!(
        validate_prepared(&restored),
        Err(EffectGraphBuildError::InvalidAuthorState { .. })
    ));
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
    let descriptor = PropertyDescriptor::new(
        EffectType::HighlightRecovery.property_path("bogus"),
        "Bogus",
        PropertyValue::Float(0.0),
    );
    node.define_property(descriptor);
    node
}

fn with_duplicate_identity(effect: &EffectNode) -> EffectNode {
    let mut node = effect.clone();
    let descriptor = PropertyDescriptor::new(
        path("duplicate"),
        "Duplicate shadow amount",
        PropertyValue::Float(1.0),
    )
    .with_parameter_id(id("shadow_amount"));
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

fn shadow_op(graph: &EffectRenderGraph) -> Option<ShadowHighlightGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::ShadowHighlight { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::ShadowHighlight { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn shadow_op_count(graph: &EffectRenderGraph) -> usize {
    graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ShadowHighlight { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::ShadowHighlight { .. },
                        ..
                    }
            )
        })
        .count()
}

fn temporal_ops(
    graph: &EffectRenderGraph,
) -> Vec<(ShadowHighlightGrade, crate::AutoCorrectTemporalPlan)> {
    graph
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::ShadowHighlightTemporal { grade, plan },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::ShadowHighlightTemporal { grade, plan },
                ..
            } => Some((*grade, *plan)),
            _ => None,
        })
        .collect()
}

fn recovery_op(graph: &EffectRenderGraph) -> Option<HighlightRecoveryGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::HighlightRecovery { grade },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::HighlightRecovery { grade },
            ..
        } => Some(*grade),
        _ => None,
    })
}

fn node_grade(effect: &EffectNode) -> ShadowHighlightGrade {
    shadow_highlight_grade_from_node(effect, tt(0), WS).expect("grade")
}

fn node_grade_at(effect: &EffectNode, time: TimelineTime) -> ShadowHighlightGrade {
    shadow_highlight_grade_from_node(effect, time, WS).expect("grade at time")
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

fn signature_at(effect: &EffectNode, time: TimelineTime) -> u64 {
    compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, WS)
        .expect("compile")
        .signature_hash()
}

fn signature(effect: &EffectNode) -> u64 {
    signature_at(effect, tt(0))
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

fn run_ops(
    ops: Vec<EffectRenderOp>,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
) -> Vec<[f32; 4]> {
    let compiled = compile_reference_effect_graph(&EffectRenderPlan { ops })
        .expect("reference compiled graph");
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
        .expect("execute reference graph")
        .pixels()
        .to_vec()
}

fn test_frame(width: usize, height: usize) -> Vec<[f32; 4]> {
    let mut frame = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            let u = x as f32 / (width - 1).max(1) as f32;
            let v = y as f32 / (height - 1).max(1) as f32;
            let alpha = match (x + 2 * y) % 9 {
                0 => 0.0,
                1 => 0.25,
                4 => 0.5,
                _ => 1.0,
            };
            frame.push([
                -0.2 + 1.8 * u + 0.15 * v,
                0.05 + 1.1 * v - 0.1 * u,
                0.15 + 0.6 * (u * v) + 0.25 * (1.0 - v),
                alpha,
            ]);
        }
    }
    frame
}

fn default_grouped_schema() -> Vec<(String, String, String)> {
    let fresh = EffectNode::with_defaults(EffectType::HighlightRecovery);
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
    let definition = effect_definition(&EffectType::HighlightRecovery).expect("definition");
    crate::prepared::validate_effect_schema_in_project(effect, &definition, None)
}

// ---------------------------------------------------------------------------
// Schema and stable parameter identity
// ---------------------------------------------------------------------------

#[test]
fn shadow_highlight_schema_has_fourteen_controls_in_order() {
    let fresh = EffectNode::with_defaults(EffectType::HighlightRecovery);
    let ordered = default_grouped_schema();
    let mut expected_order = Vec::new();
    for (parameter, label) in [
        ("auto_amounts", "自动数量"),
        ("shadow_amount", "阴影数量"),
        ("highlight_amount", "高光数量"),
        ("shadow_tonal_width", "阴影色调宽度"),
        ("shadow_radius", "阴影半径"),
        ("highlight_tonal_width", "高光色调宽度"),
        ("highlight_radius", "高光半径"),
        ("color_correction", "颜色校正"),
        ("midtone_contrast", "中间调对比度"),
        ("black_clip", "修剪黑色"),
        ("white_clip", "修剪白色"),
        ("blend_with_original", "与原始图像混合"),
        ("temporal_smoothing", "时域平滑（秒）"),
        ("scene_detection", "场景切换阈值"),
    ] {
        expected_order.push((
            parameter.to_owned(),
            label.to_owned(),
            "阴影/高光".to_owned(),
        ));
    }
    assert_eq!(
        ordered, expected_order,
        "the twelve spatial and two temporal controls"
    );
    assert_eq!(ordered.len(), 14);
    assert_eq!(fresh.properties.iter().count(), 14);
    assert_eq!(
        instantiate_effect_node(EffectType::HighlightRecovery)
            .expect("instantiate")
            .properties
            .iter()
            .count(),
        14
    );

    // No alternate or alias temporal keys; the two temporal keys above are the
    // only temporal rows.
    for absent in [
        "threshold",
        "rolloff",
        "strength",
        "smoothing",
        "scene_detect",
        "auto",
        "temporal",
        "scene",
    ] {
        assert!(
            fresh.properties.property(&path(absent)).is_none(),
            "no alias key {absent}"
        );
    }
    for parameter in SHADOW_HIGHLIGHT_PARAMETER_IDS {
        assert_eq!(
            id(parameter).as_str(),
            format!("mondrian.effect.builtin.highlight_recovery.{parameter}"),
            "{parameter} definition-stable identity"
        );
    }
    assert_eq!(
        EffectType::HighlightRecovery.key(),
        "builtin.highlight_recovery"
    );
    assert_eq!(EffectType::HighlightRecovery.display_name(), "高光恢复");

    let row = |parameter: &str| {
        fresh
            .properties
            .property(&path(parameter))
            .unwrap_or_else(|| panic!("fresh property {parameter}"))
            .descriptor
            .schema
            .clone()
    };
    for (parameter, _, _) in &expected_order {
        let schema = row(parameter);
        assert_eq!(
            schema.parameter_id.as_str(),
            format!("mondrian.effect.builtin.highlight_recovery.{parameter}")
        );
        assert_eq!(
            schema.message_id,
            format!("mondrian.effect.builtin.highlight_recovery.{parameter}.label")
        );
        assert!(schema.is_animatable, "{parameter} must be animatable");
        assert!(
            schema.enum_options.is_empty(),
            "{parameter} adds no option keys"
        );
    }

    // auto_amounts is a Bool checkbox with no numeric contract.
    let auto = row("auto_amounts");
    assert_eq!(auto.value_type, PropertyValueType::Bool);
    assert_eq!(
        auto.default_value,
        boolean(SHADOW_HIGHLIGHT_DEFAULT_AUTO_AMOUNTS)
    );
    assert!(auto.numeric.is_none());
    assert_eq!(auto.unit, ParameterUnit::Unitless);

    // Numeric rows: exact workbook defaults, inclusive hard ranges, UI steps
    // and the design's physical units.
    let scalar_rows: [(&str, f32, f64, f64, f64, ParameterUnit); 13] = [
        (
            "shadow_amount",
            50.0,
            0.0,
            100.0,
            0.1,
            ParameterUnit::Unitless,
        ),
        (
            "highlight_amount",
            0.0,
            0.0,
            100.0,
            0.1,
            ParameterUnit::Unitless,
        ),
        (
            "shadow_tonal_width",
            50.0,
            0.0,
            100.0,
            0.1,
            ParameterUnit::Unitless,
        ),
        (
            "shadow_radius",
            30.0,
            0.0,
            100.0,
            1.0,
            ParameterUnit::Pixels,
        ),
        (
            "highlight_tonal_width",
            50.0,
            0.0,
            100.0,
            0.1,
            ParameterUnit::Unitless,
        ),
        (
            "highlight_radius",
            30.0,
            0.0,
            100.0,
            1.0,
            ParameterUnit::Pixels,
        ),
        (
            "color_correction",
            20.0,
            -100.0,
            100.0,
            1.0,
            ParameterUnit::Unitless,
        ),
        (
            "midtone_contrast",
            0.0,
            -100.0,
            100.0,
            1.0,
            ParameterUnit::Unitless,
        ),
        ("black_clip", 0.01, 0.0, 50.0, 0.01, ParameterUnit::Percent),
        ("white_clip", 0.01, 0.0, 50.0, 0.01, ParameterUnit::Percent),
        (
            "blend_with_original",
            0.0,
            0.0,
            100.0,
            0.1,
            ParameterUnit::Percent,
        ),
        (
            "temporal_smoothing",
            SHADOW_HIGHLIGHT_DEFAULT_TEMPORAL_SMOOTHING,
            0.0,
            10.0,
            0.01,
            ParameterUnit::TimelineTime,
        ),
        (
            "scene_detection",
            SHADOW_HIGHLIGHT_DEFAULT_SCENE_DETECTION,
            0.0,
            1.0,
            0.01,
            ParameterUnit::Unitless,
        ),
    ];
    assert_eq!(scalar_rows.len(), 13);
    for (parameter, default, minimum, maximum, step, unit) in scalar_rows {
        let schema = row(parameter);
        assert_eq!(schema.value_type, PropertyValueType::Float, "{parameter}");
        assert_eq!(schema.default_value, float(default), "{parameter} default");
        assert_eq!(schema.unit, unit, "{parameter} unit");
        let numeric = schema.numeric.as_ref().unwrap_or_else(|| panic!("{parameter} numeric"));
        assert_eq!(numeric.len(), 1, "{parameter} channels");
        assert_eq!(numeric[0].hard_range.min, minimum, "{parameter} min");
        assert_eq!(numeric[0].hard_range.max, maximum, "{parameter} max");
        assert_eq!(numeric[0].step, Some(step), "{parameter} step");
    }

    // Fresh graphs retain GPU admission and require a full input raster.
    let definition = effect_definition(&EffectType::HighlightRecovery).expect("definition");
    assert_eq!(
        definition.execution_contract().execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "Shadow/Highlight supports Float32 GPU execution"
    );

    assert!(!node_grade(&fresh).is_identity());
    assert_eq!(node_grade(&fresh), ShadowHighlightGrade::default());
}

// ---------------------------------------------------------------------------
// Directly constructed chroma recovery operator
// ---------------------------------------------------------------------------

#[test]
fn direct_highlight_recovery_keeps_pixel_hash_and_gpu_contracts() {
    let expected_full = HighlightRecoveryGrade::new(2.0, 0.75, 0.63, WS).unwrap();
    let full_op = EffectRenderOp::HighlightRecovery { grade: expected_full };
    let mut builder = crate::EffectGraphBuilderState::new();
    builder.append_unary(full_op.clone());
    let compiled = crate::compile_reference_render_graph(builder.finish()).unwrap();
    let width = 13usize;
    let height = 11usize;
    let pixels = test_frame(width, height);
    let view = EffectFloatFrameView::new(
        EffectFrameExtent::new(width as u32, height as u32),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        &pixels,
    );
    let actual = apply_compiled_effect_graph_rgba_f32(view, &compiled, 0)
        .unwrap()
        .pixels()
        .to_vec();
    let mut expected_pixels = pixels.clone();
    for pixel in &mut expected_pixels {
        if pixel[3].clamp(0.0, 1.0) > 0.0 {
            let rgb = expected_full.apply([pixel[0], pixel[1], pixel[2]]);
            pixel[0] = rgb[0];
            pixel[1] = rgb[1];
            pixel[2] = rgb[2];
        }
    }
    assert_eq!(
        actual, expected_pixels,
        "point CPU Float32 pixels are frozen"
    );
    assert_eq!(
        run_ops(
            vec![EffectRenderOp::HighlightRecovery { grade: expected_full }],
            &pixels,
            width as u32,
            height as u32,
        ),
        actual,
        "direct unary graph agrees with reference plan"
    );
    for (index, original) in pixels.iter().enumerate() {
        assert_eq!(
            actual[index][3].to_bits(),
            original[3].to_bits(),
            "alpha {index}"
        );
    }

    // Raw RGBA8 path still transforms pixels and leaves alpha-0 pixels alone.
    // (The full point fixture's threshold=2 is above the normalized 8-bit
    // range, so this probe uses a low-threshold point grade to observe the
    // unchanged old raw computation.)
    let raw_grade_op = EffectRenderOp::HighlightRecovery {
        grade: HighlightRecoveryGrade::new(0.2, 0.5, 1.0, WS).expect("raw point grade"),
    };
    let mut raw = vec![0u8, 64, 128, 255, 255, 40, 90, 0, 10, 20, 30, 1];
    let before_raw = raw.clone();
    crate::adjustment::apply_render_op(&mut raw, 3, 1, &raw_grade_op, 0)
        .expect("point raw u8 path");
    assert_ne!(raw, before_raw);
    assert_eq!(raw[7], 0, "alpha 0 pixel untouched by point raw path");

    // Point operation hash bytes/tag/shape/cost/contract.
    let mut expected_hash = RecordingHasher::default();
    17u8.hash(&mut expected_hash);
    for value in [2.0_f32, 0.75, 0.63] {
        value.to_bits().hash(&mut expected_hash);
    }
    for value in WS.luminance_coefficients() {
        value.to_bits().hash(&mut expected_hash);
    }
    let point_hash = op_hash_bytes(&full_op);
    assert_eq!(
        point_hash, expected_hash.bytes,
        "point hash bytes are frozen"
    );
    assert_eq!(hash_tag(&full_op), 17);
    assert_eq!(shape_tag(&full_op), 18);
    assert_eq!(full_op.estimated_cost(), 1);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&full_op), 0);
    let requirements = crate::graph::render_op_requirements(&full_op);
    assert_eq!(
        requirements.execution_modes,
        EffectExecutionModes::CPU_U8
            .union(EffectExecutionModes::CPU_F32)
            .union(EffectExecutionModes::GPU_F32),
        "point HighlightRecovery keeps its raw CPU U8 path plus CPU/GPU Float32"
    );
    assert_eq!(requirements.determinism, EffectDeterminism::Deterministic);
    assert_eq!(
        requirements.roi_from_effect_input,
        EffectRoiPropagation::PixelLocal
    );
    assert_eq!(
        requirements.temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert!(crate::gpu_pipeline::spatial_pass_for(&full_op).is_none());

    assert!(compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        )
        .is_ok());
    let plan = lower_effect_graph_to_gpu_plan(&compiled).expect("point GPU plan");
    assert!(matches!(
        plan.operations(),
        [crate::EffectGpuPointOp::HighlightRecovery { grade }] if *grade == expected_full
    ));
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));

    assert!(HighlightRecoveryGrade::new(2., 0.75, 0., WS).unwrap().is_identity());
    assert_eq!(raw[4..8], before_raw[4..8]);
}

// ---------------------------------------------------------------------------
// Static graph parity and serialization
// ---------------------------------------------------------------------------

#[test]
fn fresh_default_emits_one_shadow_highlight_op_and_cpu_pixels_match_frame_kernel() {
    let fresh = fresh_node(&[]);
    assert_eq!(
        shadow_highlight_grade_from_node(&fresh, tt(0), WS),
        Ok(ShadowHighlightGrade::default())
    );
    let graph = build(&fresh).expect("default fresh Highlight Recovery compiles");
    assert_eq!(shadow_op(&graph), Some(ShadowHighlightGrade::default()));
    assert_eq!(shadow_op_count(&graph), 1);
    assert_eq!(
        recovery_op(&graph),
        None,
        "fresh default must not emit the point op"
    );

    let width = 19usize;
    let height = 13usize;
    let pixels = test_frame(width, height);
    let actual = run_frame(&fresh, &pixels, width as u32, height as u32, tt(0));

    let mut expected = pixels.clone();
    let changed = shadow_highlight_frame_f32(
        &mut expected,
        width,
        height,
        &ShadowHighlightGrade::default(),
    )
    .expect("full frame kernel");
    assert!(changed, "fresh default is non-identity on the test frame");
    assert_eq!(
        actual, expected,
        "CPU graph vs shadow_highlight_frame_f32 bit identity"
    );
    assert_eq!(
        run_ops(
            vec![EffectRenderOp::ShadowHighlight { grade: ShadowHighlightGrade::default() }],
            &pixels,
            width as u32,
            height as u32,
        ),
        actual,
        "fresh graph vs reference op bit identity"
    );
    for (index, (input, output)) in pixels.iter().zip(&actual).enumerate() {
        assert_eq!(
            output[3].to_bits(),
            input[3].to_bits(),
            "pixel {index} alpha untouched"
        );
        if input[3] <= 0.0 {
            assert_eq!(
                output[..3],
                input[..3],
                "pixel {index} zero coverage untouched"
            );
        }
    }
    assert_ne!(actual, pixels, "the fresh default is non-identity");

    // Flat mid-gray is the default's fixed point through the graph too.
    let flat = vec![[0.5_f32; 4]; 4];
    assert_eq!(
        run_frame(&fresh, &flat, 4, 1, tt(0)),
        flat,
        "flat mid-gray default/identity"
    );
    // Blend 100 emits no op at all and the graph is an exact identity.
    let identity = fresh_node(&[("blend_with_original", float(100.0))]);
    assert!(node_grade(&identity).is_identity());
    let identity_graph = build(&identity).expect("blend-100 compiles");
    assert_eq!(shadow_op(&identity_graph), None);
    assert_eq!(recovery_op(&identity_graph), None);
    assert_eq!(
        run_frame(&identity, &pixels, width as u32, height as u32, tt(0)),
        pixels
    );

    let serialized = serde_json::to_value(&fresh).expect("serialize fresh");
    let bag = serialized["properties"]["properties"].as_object().expect("property map");
    assert_eq!(bag.len(), 14);
    for parameter in SHADOW_HIGHLIGHT_PARAMETER_IDS {
        assert!(
            bag.contains_key(&path(parameter)),
            "fresh JSON missing {parameter}"
        );
    }
    let reopened: EffectNode = serde_json::from_value(serialized).expect("deserialize fresh");
    assert_eq!(reopened.properties.iter().count(), 14);
    assert_eq!(node_grade(&reopened), ShadowHighlightGrade::default());
    assert_eq!(signature(&reopened), signature(&fresh));
    assert_eq!(
        run_frame(&reopened, &pixels, width as u32, height as u32, tt(0)),
        actual
    );

    // A nonzero temporal smoothing with auto_amounts=false is inert: still the
    // static spatial op (and still the same hash bytes / pixels).
    let inert_temporal = fresh_node(&[("temporal_smoothing", float(2.0))]);
    let inert_graph = build(&inert_temporal).expect("inert temporal smoothing compiles");
    assert_eq!(shadow_op(&inert_graph), Some(node_grade(&inert_temporal)));
    assert!(temporal_ops(&inert_graph).is_empty());
    assert_eq!(
        run_frame(&inert_temporal, &pixels, width as u32, height as u32, tt(0)),
        actual,
        "smoothing without Auto Amounts is inert"
    );

    assert_eq!(signature(&inert_temporal), signature(&fresh));
    // A fresh non-default grade equals the kernel for explicitly authored
    // workbook controls (stage order survives the graph).
    let configured = fresh_node(&[
        ("auto_amounts", boolean(true)),
        ("shadow_amount", float(20.0)),
        ("highlight_amount", float(70.0)),
        ("shadow_tonal_width", float(40.0)),
        ("shadow_radius", float(2.0)),
        ("highlight_tonal_width", float(65.0)),
        ("highlight_radius", float(3.0)),
        ("color_correction", float(35.0)),
        ("midtone_contrast", float(-15.0)),
        ("black_clip", float(1.25)),
        ("white_clip", float(2.5)),
        ("blend_with_original", float(30.0)),
    ]);
    let grade = node_grade(&configured);
    assert!(grade.parameters().auto_amounts);
    assert_eq!(grade.parameters().shadow_amount, 20.0);
    assert_eq!(grade.parameters().highlight_amount, 70.0);
    assert_eq!(grade.parameters().shadow_tonal_width, 40.0);
    assert_eq!(grade.parameters().shadow_radius, 2.0);
    assert_eq!(grade.parameters().highlight_tonal_width, 65.0);
    assert_eq!(grade.parameters().highlight_radius, 3.0);
    assert_eq!(grade.parameters().color_correction, 35.0);
    assert_eq!(grade.parameters().midtone_contrast, -15.0);
    assert_eq!(grade.parameters().black_clip, 1.25);
    assert_eq!(grade.parameters().white_clip, 2.5);
    assert_eq!(grade.parameters().blend_with_original, 30.0);
    assert_eq!(grade.parameters().temporal_smoothing, 0.0);
    assert_eq!(grade.parameters().scene_detection, 0.0);
    let mut kernel = pixels.clone();
    shadow_highlight_frame_f32(&mut kernel, width, height, &grade).expect("configured kernel");
    assert_eq!(
        run_frame(&configured, &pixels, width as u32, height as u32, tt(0)),
        kernel,
        "configured graph equals the frame kernel"
    );
}

// ---------------------------------------------------------------------------
// Structural errors
// ---------------------------------------------------------------------------

#[test]
fn shadow_highlight_requires_fourteen_distinct_controls() {
    let fresh = fresh_node(&[]);
    for parameter in SHADOW_HIGHLIGHT_PARAMETER_IDS {
        let partial = remove(&fresh, parameter);
        assert_eq!(
            shadow_highlight_grade_from_node(&partial, tt(0), WS),
            Err(ShadowHighlightError::MissingParameter { parameter })
        );
        reject_layout(&partial);
    }
    let no_time = remove(&remove(&fresh, "scene_detection"), "temporal_smoothing");
    reject_layout(&no_time);
    let retired = retired_controls();
    for mask in 0u32..8 {
        let mut subset = retired.clone();
        for (bit, key) in ["threshold", "rolloff", "strength"].iter().enumerate() {
            if (mask & (1 << bit)) == 0 {
                subset = remove(&subset, key);
            }
        }
        reject_layout(&subset);
        if mask == 0 {
            continue;
        }
        for mut incompatible in [fresh.clone(), no_time.clone()] {
            for (_, row) in subset.properties.iter() {
                incompatible.properties.upsert(row.clone());
            }
            reject_layout(&incompatible);
        }
    }
    for other in [with_duplicate_identity(&fresh), with_unknown_key(&fresh)] {
        reject_layout(&other);
    }
    // Wrong effect type must fail before parameter evaluation.
    for other in [
        EffectNode::with_defaults(EffectType::BasicCorrection),
        EffectNode::with_defaults(EffectType::LumaKey),
    ] {
        assert_eq!(
            shadow_highlight_grade_from_node(&other, tt(0), WS),
            Err(ShadowHighlightError::WrongEffectType)
        );
    }
}

#[test]
fn shadow_highlight_validation_fails_closed_with_parameter_names_for_every_control() {
    let base = fresh_node(&[]);
    let definition = effect_definition(&EffectType::HighlightRecovery).expect("definition");
    let mut invalid_cases: Vec<(&str, serde_json::Value, &str)> = vec![
        // auto_amounts is the only Bool; a numeric or enum payload fails.
        (
            "auto_amounts",
            serde_json::json!({"Float": 1.0}),
            "auto_amounts",
        ),
        (
            "auto_amounts",
            serde_json::json!({"Int": 1}),
            "auto_amounts",
        ),
    ];
    // For every Float row: wrong types, both sides of the hard range and both
    // non-finite infinities (JSON numbers that overflow f32).
    for (parameter, minimum, maximum) in [
        ("shadow_amount", 0.0_f64, 100.0_f64),
        ("highlight_amount", 0.0, 100.0),
        ("shadow_tonal_width", 0.0, 100.0),
        ("shadow_radius", 0.0, 100.0),
        ("highlight_tonal_width", 0.0, 100.0),
        ("highlight_radius", 0.0, 100.0),
        ("color_correction", -100.0, 100.0),
        ("midtone_contrast", -100.0, 100.0),
        ("black_clip", 0.0, 50.0),
        ("white_clip", 0.0, 50.0),
        ("blend_with_original", 0.0, 100.0),
        ("temporal_smoothing", 0.0, 10.0),
        ("scene_detection", 0.0, 1.0),
    ] {
        invalid_cases.push((parameter, serde_json::json!({"Bool": true}), parameter));
        invalid_cases.push((parameter, serde_json::json!({"Enum": "x"}), parameter));
        invalid_cases.push((
            parameter,
            serde_json::json!({"Float": minimum - 0.5}),
            parameter,
        ));
        invalid_cases.push((
            parameter,
            serde_json::json!({"Float": maximum + 0.5}),
            parameter,
        ));
        invalid_cases.push((parameter, serde_json::json!({"Float": 1.0e39}), parameter));
        invalid_cases.push((parameter, serde_json::json!({"Float": -1.0e39}), parameter));
    }
    for (parameter, value, needle) in &invalid_cases {
        let tampered = replace(&base, parameter, value.clone());
        let grade = shadow_highlight_grade_from_node(&tampered, tt(0), WS);
        assert!(
            grade.is_err(),
            "{parameter} = {value} must fail grade evaluation"
        );
        let error = grade.expect_err("invalid grade");
        assert!(
            error.to_string().to_ascii_lowercase().contains(needle),
            "{parameter} = {value} should name {needle}: {error}"
        );
        let error = build(&tampered).expect_err("invalid value must fail graph build");
        invalid(&error, "shadow/highlight");
        invalid(&error, needle);
        let error =
            crate::prepared::validate_effect_schema_in_project(&tampered, &definition, None)
                .expect_err("invalid value must fail prepared validation");
        invalid(&error, needle);
    }
    // The auto bool cannot be a Float even when the numeric is in range.
    let wrong_auto = replace(&base, "auto_amounts", serde_json::json!({"Float": 1.0}));
    assert!(matches!(
        shadow_highlight_grade_from_node(&wrong_auto, tt(0), WS),
        Err(ShadowHighlightError::WrongType { parameter: "auto_amounts" })
    ));

    // A fresh bag with several bad values fails on the first schema-order
    // parameter and never defaults any of them.
    let mut multi_bad_json = serde_json::to_value(&base).expect("serialize base");
    {
        let bag = multi_bad_json["properties"]["properties"]
            .as_object_mut()
            .expect("property map");
        bag.get_mut(&path("shadow_amount"))
            .expect("shadow_amount path")
            .as_object_mut()
            .expect("property object")
            .insert("static_value".into(), serde_json::json!({"Float": 1.0e39}));
        bag.get_mut(&path("highlight_radius"))
            .expect("highlight_radius path")
            .as_object_mut()
            .expect("property object")
            .insert("static_value".into(), serde_json::json!({"Float": -1.0}));
    }
    let multi_bad: EffectNode =
        serde_json::from_value(multi_bad_json).expect("deserialize multi bad");
    let error = build(&multi_bad).expect_err("multi-bad fails");
    invalid(&error, "shadow_amount");
    let error = shadow_highlight_grade_from_node(&multi_bad, tt(0), WS).expect_err("multi grade");
    assert_eq!(
        error,
        ShadowHighlightError::NonFinite { parameter: "shadow_amount" }
    );

    // Inclusive hard-range endpoints all validate and compile.
    let maximum = fresh_node(&[
        ("shadow_amount", float(100.0)),
        ("highlight_amount", float(100.0)),
        ("shadow_tonal_width", float(100.0)),
        ("shadow_radius", float(100.0)),
        ("highlight_tonal_width", float(100.0)),
        ("highlight_radius", float(100.0)),
        ("color_correction", float(100.0)),
        ("midtone_contrast", float(100.0)),
        ("black_clip", float(50.0)),
        ("white_clip", float(50.0)),
        ("blend_with_original", float(100.0)),
        ("temporal_smoothing", float(10.0)),
        ("scene_detection", float(1.0)),
    ]);
    let max_grade = node_grade(&maximum);
    assert_eq!(max_grade.parameters().shadow_amount, 100.0);
    assert_eq!(max_grade.parameters().shadow_radius, 100.0);
    assert_eq!(max_grade.parameters().color_correction, 100.0);
    assert_eq!(max_grade.parameters().black_clip, 50.0);
    assert_eq!(max_grade.parameters().blend_with_original, 100.0);
    assert_eq!(max_grade.parameters().temporal_smoothing, 10.0);
    assert_eq!(max_grade.parameters().scene_detection, 1.0);
    assert!(max_grade.is_identity(), "blend 100 is the exact identity");
    validate_prepared(&maximum).expect("all-max endpoints validate");

    let minimum = fresh_node(&[
        ("shadow_amount", float(0.0)),
        ("highlight_amount", float(0.0)),
        ("shadow_tonal_width", float(0.0)),
        ("shadow_radius", float(0.0)),
        ("highlight_tonal_width", float(0.0)),
        ("highlight_radius", float(0.0)),
        ("color_correction", float(-100.0)),
        ("midtone_contrast", float(-100.0)),
        ("black_clip", float(0.0)),
        ("white_clip", float(0.0)),
        ("blend_with_original", float(0.0)),
        ("temporal_smoothing", float(0.0)),
        ("scene_detection", float(0.0)),
    ]);
    let min_grade = node_grade(&minimum);
    assert_eq!(min_grade.parameters().color_correction, -100.0);
    assert_eq!(min_grade.parameters().midtone_contrast, -100.0);
    assert_eq!(min_grade.parameters().black_clip, 0.0);
    assert_eq!(min_grade.parameters().white_clip, 0.0);
    assert_eq!(min_grade.parameters().temporal_smoothing, 0.0);
    assert_eq!(min_grade.parameters().scene_detection, 0.0);
    assert!(!min_grade.is_identity());
    validate_prepared(&minimum).expect("all-min endpoints validate");

    let auto_on = fresh_node(&[("auto_amounts", boolean(true))]);
    assert!(node_grade(&auto_on).parameters().auto_amounts);
    let auto_off = fresh_node(&[("auto_amounts", boolean(false))]);
    assert!(!node_grade(&auto_off).parameters().auto_amounts);
}

// ---------------------------------------------------------------------------
// Animated controls are evaluated at the exact authored time
// ---------------------------------------------------------------------------

#[test]
fn animation_evaluates_controls_per_frame_and_invalid_frames_fail_closed() {
    let mut node = fresh_node(&[]);
    for (parameter, start, end) in [
        ("shadow_amount", 0.0_f32, 100.0_f32),
        ("highlight_amount", 0.0, 80.0),
        ("shadow_tonal_width", 10.0, 90.0),
        ("shadow_radius", 0.0, 4.0),
        ("highlight_tonal_width", 20.0, 100.0),
        ("highlight_radius", 0.0, 6.0),
        ("color_correction", -100.0, 100.0),
        ("midtone_contrast", -50.0, 50.0),
        ("black_clip", 0.0, 10.0),
        ("white_clip", 0.0, 5.0),
        ("blend_with_original", 0.0, 60.0),
    ] {
        node.properties
            .set_keyframe(&path(parameter), Keyframe::linear(tt(0), float(start)))
            .expect("start keyframe");
        node.properties
            .set_keyframe(&path(parameter), Keyframe::linear(tt(10), float(end)))
            .expect("end keyframe");
    }
    assert_eq!(
        node.properties.iter().count(),
        14,
        "animation adds no scalar aliases"
    );
    let at0 = node_grade_at(&node, tt(0));
    assert_eq!(at0.parameters().shadow_amount, 0.0);
    assert_eq!(at0.parameters().highlight_amount, 0.0);
    assert_eq!(at0.parameters().shadow_tonal_width, 10.0);
    assert_eq!(at0.parameters().shadow_radius, 0.0);
    assert_eq!(at0.parameters().color_correction, -100.0);
    assert_eq!(at0.parameters().blend_with_original, 0.0);
    let at10 = node_grade_at(&node, tt(10));
    assert_eq!(at10.parameters().shadow_amount, 100.0);
    assert_eq!(at10.parameters().highlight_amount, 80.0);
    assert_eq!(at10.parameters().shadow_tonal_width, 90.0);
    assert_eq!(at10.parameters().shadow_radius, 4.0);
    assert_eq!(at10.parameters().highlight_tonal_width, 100.0);
    assert_eq!(at10.parameters().highlight_radius, 6.0);
    assert_eq!(at10.parameters().color_correction, 100.0);
    assert_eq!(at10.parameters().midtone_contrast, 50.0);
    assert_eq!(at10.parameters().black_clip, 10.0);
    assert_eq!(at10.parameters().white_clip, 5.0);
    assert_eq!(at10.parameters().blend_with_original, 60.0);
    let at5 = node_grade_at(&node, tt(5));
    assert!((at5.parameters().shadow_amount - 50.0).abs() <= 1.0e-4);
    assert!((at5.parameters().shadow_radius - 2.0).abs() <= 1.0e-4);
    assert!((at5.parameters().color_correction - 0.0).abs() <= 1.0e-4);

    // Exact-time evaluation reaches the frame and cache signature.
    assert_ne!(signature_at(&node, tt(0)), signature_at(&node, tt(5)));
    assert_ne!(signature_at(&node, tt(5)), signature_at(&node, tt(10)));
    let width = 11usize;
    let height = 9usize;
    let pixels = test_frame(width, height);
    let frame0 = run_frame(&node, &pixels, width as u32, height as u32, tt(0));
    let frame10 = run_frame(&node, &pixels, width as u32, height as u32, tt(10));
    assert_ne!(frame0, frame10, "animated controls must reach pixels");
    let mut expected10 = pixels.clone();
    shadow_highlight_frame_f32(&mut expected10, width, height, &at10).expect("at10 kernel");
    assert_eq!(
        frame10, expected10,
        "animated grade matches the frame kernel at t=10"
    );

    // A static out-of-range value still fails closed at every build time; the
    // grade reader rejects it with the typed parameter name.
    let invalid_static = replace(
        &fresh_node(&[]),
        "shadow_amount",
        serde_json::json!({"Float": 150.0}),
    );
    for time in [tt(0), tt(5), tt(10)] {
        let error = build_at(&invalid_static, time).expect_err("out-of-range frame fails closed");
        invalid(&error, "shadow_amount");
        assert_eq!(
            shadow_highlight_grade_from_node(&invalid_static, time, WS),
            Err(ShadowHighlightError::OutOfRange { parameter: "shadow_amount" })
        );
    }
}

// ---------------------------------------------------------------------------
// Hash sensitivity of spatial controls and working space
// ---------------------------------------------------------------------------

#[test]
fn hash_includes_all_spatial_controls_and_working_space() {
    let fresh = fresh_node(&[]);
    let base_grade = node_grade(&fresh);
    let base_op = EffectRenderOp::ShadowHighlight { grade: base_grade };
    let base_bytes = op_hash_bytes(&base_op);
    assert_eq!(
        base_bytes.len(),
        58,
        "tag + bool + eleven floats + three coefficients"
    );
    assert_eq!(base_bytes[0], 198, "COL-14 hash tag is 198");
    assert_eq!(base_bytes[1], 0, "auto_amounts false byte");
    assert_eq!(hash_tag(&base_op), 198);
    assert_eq!(signature(&fresh), signature(&fresh_node(&[])));

    let mut changed_controls: Vec<(&str, PropertyValue, ShadowHighlightParameters)> = vec![(
        "auto_amounts",
        boolean(true),
        ShadowHighlightParameters { auto_amounts: true, ..Default::default() },
    )];
    for (parameter, value, parameters) in [
        (
            "shadow_amount",
            float(60.0),
            ShadowHighlightParameters { shadow_amount: 60.0, ..Default::default() },
        ),
        (
            "highlight_amount",
            float(10.0),
            ShadowHighlightParameters { highlight_amount: 10.0, ..Default::default() },
        ),
        (
            "shadow_tonal_width",
            float(60.0),
            ShadowHighlightParameters { shadow_tonal_width: 60.0, ..Default::default() },
        ),
        (
            "shadow_radius",
            float(31.0),
            ShadowHighlightParameters { shadow_radius: 31.0, ..Default::default() },
        ),
        (
            "highlight_tonal_width",
            float(60.0),
            ShadowHighlightParameters { highlight_tonal_width: 60.0, ..Default::default() },
        ),
        (
            "highlight_radius",
            float(31.0),
            ShadowHighlightParameters { highlight_radius: 31.0, ..Default::default() },
        ),
        (
            "color_correction",
            float(21.0),
            ShadowHighlightParameters { color_correction: 21.0, ..Default::default() },
        ),
        (
            "midtone_contrast",
            float(1.0),
            ShadowHighlightParameters { midtone_contrast: 1.0, ..Default::default() },
        ),
        (
            "black_clip",
            float(0.02),
            ShadowHighlightParameters { black_clip: 0.02, ..Default::default() },
        ),
        (
            "white_clip",
            float(0.02),
            ShadowHighlightParameters { white_clip: 0.02, ..Default::default() },
        ),
        (
            "blend_with_original",
            float(1.0),
            ShadowHighlightParameters { blend_with_original: 1.0, ..Default::default() },
        ),
    ] {
        changed_controls.push((parameter, value, parameters));
    }
    assert_eq!(changed_controls.len(), 12, "twelve effective controls");
    for (parameter, value, parameters) in &changed_controls {
        let changed_grade = ShadowHighlightGrade::new(*parameters, WS).expect("changed grade");
        assert_ne!(changed_grade, base_grade, "{parameter} changes the grade");
        let changed_bytes =
            op_hash_bytes(&EffectRenderOp::ShadowHighlight { grade: changed_grade });
        assert_ne!(
            changed_bytes, base_bytes,
            "{parameter} must change the hash"
        );
        assert_eq!(changed_bytes[0], 198, "{parameter} keeps tag 198");
        let changed_node = fresh_node(&[(*parameter, value.clone())]);
        assert_ne!(
            signature(&changed_node),
            signature(&fresh),
            "{parameter} node hash"
        );
        assert_eq!(node_grade(&changed_node), changed_grade);
    }

    // With automatic amounts disabled, time parameters do not affect spatial output.
    let width = 9usize;
    let height = 5usize;
    let pixels = test_frame(width, height);
    let base_pixels = run_frame(&fresh, &pixels, width as u32, height as u32, tt(0));
    for (parameter, value) in [("temporal_smoothing", 7.), ("scene_detection", 0.2)] {
        let changed = fresh_node(&[(parameter, float(value))]);
        assert_eq!(
            node_grade(&changed).parameters().auto_amounts,
            base_grade.parameters().auto_amounts
        );
        assert_eq!(
            signature(&changed),
            signature(&fresh),
            "{parameter} must not hash"
        );
        assert_eq!(
            run_frame(&changed, &pixels, width as u32, height as u32, tt(0)),
            base_pixels,
            "{parameter} must not change pixels"
        );
    }

    // Under auto the manual amounts are ignored by the formula but still
    // hashed: different manual amounts change the key yet render identically.
    let auto_base = fresh_node(&[("auto_amounts", boolean(true))]);
    let auto_manual = fresh_node(&[
        ("auto_amounts", boolean(true)),
        ("shadow_amount", float(0.0)),
        ("highlight_amount", float(100.0)),
    ]);
    assert_ne!(signature(&auto_base), signature(&auto_manual));
    assert_ne!(node_grade(&auto_base), node_grade(&auto_manual));
    assert_eq!(
        run_frame(&auto_base, &pixels, width as u32, height as u32, tt(0)),
        run_frame(&auto_manual, &pixels, width as u32, height as u32, tt(0)),
        "auto ignores the manual amounts in pixels"
    );

    // All four working spaces hash distinctly and reach the pixels on a
    // chromatic frame.
    let spaces = [
        WorkingColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg,
    ];
    let chromatic = vec![
        [0.35, 0.08, 0.02, 1.0],
        [0.02, 0.3, 0.08, 1.0],
        [0.05, 0.04, 0.4, 1.0],
        [0.6, 0.5, 0.2, 1.0],
    ];
    let mut space_hashes = std::collections::HashSet::new();
    let mut space_pixels = Vec::new();
    for space in spaces {
        let space_grade =
            ShadowHighlightGrade::new(ShadowHighlightParameters::default(), space).expect("space");
        assert_eq!(
            shadow_highlight_grade_from_node(&fresh, tt(0), space),
            Ok(space_grade)
        );
        space_hashes.insert(op_hash_bytes(&EffectRenderOp::ShadowHighlight {
            grade: space_grade,
        }));
        let out = run_frame_in(&fresh, &chromatic, 4, 1, tt(0), space);
        for previous in &space_pixels {
            let previous: &Vec<[f32; 4]> = previous;
            assert_ne!(&out, previous, "working space must change chromatic pixels");
        }
        space_pixels.push(out);
    }
    assert_eq!(
        space_hashes.len(),
        4,
        "all four working spaces hash distinctly"
    );
    assert!(
        space_hashes.contains(&base_bytes),
        "default grade is LinearRec709"
    );
}

// ---------------------------------------------------------------------------
// Tags, cost, scratch, requirements, names and device admission
// ---------------------------------------------------------------------------

#[test]
fn shadow_highlight_rejects_explicit_display_histograms_for_both_operations() {
    let domain =
        crate::EffectColorDomainContract::preserving(EffectColorDomain::DisplayEncodedRgb {
            color_space: mondrian_core::ColorSpace::Rec709,
        });
    let grade = ShadowHighlightGrade::default();
    let plan = crate::AutoCorrectTemporalPlan::new([TimelineTime::ZERO; 5], 1).unwrap();
    for op in [
        EffectRenderOp::ShadowHighlight { grade },
        EffectRenderOp::ShadowHighlightTemporal { grade, plan },
    ] {
        let mut builder = crate::EffectGraphBuilderState::new();
        let id = builder.append_unary_in_domain(op, domain);
        let graph = crate::compile_reference_render_graph(builder.finish()).unwrap();
        assert_eq!(
            graph.node_execution_modes(id),
            Some(EffectExecutionModes::CPU_F32)
        );
        assert!(crate::lower_effect_graph_to_gpu_pipeline(&graph).is_err());
    }
}

#[test]
fn shadow_highlight_roundtrips_animated_spatial_and_temporal_parameters() {
    for parameter in ["scene_detection", "shadow_amount"] {
        let mut node = fresh_node(&[]);
        for (t, value) in [(0, 0.25), (10, 0.75)] {
            node.properties
                .set_keyframe(&path(parameter), Keyframe::linear(tt(t), float(value)))
                .unwrap();
        }
        let previous: EffectNode =
            serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
        assert_eq!(previous, node);
        for frame in [0, 5, 10] {
            let graph =
                compile_clip_effect_graph(std::slice::from_ref(&previous), &[], tt(frame), WS)
                    .unwrap();
            let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
            assert!(matches!(pipeline.stages(),[crate::EffectGpuStage::Spatial {
                pass: crate::EffectGpuSpatialPass::ShadowHighlight {grade}, ..
            }] if *grade==node_grade_at(&node,tt(frame))));
        }
    }
}

#[test]
fn shadow_highlight_tags_cost_scratch_requirements_names_and_gpu_admission() {
    let default_grade = ShadowHighlightGrade::default();
    let op = EffectRenderOp::ShadowHighlight { grade: default_grade };
    assert_eq!(
        hash_tag(&op),
        198,
        "COL-14 hash tag is the next free tag after FLM-01's 197"
    );
    assert_eq!(shape_tag(&op), 198, "COL-14 shape tag is 198");
    assert_eq!(op.estimated_cost(), 8);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 2);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        2
    );

    let recovery_op = EffectRenderOp::HighlightRecovery {
        grade: HighlightRecoveryGrade::new(2.0, 0.75, 0.63, WS).expect("point grade"),
    };
    assert_eq!(hash_tag(&recovery_op), 17);
    assert_eq!(shape_tag(&recovery_op), 18);
    assert_ne!(hash_tag(&op), hash_tag(&recovery_op));
    assert_ne!(shape_tag(&op), shape_tag(&recovery_op));
    for consumed in [1u8, 5, 6, 17, 18, 194, 195, 196, 197] {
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

    // Shared full-frame Float32 requirements on both backends.
    let requirements = crate::graph::render_op_requirements(&op);
    assert_eq!(
        requirements.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(
        requirements.roi_from_effect_input,
        EffectRoiPropagation::FullFrame
    );
    assert_eq!(
        requirements.temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(requirements.determinism, EffectDeterminism::Deterministic);
    assert_eq!(
        requirements.resource_lifetime,
        crate::EffectResourceLifetime::Frame
    );
    let pass = crate::gpu_pipeline::spatial_pass_for(&op).unwrap();
    assert_eq!(
        pass,
        crate::EffectGpuSpatialPass::ShadowHighlight { grade: default_grade }
    );
    assert_eq!(pass.name(), "shadow_highlight");
    assert_eq!(
        (pass.horizontal_halo(), pass.vertical_halo()),
        (u32::MAX, u32::MAX)
    );
    assert_eq!(op.cache_policy(), crate::EffectCachePolicy::Deterministic);

    // Operation names for diagnostics and the temporal/heterogeneous registries.
    assert_eq!(
        crate::execution::effect_render_op_name(&op),
        "shadow_highlight"
    );
    assert_eq!(crate::gpu_plan::operation_name(&op), "shadow_highlight");
    assert_eq!(
        crate::temporal_execution::render_op_name(&op),
        "shadow_highlight"
    );
    assert_eq!(
        crate::execution::effect_render_op_name(&recovery_op),
        "highlight_recovery"
    );
    assert_eq!(
        crate::gpu_plan::operation_name(&recovery_op),
        "highlight_recovery"
    );
    assert_eq!(
        crate::temporal_execution::render_op_name(&recovery_op),
        "highlight_recovery"
    );

    // Spatial statistics cannot be lowered into the fused point shader.
    let lowered = crate::gpu_plan::lower_point_op(EffectGraphNodeId(0), &op)
        .expect_err("Shadow/Highlight must not lower to a GPU point op");
    assert!(matches!(
        lowered,
        crate::EffectGpuPlanBlocker::UnsupportedOperation { op: "shadow_highlight", .. }
    ));

    // Device execution requires the spatial pipeline.
    let fresh = fresh_node(&[]);
    let compiled = compile_clip_effect_graph(std::slice::from_ref(&fresh), &[], tt(0), WS)
        .expect("compile default Shadow/Highlight");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32,
        )
        .unwrap();
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
    assert!(
        matches!(pipeline.stages(),[crate::EffectGpuStage::Spatial{pass: actual,..}] if actual==&pass)
    );
    assert!(
        lower_effect_graph_to_gpu_plan(&compiled).is_err(),
        "Shadow/Highlight cannot lower to a whole-graph GPU point plan"
    );
    assert!(
        apply_compiled_effect_graph(&[0u8; 4], 1, 1, &compiled, 0).is_err(),
        "compiled U8 route refuses the Float32 op"
    );

    // Raw RGBA8 op arm refuses explicitly with op name / requires_float32 and
    // leaves the buffer untouched.
    let mut u8_buffer = vec![37u8; 4];
    let u8_error = crate::adjustment::apply_render_op(&mut u8_buffer, 1, 1, &op, 0)
        .expect_err("Shadow/Highlight must refuse RGBA8");
    match u8_error {
        crate::EffectExecutionError::InvalidRenderParameter { op, parameter } => {
            assert_eq!(op, "shadow_highlight");
            assert_eq!(parameter, "requires_float32");
        }
        other => panic!("unexpected u8 error: {other:?}"),
    }
    assert_eq!(u8_buffer, vec![37u8; 4]);

    // Heterogeneous CPU scratch accounting charges two frame-equivalents.
    let graph = build(&fresh).expect("default graph");
    let node = graph
        .nodes
        .iter()
        .find(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ShadowHighlight { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::ShadowHighlight { .. },
                        ..
                    }
            )
        })
        .expect("Shadow/Highlight graph node");
    assert_eq!(
        crate::heterogeneous_execution::cpu_node_scratch_frames(node).expect("scratch accounting"),
        2,
        "five f32 planes (20 bytes/px) are charged as two frame-equivalents"
    );

    let compiled_point =
        compile_reference_effect_graph(&EffectRenderPlan { ops: vec![recovery_op] }).unwrap();
    assert!(compiled_point
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        )
        .is_ok());
    let plan = lower_effect_graph_to_gpu_plan(&compiled_point).unwrap();
    assert!(matches!(
        plan.operations(),
        [crate::EffectGpuPointOp::HighlightRecovery { .. }]
    ));
}

// ---------------------------------------------------------------------------
// Prepared schema gate
// ---------------------------------------------------------------------------

#[test]
fn prepared_schema_gate_rejects_noncanonical_shadow_highlight() {
    let fresh = fresh_node(&[]);
    validate_prepared(&fresh).expect("complete schema");
    // The prepared gate validates the grade at time zero with the canonical
    // working space; every valid endpoint passes.
    let maximum = fresh_node(&[
        ("shadow_amount", float(100.0)),
        ("highlight_radius", float(100.0)),
        ("color_correction", float(100.0)),
        ("midtone_contrast", float(-100.0)),
        ("black_clip", float(50.0)),
        ("white_clip", float(0.0)),
        ("blend_with_original", float(100.0)),
    ]);
    validate_prepared(&maximum).expect("max endpoints validate in prepared");

    // Tampered descriptor schema must match the bound definition.
    let mut tampered_member = serde_json::to_value(&fresh).expect("serialize fresh");
    tampered_member["properties"]["properties"][path("shadow_amount")]["descriptor"]["schema"]
        ["default_value"] = serde_json::json!({"Float": 12.0});
    let tampered_member: EffectNode =
        serde_json::from_value(tampered_member).expect("deserialize tampered");
    let error = validate_prepared(&tampered_member).expect_err("tampered descriptor schema");
    invalid(&error, "bound definition");
    invalid(&error, "shadow_amount");

    for key in SHADOW_HIGHLIGHT_PARAMETER_IDS {
        let error = validate_prepared(&remove(&fresh, key)).expect_err("partial schema");
        invalid(&error, key);
    }
    // Invalid values fail at the prepared gate with the parameter name.
    for (parameter, value) in [
        ("auto_amounts", serde_json::json!({"Float": 1.0})),
        ("shadow_amount", serde_json::json!({"Float": 101.0})),
        ("highlight_amount", serde_json::json!({"Bool": true})),
        ("midtone_contrast", serde_json::json!({"Float": -101.0})),
        ("black_clip", serde_json::json!({"Float": 1.0e39})),
        ("blend_with_original", serde_json::json!({"Float": -1.0})),
    ] {
        let tampered = replace(&fresh, parameter, value);
        let error = validate_prepared(&tampered).expect_err("invalid value fails prepared");
        invalid(&error, parameter);
    }
}

// ---------------------------------------------------------------------------
// Namespaced placement
// ---------------------------------------------------------------------------

#[test]
fn placement_namespacing_keeps_control_identity_and_evaluation() {
    let mut fresh = fresh_node(&[]);
    fresh.instantiate_for_clip("高光恢复".to_owned());
    assert!(
        fresh
            .properties
            .iter()
            .all(|(stored_path, _)| *stored_path != path("shadow_amount")
                && stored_path.contains("highlight_recovery")),
        "clip placement must namespace authoring paths"
    );
    assert!(fresh.properties.iter().all(|(stored_path, _)| {
        SHADOW_HIGHLIGHT_PARAMETER_IDS
            .iter()
            .any(|parameter| stored_path.ends_with(&format!(".{parameter}")))
    }));
    validate_prepared(&fresh).expect("placed fresh node validates");
    let placed_grade = node_grade(&fresh);
    assert_eq!(placed_grade, ShadowHighlightGrade::default());
    assert_eq!(signature(&fresh), signature(&fresh_node(&[])));

    // Editing properties after placement is found by stable parameter id.
    let mut placed_changed = fresh.clone();
    placed_changed
        .set_static_value_by_parameter(&id("shadow_amount"), float(77.0))
        .expect("set placed shadow_amount");
    assert_eq!(node_grade(&placed_changed).parameters().shadow_amount, 77.0);
    let pixels = test_frame(9, 5);
    assert_eq!(
        run_frame(&fresh, &pixels, 9, 5, tt(0)),
        run_frame(&fresh_node(&[]), &pixels, 9, 5, tt(0))
    );
    assert_eq!(
        run_frame(&placed_changed, &pixels, 9, 5, tt(0)),
        run_frame(
            &fresh_node(&[("shadow_amount", float(77.))]),
            &pixels,
            9,
            5,
            tt(0)
        )
    );
    let mut retired = retired_controls();
    retired.instantiate_for_clip("高光恢复".to_owned());
    reject_layout(&retired);
    let mut malformed = fresh.clone();
    let shadow_path = malformed
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &id("shadow_amount"))
        .map(|(path, _)| path.to_owned())
        .expect("placed shadow_amount path");
    assert!(malformed.properties.remove_property(&shadow_path).is_some());
    assert_eq!(
        shadow_highlight_grade_from_node(&malformed, tt(0), WS),
        Err(ShadowHighlightError::MissingParameter { parameter: "shadow_amount" })
    );
    assert!(build(&malformed).is_err());
    assert!(validate_prepared(&malformed).is_err());
}
