//! STY-17 Prism Blur v2 additive dialect: schema, frozen legacy, structural
//! dialect selection, validation, hashes, CPU graph execution and routing.
//!
//! The additive contract is a disclosed clean-room Mondrian product contract:
//! one canonical normalized `position` centre (X/Y sliders and the aggregate
//! `位置` workbook row share it), five optical scalars, a fixed 12 px Gaussian
//! sigma at full blur strength, clamped bilinear dispersion and a frame-centred
//! straight-RGB vignette. Both dialects use full-frame float processing.

use std::collections::HashMap;
use std::convert::Infallible;
use std::hash::Hasher;

use crate::{
    apply_compiled_effect_graph, apply_compiled_effect_graph_rgba_f32, build_effect_render_graph,
    chromatic_aberration_uses_prism_dialect, compile_clip_effect_graph,
    compiled_effect_graph_supports_rgba_f32, effect_definition, effect_library_types,
    instantiate_effect_node, lower_effect_graph_to_gpu_plan, prism_blur_dialect,
    prism_blur_frame_f32, prism_blur_grade_from_node, EffectColorDomain, EffectExecutionModes,
    EffectFloatFrameView, EffectFrameExtent, EffectGraphBuildError, EffectGraphNodeId,
    EffectGraphNodeKind, EffectNode, EffectNodeExt, EffectProcessingBackend, EffectRenderGraph,
    EffectRenderOp, EffectRenderPlan, EffectRoiPropagation, EffectType, EffectValueFormat,
    EffectWorkingPrecision, PrismBlurDialect, PrismBlurError, PrismBlurGrade,
};
use mondrian_core::{
    automation::Keyframe, ColorFrameAlpha, ImageSampling, ParameterUnit, PropertyValue,
    PropertyValueType, TimelineTime, WorkingColorSpace,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("time")
}

fn path(p: &str) -> String {
    EffectType::ChromaticAberration.property_path(p)
}

fn id(p: &str) -> mondrian_core::ParameterId {
    EffectType::ChromaticAberration.parameter_id(p).expect("param id")
}

fn float(value: f32) -> PropertyValue {
    PropertyValue::Float(value)
}

fn point(x: f32, y: f32) -> PropertyValue {
    PropertyValue::Vec2(glam::Vec2::new(x, y))
}

fn fresh_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::ChromaticAberration);
    for (p, v) in params {
        effect
            .set_static_value_by_parameter(&id(p), v.clone())
            .expect("set fresh v2 param");
    }
    effect
}

fn legacy_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::ChromaticAberration);
    effect.properties = crate::effect::legacy_chromatic_aberration_properties();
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

/// Adds an unexpected stored property under a bogus canonical-looking path. The
/// descriptor itself is left unchanged so only the bag-key set is non-canonical.
fn with_extra_key(effect: &EffectNode) -> EffectNode {
    let mut v = serde_json::to_value(effect).unwrap();
    let amount = v["properties"]["properties"][path("amount")].clone();
    v["properties"]["properties"]
        .as_object_mut()
        .unwrap()
        .insert(path("bogus"), amount);
    serde_json::from_value(v).unwrap()
}

fn build(effect: &EffectNode) -> Result<EffectRenderGraph, EffectGraphBuildError> {
    build_effect_render_graph(std::slice::from_ref(effect), tt(0), WS)
}

fn build_at(effect: &EffectNode, time: TimelineTime) -> EffectRenderGraph {
    build_effect_render_graph(std::slice::from_ref(effect), time, WS).expect("build at time")
}

fn prism_op(graph: &EffectRenderGraph) -> Option<PrismBlurGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::PrismBlur { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::PrismBlur { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn prism_op_count(graph: &EffectRenderGraph) -> usize {
    graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::PrismBlur { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::PrismBlur { .. },
                        ..
                    }
            )
        })
        .count()
}

fn legacy_grade_op(graph: &EffectRenderGraph) -> Option<f32> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::ChromaticAberration { amount },
            ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::ChromaticAberration { amount },
            ..
        } => Some(*amount),
        _ => None,
    })
}

fn any_effect_op(graph: &EffectRenderGraph) -> bool {
    graph.nodes.iter().any(|node| {
        matches!(
            &node.kind,
            EffectGraphNodeKind::UnaryEffect { .. } | EffectGraphNodeKind::DomainEffect { .. }
        )
    })
}

fn node_grade(effect: &EffectNode) -> PrismBlurGrade {
    prism_op(&build(effect).expect("fresh v2 node compiles")).expect("Prism Blur op")
}

fn node_grade_at(effect: &EffectNode, time: TimelineTime) -> PrismBlurGrade {
    prism_op(&build_at(effect, time)).expect("Prism Blur op")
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

fn signature_at(effect: &EffectNode, time: TimelineTime) -> u64 {
    compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, WS)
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

fn assert_close(actual: &[[f32; 4]], expected: &[[f32; 4]], tolerance: f32, label: &str) {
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

fn run_ops(
    ops: Vec<EffectRenderOp>,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
) -> Vec<[f32; 4]> {
    let compiled = crate::compile_reference_effect_graph(&EffectRenderPlan { ops })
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
    let fresh = EffectNode::with_defaults(EffectType::ChromaticAberration);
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

#[test]
fn fresh_prism_blur_schema_has_amount_plus_six_v2_rows_and_frozen_legacy() {
    let fresh = EffectNode::with_defaults(EffectType::ChromaticAberration);
    let ordered = default_grouped_schema();
    assert_eq!(ordered.len(), 7, "one legacy amount + six v2 properties");
    assert_eq!(
        ordered,
        vec![
            (
                "amount".to_owned(),
                "色差强度".to_owned(),
                "色差".to_owned()
            ),
            (
                "position".to_owned(),
                "位置".to_owned(),
                "棱镜模糊".to_owned()
            ),
            (
                "blur_strength".to_owned(),
                "模糊强度".to_owned(),
                "棱镜模糊".to_owned(),
            ),
            (
                "aberration_distance".to_owned(),
                "像差距离".to_owned(),
                "棱镜模糊".to_owned(),
            ),
            (
                "aberration_strength".to_owned(),
                "像差强度".to_owned(),
                "棱镜模糊".to_owned(),
            ),
            (
                "vignette_size".to_owned(),
                "暗角大小".to_owned(),
                "棱镜模糊".to_owned(),
            ),
            (
                "vignette_sharpness".to_owned(),
                "暗角锐度".to_owned(),
                "棱镜模糊".to_owned(),
            ),
        ]
    );

    // Canonical single-centre contract: no separate scalar X/Y keys, no
    // duplicate point row, no third stored centre.
    for absent in [
        "x_position",
        "y_position",
        "xy_position",
        "center_x_pos",
        "center_y_pos",
    ] {
        assert!(
            fresh.properties.property(&path(absent)).is_none(),
            "unexpected duplicate centre key {absent}"
        );
    }
    assert_eq!(
        fresh.properties.iter().count(),
        7,
        "fresh bag must not store any extra centre"
    );

    let type_of = |p: &str| {
        fresh
            .properties
            .property(&path(p))
            .expect("fresh property")
            .descriptor
            .schema
            .value_type
    };
    assert_eq!(type_of("amount"), PropertyValueType::Float);
    assert_eq!(type_of("position"), PropertyValueType::Vec2);
    for scalar in [
        "blur_strength",
        "aberration_distance",
        "aberration_strength",
        "vignette_size",
        "vignette_sharpness",
    ] {
        assert_eq!(type_of(scalar), PropertyValueType::Float);
    }

    // Exact workbook defaults: f32 values, position Vec2(.5,.5), legacy amount 0.
    let default_of = |p: &str| {
        fresh
            .properties
            .property(&path(p))
            .expect("fresh property")
            .descriptor
            .schema
            .default_value
            .clone()
    };
    assert_eq!(default_of("amount"), float(0.0));
    assert_eq!(default_of("position"), point(0.5, 0.5));
    for (p, expected) in [
        ("blur_strength", crate::PRISM_BLUR_DEFAULT_BLUR_STRENGTH),
        (
            "aberration_distance",
            crate::PRISM_BLUR_DEFAULT_ABERRATION_DISTANCE,
        ),
        (
            "aberration_strength",
            crate::PRISM_BLUR_DEFAULT_ABERRATION_STRENGTH,
        ),
        ("vignette_size", crate::PRISM_BLUR_DEFAULT_VIGNETTE_SIZE),
        (
            "vignette_sharpness",
            crate::PRISM_BLUR_DEFAULT_VIGNETTE_SHARPNESS,
        ),
    ] {
        match default_of(p) {
            PropertyValue::Float(value) => {
                assert_eq!(value.to_bits(), expected.to_bits(), "{p} default bits");
            }
            other => panic!("{p} default is not Float: {other:?}"),
        }
    }

    // Units: normalized centre/distance, unitless strengths and vignette rows.
    let unit_of = |p: &str| {
        fresh
            .properties
            .property(&path(p))
            .expect("fresh property")
            .descriptor
            .schema
            .unit
    };
    assert_eq!(unit_of("amount"), ParameterUnit::Unitless);
    assert_eq!(unit_of("position"), ParameterUnit::Normalized);
    assert_eq!(unit_of("aberration_distance"), ParameterUnit::Normalized);
    for unitless in [
        "blur_strength",
        "aberration_strength",
        "vignette_size",
        "vignette_sharpness",
    ] {
        assert_eq!(unit_of(unitless), ParameterUnit::Unitless, "{unitless}");
    }

    // Hard ranges, defaults and steps of every numeric contract (both Vec2
    // components share position's 0..=1 contract).
    let contracts = |p: &str| {
        fresh
            .properties
            .property(&path(p))
            .expect("fresh property")
            .descriptor
            .schema
            .numeric
            .as_ref()
            .expect("numeric contract")
            .iter()
            .map(|contract| {
                (
                    contract.hard_range.min,
                    contract.hard_range.max,
                    contract.step,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(contracts("amount"), vec![(0.0, 1.0, Some(0.01))]);
    assert_eq!(
        contracts("position"),
        vec![(0.0, 1.0, Some(0.001)), (0.0, 1.0, Some(0.001))]
    );
    assert_eq!(contracts("blur_strength"), vec![(0.0, 1.0, Some(0.01))]);
    assert_eq!(
        contracts("aberration_distance"),
        vec![(0.0, 0.25, Some(0.001))]
    );
    assert_eq!(
        contracts("aberration_strength"),
        vec![(0.0, 1.0, Some(0.01))]
    );
    assert_eq!(contracts("vignette_size"), vec![(0.0, 1.0, Some(0.01))]);
    assert_eq!(
        contracts("vignette_sharpness"),
        vec![(0.0, 16.0, Some(0.05))]
    );

    // New FTL addresses follow the existing builtin parameter-message shape.
    for p in [
        "amount",
        "position",
        "blur_strength",
        "aberration_distance",
        "aberration_strength",
        "vignette_size",
        "vignette_sharpness",
    ] {
        assert_eq!(
            fresh
                .properties
                .property(&path(p))
                .expect("fresh property")
                .descriptor
                .schema
                .message_id,
            format!("mondrian.effect.builtin.chromatic_aberration.{p}.label")
        );
    }

    // Frozen legacy schema: exactly the old amount descriptor, identical to the
    // amount row retained in the fresh bag; no v2 fields, never backfilled.
    let legacy = crate::effect::legacy_chromatic_aberration_properties();
    assert_eq!(legacy.iter().count(), 1);
    let legacy_amount = legacy.property(&path("amount")).expect("legacy amount");
    let fresh_amount = fresh.properties.property(&path("amount")).expect("fresh amount");
    assert_eq!(legacy_amount.descriptor, fresh_amount.descriptor);
    assert_eq!(legacy_amount.descriptor.display_name, "色差强度");
    assert_eq!(
        legacy_amount.descriptor.ui_metadata.group_name.as_deref(),
        Some("色差")
    );
    for p in crate::PRISM_BLUR_V2_PARAMETER_IDS {
        assert!(
            legacy.property(&path(p)).is_none(),
            "legacy must not carry {p}"
        );
    }

    // `instantiate_effect_node` uses the same fresh schema (no contextual
    // initializer): seven rows, the legacy amount left at 0.
    let instantiated =
        instantiate_effect_node(EffectType::ChromaticAberration).expect("instantiate");
    assert_eq!(instantiated.properties.iter().count(), 7);
    assert_eq!(
        instantiated.properties.iter().count(),
        fresh.properties.iter().count()
    );
}

#[test]
fn legacy_amount_only_bag_is_frozen_across_schema_serialization_op_hash_route_and_pixels() {
    let legacy = legacy_node(&[("amount", float(0.25))]);
    assert_eq!(legacy.properties.iter().count(), 1);
    assert!(!chromatic_aberration_uses_prism_dialect(&legacy));
    assert_eq!(prism_blur_dialect(&legacy), Ok(PrismBlurDialect::Legacy));
    assert_eq!(prism_blur_grade_from_node(&legacy, tt(0)), Ok(None));

    let graph = build(&legacy).expect("frozen legacy bag compiles");
    assert_eq!(legacy_grade_op(&graph), Some(0.25));
    assert_eq!(prism_op(&graph), None);
    assert_eq!(prism_op_count(&graph), 0);

    let op = EffectRenderOp::ChromaticAberration { amount: 0.25 };
    assert_eq!(hash_tag(&op), 4, "legacy hash tag stays 4");
    assert_eq!(shape_tag(&op), 5, "legacy shape tag stays 5");
    assert_eq!(op.estimated_cost(), 4);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        1
    );
    let requirements = crate::graph::render_op_requirements(&op);
    assert_eq!(
        requirements.execution_modes,
        EffectExecutionModes::CPU_U8
            .union(EffectExecutionModes::CPU_F32)
            .union(EffectExecutionModes::GPU_F32),
        "legacy Chromatic Aberration keeps both CPU modes and gains Float32 GPU"
    );
    assert_eq!(
        requirements.roi_from_effect_input,
        EffectRoiPropagation::FullFrame
    );
    assert_eq!(
        requirements.temporal_input,
        crate::EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(
        requirements.determinism,
        crate::EffectDeterminism::Deterministic
    );
    assert_eq!(
        crate::gpu_pipeline::spatial_pass_for(&op),
        Some(crate::EffectGpuSpatialPass::ChromaticAberration { amount: 0.25 })
    );

    // Legacy CPU Float pixels are exactly the frozen reference op.
    let pixels = test_frame(13, 11);
    let actual = run_frame(&legacy, &pixels, 13, 11, tt(0));
    let reference = run_ops(vec![op.clone()], &pixels, 13, 11);
    assert_close(&actual, &reference, 1.0e-6, "legacy float pixels");

    // The raw RGBA8 op arm still runs the untouched old kernel; the compiled
    // legacy clip retains its Float32 definition contract.
    let compiled = compile_clip_effect_graph(std::slice::from_ref(&legacy), &[], tt(0), WS)
        .expect("legacy RGBA8 compile");
    let mut u8_input = Vec::with_capacity(5 * 5 * 4);
    for index in 0..25u8 {
        u8_input.extend_from_slice(&[index * 10, 255 - index * 8, index * 3, 255]);
    }
    let mut raw_u8 = u8_input.clone();
    crate::adjustment::apply_render_op(&mut raw_u8, 5, 5, &op, 0).expect("legacy raw u8");
    assert_ne!(
        raw_u8, u8_input,
        "legacy raw RGBA8 path still transforms pixels"
    );
    assert!(
        apply_compiled_effect_graph(&u8_input, 5, 5, &compiled, 0).is_err(),
        "legacy compiled Chromatic Aberration requires Float32"
    );

    assert_spatial_route(
        &compiled,
        crate::EffectGpuSpatialPass::ChromaticAberration { amount: 0.25 },
    );
    assert!(lower_effect_graph_to_gpu_plan(&compiled).is_err());
    let legacy_lower = crate::gpu_plan::lower_point_op(EffectGraphNodeId(0), &op)
        .expect_err("legacy Chromatic Aberration is a spatial operation");
    assert!(matches!(
        legacy_lower,
        crate::EffectGpuPlanBlocker::UnsupportedOperation { op: "chromatic_aberration", .. }
    ));

    // The legacy bag serializes only its one amount property and is never
    // backfilled with v2 keys; reopening keeps the same old op and signature.
    let json = serde_json::to_value(&legacy).expect("serialize legacy");
    let bag = json["properties"]["properties"].as_object().expect("property map");
    assert_eq!(bag.len(), 1);
    assert!(bag.contains_key(&path("amount")));
    for p in crate::PRISM_BLUR_V2_PARAMETER_IDS {
        assert!(!bag.contains_key(&path(p)), "legacy JSON grew {p}");
    }
    let reopened: EffectNode = serde_json::from_value(json).expect("deserialize legacy");
    assert_eq!(reopened.properties.iter().count(), 1);
    for p in crate::PRISM_BLUR_V2_PARAMETER_IDS {
        assert!(reopened.properties.property(&path(p)).is_none());
    }
    let reopened_graph = build(&reopened).expect("reopened legacy compiles");
    assert_eq!(legacy_grade_op(&reopened_graph), Some(0.25));
    assert_eq!(prism_op(&reopened_graph), None);
    assert_eq!(signature(&legacy), signature(&reopened));

    // All legacy amount bounds use the old op, and zero emits nothing.
    assert!(
        legacy_grade_op(&build(&legacy_node(&[("amount", float(0.0))])).expect("zero")).is_none()
    );
    assert_eq!(
        legacy_grade_op(&build(&legacy_node(&[("amount", float(1.0))])).expect("one")),
        Some(1.0)
    );

    // Frozen schema validation accepts legacy and fresh bags; a tampered legacy
    // descriptor fails against the frozen contract, not the fresh v2 schema.
    let definition = effect_definition(&EffectType::ChromaticAberration).expect("definition");
    crate::prepared::validate_effect_schema_in_project(&legacy, &definition, None)
        .expect("frozen legacy validates");
    crate::prepared::validate_effect_schema_in_project(&fresh_node(&[]), &definition, None)
        .expect("fresh v2 validates");

    let mut tampered_legacy = serde_json::to_value(&legacy).unwrap();
    tampered_legacy["properties"]["properties"][path("amount")]["descriptor"]["schema"]
        ["default_value"] = serde_json::json!({"Float": 0.5});
    let tampered_legacy: EffectNode = serde_json::from_value(tampered_legacy).unwrap();
    let error =
        crate::prepared::validate_effect_schema_in_project(&tampered_legacy, &definition, None)
            .expect_err("tampered legacy schema must fail");
    invalid(&error, "frozen contract");
    invalid(&error, "amount");
}

#[test]
fn fresh_default_node_emits_one_prism_blur_op_and_cpu_pixels_match_kernel() {
    let fresh = fresh_node(&[]);
    assert!(chromatic_aberration_uses_prism_dialect(&fresh));
    assert_eq!(prism_blur_dialect(&fresh), Ok(PrismBlurDialect::PrismBlur));
    assert_eq!(
        prism_blur_grade_from_node(&fresh, tt(0)),
        Ok(Some(PrismBlurGrade::default()))
    );

    let graph = build(&fresh).expect("default fresh node compiles");
    assert_eq!(prism_op(&graph), Some(PrismBlurGrade::default()));
    assert_eq!(prism_op_count(&graph), 1);
    assert_eq!(
        legacy_grade_op(&graph),
        None,
        "fresh default must not emit the legacy op"
    );

    // The default grade is non-identity and rendered through the CPU kernel.
    let width = 33usize;
    let height = 23usize;
    // Opaque frame: alpha handling is covered by the kernel unit tests; here the
    // default blur/dispersion/vignette probes must keep full coverage.
    let pixels: Vec<[f32; 4]> = test_frame(width, height)
        .into_iter()
        .map(|pixel| [pixel[0], pixel[1], pixel[2], 1.0])
        .collect();
    let actual = run_frame(&fresh, &pixels, width as u32, height as u32, tt(0));
    let mut expected = pixels.clone();
    prism_blur_frame_f32(&mut expected, width, height, &PrismBlurGrade::default())
        .expect("kernel frame");
    assert_close(&actual, &expected, 1.0e-6, "default graph vs CPU kernel");
    assert_ne!(
        actual, pixels,
        "the default Prism Blur grade changes pixels"
    );
    let centre = (height / 2) * width + width / 2;
    assert_ne!(
        actual[centre], pixels[centre],
        "blur/dispersion probe at centre"
    );
    assert_ne!(actual[0], pixels[0], "corner probe");
    assert!((actual[0][3] - 1.0).abs() < 2.0e-5);

    // It is not silently the old amount op (both the op and pixels differ).
    let legacy_default = legacy_node(&[]);
    let legacy_graph = build(&legacy_default).expect("legacy default compiles");
    assert_eq!(prism_op(&legacy_graph), None);
    assert!(
        !any_effect_op(&legacy_graph),
        "legacy amount 0 is the old identity"
    );
    assert_ne!(signature(&fresh), signature(&legacy_default));
}

#[test]
fn dialect_selection_is_structural_and_requires_complete_fresh_bag() {
    let fresh = fresh_node(&[]);
    let legacy = legacy_node(&[]);

    // Legacy with a non-default amount stays legacy; any v2 key selects v2.
    let legacy_strong = legacy_node(&[("amount", float(0.9))]);
    assert!(!chromatic_aberration_uses_prism_dialect(&legacy_strong));
    assert_eq!(
        legacy_grade_op(&build(&legacy_strong).expect("legacy compiles")),
        Some(0.9)
    );
    assert_eq!(
        prism_op(&build(&legacy_strong).expect("legacy compiles")),
        None
    );

    // All zero values are still the v2 dialect: identity emits no op, and the
    // legacy amount mixed into the fresh bag is inert.
    let all_zero = fresh_node(&[
        ("amount", float(0.9)),
        ("position", point(0.0, 0.0)),
        ("blur_strength", float(0.0)),
        ("aberration_distance", float(0.0)),
        ("aberration_strength", float(0.0)),
        ("vignette_size", float(0.0)),
        ("vignette_sharpness", float(0.0)),
    ]);
    assert!(chromatic_aberration_uses_prism_dialect(&all_zero));
    assert_eq!(
        prism_blur_dialect(&all_zero),
        Ok(PrismBlurDialect::PrismBlur)
    );
    let zero_grade = prism_blur_grade_from_node(&all_zero, tt(0)).expect("grade").expect("v2");
    assert!(zero_grade.is_identity());
    let zero_graph = build(&all_zero).expect("all-zero v2 compiles");
    assert!(
        !any_effect_op(&zero_graph),
        "exact identity must append no op"
    );
    assert_eq!(prism_op(&zero_graph), None);
    assert_eq!(legacy_grade_op(&zero_graph), None);

    // A partial v2 bag fails closed naming the first missing fresh field; no
    // defaults, no legacy fallback, no silent migration.
    let fresh_names = [
        "amount",
        "position",
        "blur_strength",
        "aberration_distance",
        "aberration_strength",
        "vignette_size",
        "vignette_sharpness",
    ];
    for removed in fresh_names {
        let partial = remove(&fresh, removed);
        assert!(
            chromatic_aberration_uses_prism_dialect(&partial),
            "removing {removed} from a fresh bag must stay structurally v2"
        );
        assert_eq!(
            prism_blur_dialect(&partial),
            Err(PrismBlurError::MissingParameter { parameter: removed }),
            "{removed}"
        );
        let error = build(&partial).expect_err("partial fresh bag must fail");
        invalid(&error, removed);
        invalid(&error, "prism blur");
    }
    // A malformed bag with only amount + one v2 key is still classified v2 by
    // the presentation predicate and rejected by the grader.
    let mut partial = fresh.clone();
    for removed in [
        "blur_strength",
        "aberration_distance",
        "aberration_strength",
        "vignette_size",
        "vignette_sharpness",
    ] {
        partial = remove(&partial, removed);
    }
    assert!(chromatic_aberration_uses_prism_dialect(&partial));
    let error = build(&partial).expect_err("one-v2-key bag must fail");
    invalid(&error, "missing parameter");
    invalid(&error, "blur_strength");

    // An extra stored key is a mixed bag and fails closed for both dialects.
    let mixed = with_extra_key(&fresh);
    assert!(chromatic_aberration_uses_prism_dialect(&mixed));
    assert_eq!(
        prism_blur_dialect(&mixed),
        Err(PrismBlurError::MixedDialect)
    );
    invalid(
        &build(&mixed).expect_err("mixed fresh bag must fail"),
        "prism blur",
    );
    let legacy_mixed = with_extra_key(&legacy);
    assert!(!chromatic_aberration_uses_prism_dialect(&legacy_mixed));
    assert_eq!(
        prism_blur_dialect(&legacy_mixed),
        Err(PrismBlurError::MixedDialect)
    );
    invalid(
        &build(&legacy_mixed).expect_err("mixed legacy bag must fail"),
        "prism blur",
    );

    // A legacy bag with no amount is incomplete under the frozen contract.
    let empty_legacy = remove(&legacy, "amount");
    assert_eq!(
        prism_blur_dialect(&empty_legacy),
        Err(PrismBlurError::MissingParameter { parameter: "amount" })
    );
    invalid(
        &build(&empty_legacy).expect_err("empty legacy bag must fail"),
        "amount",
    );

    // Wrong effect type is a typed error, never a silent legacy fallback.
    let other = EffectNode::with_defaults(EffectType::GaussianBlur);
    assert!(!chromatic_aberration_uses_prism_dialect(&other));
    assert_eq!(
        prism_blur_dialect(&other),
        Err(PrismBlurError::WrongEffectType)
    );
    assert_eq!(
        prism_blur_grade_from_node(&other, tt(0)),
        Err(PrismBlurError::WrongEffectType)
    );
}

#[test]
fn v2_validation_names_failed_parameter_and_fails_closed() {
    let base = fresh_node(&[]);
    let cases: &[(&str, serde_json::Value, &str)] = &[
        // Wrong value types: position only accepts Vec2, scalars only Float.
        ("position", serde_json::json!({"Float": 0.5}), "position"),
        ("position", serde_json::json!({"Bool": true}), "position"),
        ("position", serde_json::json!({"Enum": "x"}), "position"),
        (
            "blur_strength",
            serde_json::json!({"Vec2": [0.5, 0.5]}),
            "blur_strength",
        ),
        (
            "blur_strength",
            serde_json::json!({"Bool": true}),
            "blur_strength",
        ),
        (
            "aberration_distance",
            serde_json::json!({"Vec2": [0.5, 0.5]}),
            "aberration_distance",
        ),
        (
            "aberration_strength",
            serde_json::json!({"Enum": "x"}),
            "aberration_strength",
        ),
        (
            "vignette_size",
            serde_json::json!({"Bool": true}),
            "vignette_size",
        ),
        (
            "vignette_sharpness",
            serde_json::json!({"Vec2": [0.5, 0.5]}),
            "vignette_sharpness",
        ),
        // Out of range, both components of position and every scalar.
        (
            "position",
            serde_json::json!({"Vec2": [1.001, 0.5]}),
            "position.x",
        ),
        (
            "position",
            serde_json::json!({"Vec2": [0.5, -0.001]}),
            "position.y",
        ),
        (
            "position",
            serde_json::json!({"Vec2": [1.0e39, 0.5]}),
            "position.x",
        ),
        (
            "position",
            serde_json::json!({"Vec2": [0.5, -1.0e39]}),
            "position.y",
        ),
        (
            "blur_strength",
            serde_json::json!({"Float": 1.001}),
            "blur_strength",
        ),
        (
            "blur_strength",
            serde_json::json!({"Float": -0.001}),
            "blur_strength",
        ),
        (
            "aberration_distance",
            serde_json::json!({"Float": 0.251}),
            "aberration_distance",
        ),
        (
            "aberration_distance",
            serde_json::json!({"Float": -0.001}),
            "aberration_distance",
        ),
        (
            "aberration_strength",
            serde_json::json!({"Float": 1.001}),
            "aberration_strength",
        ),
        (
            "aberration_strength",
            serde_json::json!({"Float": -0.001}),
            "aberration_strength",
        ),
        (
            "vignette_size",
            serde_json::json!({"Float": 1.001}),
            "vignette_size",
        ),
        (
            "vignette_size",
            serde_json::json!({"Float": -0.001}),
            "vignette_size",
        ),
        (
            "vignette_sharpness",
            serde_json::json!({"Float": 16.001}),
            "vignette_sharpness",
        ),
        (
            "vignette_sharpness",
            serde_json::json!({"Float": -0.001}),
            "vignette_sharpness",
        ),
        // Stored JSON numbers that overflow f32 arrive as +/- infinity.
        (
            "blur_strength",
            serde_json::json!({"Float": 1.0e39}),
            "blur_strength",
        ),
        (
            "blur_strength",
            serde_json::json!({"Float": -1.0e39}),
            "blur_strength",
        ),
        (
            "aberration_distance",
            serde_json::json!({"Float": 1.0e39}),
            "aberration_distance",
        ),
        (
            "aberration_strength",
            serde_json::json!({"Float": 1.0e39}),
            "aberration_strength",
        ),
        (
            "vignette_size",
            serde_json::json!({"Float": 1.0e39}),
            "vignette_size",
        ),
        (
            "vignette_sharpness",
            serde_json::json!({"Float": 1.0e39}),
            "vignette_sharpness",
        ),
        (
            "aberration_distance",
            serde_json::json!({"Float": -1.0e39}),
            "aberration_distance",
        ),
        (
            "aberration_strength",
            serde_json::json!({"Float": -1.0e39}),
            "aberration_strength",
        ),
        (
            "vignette_size",
            serde_json::json!({"Float": -1.0e39}),
            "vignette_size",
        ),
        (
            "vignette_sharpness",
            serde_json::json!({"Float": -1.0e39}),
            "vignette_sharpness",
        ),
    ];
    for (p, value, needle) in cases {
        let error =
            build(&replace(&base, p, value.clone())).expect_err("invalid v2 value must fail");
        invalid(&error, needle);
        invalid(&error, "prism blur");
    }

    // Inclusive hard-range endpoints and the zero boundaries are all accepted.
    let maximum = fresh_node(&[
        ("position", point(1.0, 1.0)),
        ("blur_strength", float(1.0)),
        ("aberration_distance", float(0.25)),
        ("aberration_strength", float(1.0)),
        ("vignette_size", float(1.0)),
        ("vignette_sharpness", float(16.0)),
    ]);
    let max_grade = node_grade(&maximum);
    assert_eq!(max_grade.position(), [1.0, 1.0]);
    assert_eq!(max_grade.blur_strength(), 1.0);
    assert_eq!(max_grade.aberration_distance(), 0.25);
    assert_eq!(max_grade.aberration_strength(), 1.0);
    assert_eq!(max_grade.vignette_size(), 1.0);
    assert_eq!(max_grade.vignette_sharpness(), 16.0);
    let minimum = fresh_node(&[
        ("position", point(0.0, 0.0)),
        ("blur_strength", float(0.0)),
        ("aberration_distance", float(0.25)),
        ("aberration_strength", float(0.0)),
        ("vignette_size", float(0.0)),
        ("vignette_sharpness", float(0.0)),
    ]);
    let min_grade =
        prism_blur_grade_from_node(&minimum, tt(0)).expect("minimum grade").expect("v2");
    assert_eq!(min_grade.position(), [0.0, 0.0]);
    assert!(
        min_grade.is_identity(),
        "b=0, s=0 and v=0 is exact identity"
    );
    assert!(!any_effect_op(&build(&minimum).expect("minimum compiles")));
    // q=0 and the soft boundaries are valid, even with the vignette active.
    let soft = fresh_node(&[
        ("vignette_sharpness", float(0.0)),
        ("vignette_size", float(1.0)),
    ]);
    assert_eq!(node_grade(&soft).vignette_sharpness(), 0.0);
    assert!(build(&soft).is_ok());
}

#[test]
fn v2_animation_evaluates_position_and_scalars_at_exact_time() {
    let mut node = fresh_node(&[]);
    for (p, start, end) in [
        ("position", point(0.25, 0.75), point(0.75, 0.25)),
        ("blur_strength", float(0.0), float(0.4)),
        ("aberration_distance", float(0.04), float(0.24)),
        ("aberration_strength", float(0.2), float(0.8)),
        ("vignette_size", float(0.0), float(0.4)),
        ("vignette_sharpness", float(4.0), float(14.0)),
    ] {
        node.properties
            .set_keyframe(&path(p), Keyframe::linear(tt(0), start))
            .expect("start keyframe");
        node.properties
            .set_keyframe(&path(p), Keyframe::linear(tt(10), end))
            .expect("end keyframe");
    }
    assert_eq!(
        node.properties.iter().count(),
        7,
        "animation adds no scalar X/Y aliases"
    );

    let at0 = node_grade_at(&node, tt(0));
    assert_eq!(at0.position(), [0.25, 0.75]);
    assert!((at0.blur_strength() - 0.0).abs() < 1.0e-6);
    assert!((at0.aberration_distance() - 0.04).abs() < 1.0e-6);
    assert!((at0.aberration_strength() - 0.2).abs() < 1.0e-6);
    assert!((at0.vignette_size() - 0.0).abs() < 1.0e-6);
    assert!((at0.vignette_sharpness() - 4.0).abs() < 1.0e-5);

    let at10 = node_grade_at(&node, tt(10));
    assert_eq!(at10.position(), [0.75, 0.25]);
    assert!((at10.blur_strength() - 0.4).abs() < 1.0e-6);
    assert!((at10.aberration_distance() - 0.24).abs() < 1.0e-6);
    assert!((at10.aberration_strength() - 0.8).abs() < 1.0e-6);
    assert!((at10.vignette_size() - 0.4).abs() < 1.0e-6);
    assert!((at10.vignette_sharpness() - 14.0).abs() < 1.0e-5);

    // Midpoint linear evaluation covers both Vec2 components and all scalars.
    let at5 = node_grade_at(&node, tt(5));
    for (actual, expected) in at5
        .effective_controls()
        .into_iter()
        .zip([0.5_f32, 0.5, 0.2, 0.14, 0.5, 0.2, 9.0])
    {
        assert!((actual - expected).abs() < 2.0e-5, "{actual} vs {expected}");
    }

    // Exact-time evaluation reaches the rendered frame and cache signature.
    assert_ne!(signature_at(&node, tt(0)), signature_at(&node, tt(5)));
    assert_ne!(signature_at(&node, tt(5)), signature_at(&node, tt(10)));
    let pixels = test_frame(25, 17);
    let frame0 = run_frame(&node, &pixels, 25, 17, tt(0));
    let frame10 = run_frame(&node, &pixels, 25, 17, tt(10));
    assert_ne!(
        frame0, frame10,
        "animated optical controls must reach pixels"
    );

    // The one Vec2 row is a single canonical value: editing its X component
    // keeps the stored Y component, and no separate X/Y property appears.
    let mut edited = fresh_node(&[]);
    let stored = match edited.evaluate_property(&path("position"), tt(0)) {
        Some(PropertyValue::Vec2(value)) => value,
        other => panic!("position must evaluate as Vec2, got {other:?}"),
    };
    assert_eq!(stored, glam::Vec2::new(0.5, 0.5));
    edited
        .set_static_value_by_parameter(&id("position"), point(0.25, stored.y))
        .expect("edit X component");
    assert_eq!(node_grade(&edited).position(), [0.25, 0.5]);
    assert!(edited.properties.property(&path("x_position")).is_none());
    assert!(edited.properties.property(&path("y_position")).is_none());
    assert!(edited.properties.property(&path("position")).is_some());
}

#[test]
fn namespaced_clip_placement_keeps_prism_dialect_grade_and_legacy_ops() {
    // Placing an effect on a clip namespaces every authoring path. Dialect
    // selection, evaluation and hashing must follow the stable parameter
    // identity, not the canonical unplaced path.
    let mut fresh = fresh_node(&[]);
    fresh.instantiate_for_clip("棱镜模糊".to_owned());
    assert!(
        fresh.properties.iter().all(|(stored_path, _)| stored_path != path("position")
            && !stored_path.starts_with("effect.chromatic_aberration.")),
        "clip placement must namespace authoring paths"
    );
    assert!(chromatic_aberration_uses_prism_dialect(&fresh));
    assert_eq!(prism_blur_dialect(&fresh), Ok(PrismBlurDialect::PrismBlur));
    assert_eq!(
        prism_blur_grade_from_node(&fresh, tt(0)),
        Ok(Some(PrismBlurGrade::default()))
    );
    let graph = build(&fresh).expect("placed fresh node compiles");
    assert_eq!(prism_op(&graph), Some(PrismBlurGrade::default()));
    assert_eq!(prism_op_count(&graph), 1);
    assert_eq!(legacy_grade_op(&graph), None);
    let width = 19usize;
    let height = 13usize;
    let pixels = test_frame(width, height);
    let mut expected = pixels.clone();
    prism_blur_frame_f32(&mut expected, width, height, &PrismBlurGrade::default())
        .expect("kernel frame");
    assert_close(
        &run_frame(&fresh, &pixels, width as u32, height as u32, tt(0)),
        &expected,
        1.0e-6,
        "placed fresh graph vs kernel",
    );

    // Editing the inert legacy amount through its stable identity on a placed
    // fresh bag still changes neither grade, op hash nor pixels.
    let mut edited = fresh.clone();
    edited
        .set_static_value_by_parameter(&id("amount"), float(1.0))
        .expect("set namespaced amount");
    assert_eq!(
        prism_op(&build(&edited).expect("edited compiles")),
        Some(PrismBlurGrade::default())
    );
    assert_eq!(signature(&edited), signature(&fresh));
    assert_eq!(
        run_frame(&edited, &pixels, width as u32, height as u32, tt(0)),
        run_frame(&fresh, &pixels, width as u32, height as u32, tt(0))
    );

    // A placed legacy amount-only bag stays legacy and emits the old op.
    let mut legacy = legacy_node(&[("amount", float(0.25))]);
    legacy.instantiate_for_clip("色差".to_owned());
    assert!(!chromatic_aberration_uses_prism_dialect(&legacy));
    assert_eq!(prism_blur_dialect(&legacy), Ok(PrismBlurDialect::Legacy));
    assert_eq!(prism_blur_grade_from_node(&legacy, tt(0)), Ok(None));
    let graph = build(&legacy).expect("placed legacy compiles");
    assert_eq!(legacy_grade_op(&graph), Some(0.25));
    assert_eq!(prism_op(&graph), None);
    assert!(legacy
        .properties
        .iter()
        .all(|(_, property)| property.descriptor.parameter_id() == &id("amount")));
}

#[test]
fn hash_includes_seven_values_and_ignores_legacy_amount() {
    let default = fresh_node(&[]);
    let default_grade = node_grade(&default);
    let default_signature = signature(&default);

    // Changing any of the seven effective controls changes the op hash and the
    // compiled clip signature.
    for (p, value) in [
        ("position", point(0.51, 0.5)),
        ("position", point(0.5, 0.51)),
        ("blur_strength", float(0.21)),
        ("aberration_distance", float(0.051)),
        ("aberration_strength", float(0.41)),
        ("vignette_size", float(0.11)),
        ("vignette_sharpness", float(5.1)),
    ] {
        let changed = fresh_node(&[(p, value)]);
        assert_ne!(node_grade(&changed), default_grade, "{p}");
        assert_ne!(signature(&changed), default_signature, "{p}");
        assert_eq!(
            hash_tag(&EffectRenderOp::PrismBlur { grade: node_grade(&changed) }),
            195
        );
    }

    // The legacy amount is inert in v2: editing it changes neither pixels nor
    // the grade, op hash or cache signature.
    let amount_one = fresh_node(&[("amount", float(1.0))]);
    assert_eq!(
        prism_op(&build(&amount_one).expect("compiles")),
        Some(default_grade)
    );
    assert_eq!(signature(&amount_one), default_signature);
    let pixels = test_frame(19, 13);
    assert_eq!(
        run_frame(&default, &pixels, 19, 13, tt(0)),
        run_frame(&amount_one, &pixels, 19, 13, tt(0))
    );

    // Hash byte layout: tag 195 followed by the seven canonical f32 bits.
    let default_op = EffectRenderOp::PrismBlur { grade: default_grade };
    let mut hasher = RecordingHasher::default();
    default_op.hash_signature(&mut hasher);
    let mut expected_bytes = vec![195u8];
    for value in default_grade.effective_controls() {
        expected_bytes.extend_from_slice(&value.to_bits().to_le_bytes());
    }
    assert_eq!(
        hasher.bytes, expected_bytes,
        "tag 195 + seven f32 controls in order"
    );

    // Negative zero canonicalizes to positive zero for every field: the same
    // grade bits, hash and signature as positive zero.
    let neg_zero = fresh_node(&[
        ("blur_strength", float(0.2)),
        ("aberration_distance", float(-0.0)),
        ("aberration_strength", float(0.4)),
        ("vignette_size", float(-0.0)),
        ("vignette_sharpness", float(5.0)),
        ("position", point(-0.0, 0.5)),
    ]);
    let pos_zero = fresh_node(&[
        ("blur_strength", float(0.2)),
        ("aberration_distance", float(0.0)),
        ("aberration_strength", float(0.4)),
        ("vignette_size", float(0.0)),
        ("vignette_sharpness", float(5.0)),
        ("position", point(0.0, 0.5)),
    ]);
    let neg_grade = node_grade(&neg_zero);
    assert_eq!(neg_grade.effective_controls()[0].to_bits(), 0);
    assert_eq!(neg_grade.effective_controls()[3].to_bits(), 0);
    assert_eq!(neg_grade.effective_controls()[5].to_bits(), 0);
    assert_eq!(neg_grade, node_grade(&pos_zero));
    assert_eq!(signature(&neg_zero), signature(&pos_zero));

    // Inactive fields are still part of the cache key even when pixels match:
    // moving position with dispersion off, and changing q with v=0, hash
    // differently but render identically.
    let blur_only = fresh_node(&[
        ("aberration_distance", float(0.0)),
        ("aberration_strength", float(0.0)),
        ("vignette_size", float(0.0)),
    ]);
    let blur_only_moved = fresh_node(&[
        ("position", point(0.1, 0.9)),
        ("aberration_distance", float(0.0)),
        ("aberration_strength", float(0.0)),
        ("vignette_size", float(0.0)),
    ]);
    let blur_only_q16 = fresh_node(&[
        ("aberration_distance", float(0.0)),
        ("aberration_strength", float(0.0)),
        ("vignette_size", float(0.0)),
        ("vignette_sharpness", float(16.0)),
    ]);
    assert_ne!(signature(&blur_only), signature(&blur_only_moved));
    assert_ne!(signature(&blur_only), signature(&blur_only_q16));
    let small = test_frame(17, 13);
    let baseline = run_frame(&blur_only, &small, 17, 13, tt(0));
    assert_eq!(baseline, run_frame(&blur_only_moved, &small, 17, 13, tt(0)));
    assert_eq!(baseline, run_frame(&blur_only_q16, &small, 17, 13, tt(0)));
}

#[test]
fn identity_emits_no_op_and_mechanism_neutrality_is_exact() {
    let width = 17usize;
    let height = 13usize;
    let pixels = test_frame(width, height);

    // Every exact-neutral combination compiles to no effect op at all.
    let neutral_cases = [
        vec![
            ("blur_strength", float(0.0)),
            ("aberration_distance", float(0.0)),
            ("aberration_strength", float(0.0)),
            ("vignette_size", float(0.0)),
        ],
        vec![
            ("blur_strength", float(0.0)),
            ("aberration_distance", float(0.25)),
            ("aberration_strength", float(0.0)),
            ("vignette_size", float(0.0)),
            ("vignette_sharpness", float(16.0)),
        ],
        vec![
            ("blur_strength", float(0.0)),
            ("aberration_distance", float(0.0)),
            ("aberration_strength", float(1.0)),
            ("vignette_size", float(0.0)),
        ],
        vec![
            ("position", point(0.0, 1.0)),
            ("blur_strength", float(0.0)),
            ("aberration_distance", float(0.0)),
            ("aberration_strength", float(0.0)),
            ("vignette_size", float(0.0)),
            ("vignette_sharpness", float(16.0)),
        ],
    ];
    for params in neutral_cases {
        let effect = fresh_node(&params);
        let grade = prism_blur_grade_from_node(&effect, tt(0)).expect("grade").expect("v2");
        assert!(grade.is_identity(), "{grade:?}");
        let graph = build(&effect).expect("neutral node compiles");
        assert!(!any_effect_op(&graph), "neutral grade must append no op");
        assert_eq!(
            run_frame(&effect, &pixels, width as u32, height as u32, tt(0)),
            pixels
        );
    }

    // Tiny positive values are active, never collapsed by an epsilon shortcut.
    for (field, value, distance_on, strength_on) in [
        ("blur_strength", 1.0e-12_f32, false, false),
        ("aberration_distance", 1.0e-12, false, true),
        ("aberration_strength", 1.0e-12, true, false),
        ("vignette_size", 1.0e-12, false, false),
    ] {
        let mut params = vec![
            ("blur_strength", float(0.0)),
            ("aberration_distance", float(0.0)),
            ("aberration_strength", float(0.0)),
            ("vignette_size", float(0.0)),
        ];
        for entry in params.iter_mut() {
            if entry.0 == "aberration_distance" && distance_on {
                entry.1 = float(0.25);
            }
            if entry.0 == "aberration_strength" && strength_on {
                entry.1 = float(0.4);
            }
            if entry.0 == field {
                entry.1 = float(value);
            }
        }
        let effect = fresh_node(&params);
        let grade = prism_blur_grade_from_node(&effect, tt(0)).expect("grade").expect("v2");
        assert!(!grade.is_identity(), "tiny {field} is active");
        let graph = build(&effect).expect("tiny-positive node compiles");
        assert_eq!(
            prism_op(&graph),
            Some(grade),
            "tiny {field} must emit the v2 op"
        );
        assert_eq!(prism_op_count(&graph), 1);
    }

    // The workbook default is non-identity and emits one op.
    let default = fresh_node(&[]);
    assert!(!node_grade(&default).is_identity());
    assert_eq!(
        prism_op_count(&build(&default).expect("default compiles")),
        1
    );
}

fn assert_spatial_route(
    compiled: &crate::CompiledEffectGraph,
    expected: crate::EffectGpuSpatialPass,
) {
    compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32,
        )
        .expect("float GPU admission");
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(compiled).unwrap();
    let [crate::EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
        panic!("one spatial stage expected");
    };
    assert_eq!(*pass, expected);
    assert_eq!(
        (pass.horizontal_halo(), pass.vertical_halo()),
        (u32::MAX, u32::MAX)
    );
}

#[test]
fn prism_blur_tags_cost_scratch_requirements_routes_and_gpu_admission() {
    let default_grade = PrismBlurGrade::default();
    let op = EffectRenderOp::PrismBlur { grade: default_grade };
    assert_eq!(
        hash_tag(&op),
        195,
        "STY-17 hash tag is the first free tag after GEN-09"
    );
    assert_eq!(shape_tag(&op), 195, "STY-17 shape tag is 195");
    assert_eq!(op.estimated_cost(), 5);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        2
    );
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 2);

    // Exact scratch accounting: two planes when blur runs, one for dispersion or
    // vignette alone, none for the exact identity grade (never emitted).
    let dispersion_only =
        PrismBlurGrade::new(crate::PRISM_BLUR_DEFAULT_POSITION, 0.0, 0.25, 1.0, 0.0, 5.0)
            .expect("dispersion only");
    let vignette_only =
        PrismBlurGrade::new(crate::PRISM_BLUR_DEFAULT_POSITION, 0.0, 0.0, 0.0, 0.5, 5.0)
            .expect("vignette only");
    let neutral = PrismBlurGrade::new(crate::PRISM_BLUR_DEFAULT_POSITION, 0.0, 0.0, 0.0, 0.0, 5.0)
        .expect("neutral");
    for (grade, expected) in [
        (dispersion_only, 1usize),
        (vignette_only, 1usize),
        (neutral, 0usize),
    ] {
        let op = EffectRenderOp::PrismBlur { grade };
        assert_eq!(
            crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
            2,
            "the planner always budgets two planes for the active op"
        );
        assert_eq!(
            crate::adjustment::render_op_f32_scratch_frames(&op),
            expected
        );
    }

    // Legacy tags/cost/scratch are untouched by the additive op.
    let legacy_op = EffectRenderOp::ChromaticAberration { amount: 0.25 };
    assert_eq!(hash_tag(&legacy_op), 4);
    assert_eq!(shape_tag(&legacy_op), 5);
    assert_eq!(legacy_op.estimated_cost(), 4);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&legacy_op),
        1
    );
    assert_ne!(hash_tag(&op), hash_tag(&legacy_op));
    assert_ne!(shape_tag(&op), shape_tag(&legacy_op));
    for consumed in [4u8, 5, 193, 194] {
        assert_ne!(hash_tag(&op), consumed);
        assert_ne!(shape_tag(&op), consumed);
    }

    // Both float backends use the same complete input frame.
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
        crate::EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(
        requirements.determinism,
        crate::EffectDeterminism::Deterministic
    );
    assert_eq!(
        crate::gpu_pipeline::spatial_pass_for(&op),
        Some(crate::EffectGpuSpatialPass::PrismBlur { grade: default_grade })
    );

    // Operation names for diagnostics and temporal/heterogeneous registries.
    assert_eq!(crate::execution::effect_render_op_name(&op), "prism_blur");
    assert_eq!(crate::gpu_plan::operation_name(&op), "prism_blur");
    assert_eq!(crate::temporal_execution::render_op_name(&op), "prism_blur");
    assert_eq!(
        crate::execution::effect_render_op_name(&legacy_op),
        "chromatic_aberration"
    );

    // Spatial kernels cannot run in the fused point interpreter.
    let lowered = crate::gpu_plan::lower_point_op(EffectGraphNodeId(0), &op)
        .expect_err("Prism Blur must not lower to a GPU point op");
    assert!(matches!(
        lowered,
        crate::EffectGpuPlanBlocker::UnsupportedOperation { op: "prism_blur", .. }
    ));

    let effect = fresh_node(&[]);
    let compiled = compile_clip_effect_graph(std::slice::from_ref(&effect), &[], tt(0), WS)
        .expect("compile default Prism Blur");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    assert_spatial_route(
        &compiled,
        crate::EffectGpuSpatialPass::PrismBlur { grade: default_grade },
    );
    assert!(lower_effect_graph_to_gpu_plan(&compiled).is_err());

    // The RGBA8 path refuses explicitly with the op name and requires_float32,
    // leaving the encoded buffer untouched; the compiled U8 route also fails.
    let mut u8_buffer = vec![37u8; 4];
    let u8_error = crate::adjustment::apply_render_op(&mut u8_buffer, 1, 1, &op, 0)
        .expect_err("Prism Blur must refuse RGBA8");
    match u8_error {
        crate::EffectExecutionError::InvalidRenderParameter { op, parameter } => {
            assert_eq!(op, "prism_blur");
            assert_eq!(parameter, "requires_float32");
        }
        other => panic!("unexpected u8 error: {other:?}"),
    }
    assert_eq!(u8_buffer, vec![37u8; 4]);
    assert!(apply_compiled_effect_graph(&[0u8; 4], 1, 1, &compiled, 0).is_err());

    // Heterogeneous CPU scratch accounting counts the two full-frame planes.
    let graph = build(&effect).expect("default graph");
    let node = graph
        .nodes
        .iter()
        .find(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::PrismBlur { .. }, .. }
            )
        })
        .expect("Prism Blur graph node");
    assert_eq!(
        crate::heterogeneous_execution::cpu_node_scratch_frames(node).expect("scratch accounting"),
        2
    );
    let dispersion_effect = fresh_node(&[
        ("blur_strength", float(0.0)),
        ("aberration_distance", float(0.25)),
        ("aberration_strength", float(1.0)),
        ("vignette_size", float(0.0)),
    ]);
    let dispersion_graph = build(&dispersion_effect).expect("dispersion graph");
    let dispersion_node = dispersion_graph
        .nodes
        .iter()
        .find(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::PrismBlur { .. }, .. }
            )
        })
        .expect("dispersion node");
    assert_eq!(
        crate::heterogeneous_execution::cpu_node_scratch_frames(dispersion_node)
            .expect("scratch accounting"),
        1
    );
}

#[test]
fn compiled_graph_executes_full_frame_only_and_refuses_partial_region() {
    let width = 19usize;
    let height = 13usize;
    let grade = PrismBlurGrade::default();
    let op = EffectRenderOp::PrismBlur { grade };
    let pixels = test_frame(width, height);
    let effect = fresh_node(&[]);

    // Graph CPU execution equals the direct CPU kernel frame-for-frame.
    let graph_output = run_frame(&effect, &pixels, width as u32, height as u32, tt(0));
    let mut kernel_output = pixels.clone();
    prism_blur_frame_f32(&mut kernel_output, width, height, &grade).expect("kernel");
    assert_close(&graph_output, &kernel_output, 1.0e-6, "graph vs kernel");

    // The direct single-frame dispatcher runs the same kernel for a full frame.
    let mut dispatched = pixels.clone();
    let mut checkpoint = || Ok::<(), Infallible>(());
    let applied = crate::adjustment::apply_render_op_f32_region_controlled(
        &mut dispatched,
        crate::adjustment::EffectRasterRegion::full_frame(width as u32, height as u32),
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut checkpoint,
    )
    .expect("full-frame dispatch");
    assert!(applied);
    assert_close(&dispatched, &kernel_output, 1.0e-6, "dispatcher vs kernel");

    // A partial region is not accepted as a completed full-frame op: the
    // dispatcher mirrors the legacy fallback (`Ok(false)`) and leaves the
    // retained buffer untouched. No dynamic ROI/tiling is claimed.
    let partial =
        crate::adjustment::EffectRasterRegion::new(width as u32, height as u32, 1, 1, 3, 2);
    let mut retained = vec![[0.25_f32, 0.5, 0.75, 1.0]; 6];
    let original = retained.clone();
    let mut checkpoint = || Ok::<(), Infallible>(());
    let applied = crate::adjustment::apply_render_op_f32_region_controlled(
        &mut retained,
        partial,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut checkpoint,
    )
    .expect("partial dispatch is not an error");
    assert!(!applied, "a partial region must not be reported as applied");
    assert_eq!(retained, original);

    // A legacy bag keeps its FullFrame CPU route; a non-full call fails closed
    // for it too (unchanged old behaviour).
    let legacy = EffectRenderOp::ChromaticAberration { amount: 0.25 };
    let mut retained = vec![[0.25_f32, 0.5, 0.75, 1.0]; 6];
    let mut checkpoint = || Ok::<(), Infallible>(());
    let applied = crate::adjustment::apply_render_op_f32_region_controlled(
        &mut retained,
        partial,
        ImageSampling::UNIT_SQUARE,
        &legacy,
        0,
        &mut checkpoint,
    )
    .expect("legacy partial dispatch");
    assert!(!applied);
}

#[test]
fn prepared_gate_freezes_legacy_and_fresh_schemas_and_rejects_tampering() {
    let definition = effect_definition(&EffectType::ChromaticAberration).expect("definition");
    let fresh = fresh_node(&[]);
    let legacy = legacy_node(&[]);
    crate::prepared::validate_effect_schema_in_project(&fresh, &definition, None)
        .expect("fresh validates");
    crate::prepared::validate_effect_schema_in_project(&legacy, &definition, None)
        .expect("legacy validates");

    // Tampered fresh descriptor: an in-range but different default passes value
    // validation, so the bound-definition schema comparison is what fails closed.
    let mut tampered_fresh = serde_json::to_value(&fresh).unwrap();
    tampered_fresh["properties"]["properties"][path("blur_strength")]["descriptor"]["schema"]
        ["default_value"] = serde_json::json!({"Float": 0.25});
    let tampered_fresh: EffectNode = serde_json::from_value(tampered_fresh).unwrap();
    let error =
        crate::prepared::validate_effect_schema_in_project(&tampered_fresh, &definition, None)
            .expect_err("tampered fresh schema must fail");
    invalid(&error, "differs from the bound definition");

    // Partial and mixed bags fail at the schema gate too, with the parameter or
    // dialect reason, never a silent default/legacy fallback.
    let partial = remove(&fresh, "blur_strength");
    let error = crate::prepared::validate_effect_schema_in_project(&partial, &definition, None)
        .expect_err("partial fresh schema must fail");
    invalid(&error, "blur_strength");
    let error = crate::PreparedEffectProgram::prepare(&[partial], &[], WS)
        .expect_err("prepare must reject the partial bag");
    invalid(&error, "blur_strength");
    let extra = with_extra_key(&fresh);
    let error = crate::prepared::validate_effect_schema_in_project(&extra, &definition, None)
        .expect_err("extra-key bag must fail");
    invalid(&error, "prism blur");

    // A tampered position component value fails closed with the component name.
    let bad_position = replace(&fresh, "position", serde_json::json!({"Vec2": [0.5, 1.5]}));
    let error =
        crate::prepared::validate_effect_schema_in_project(&bad_position, &definition, None)
            .expect_err("out-of-range position must fail");
    invalid(&error, "position.y");
    let error = crate::PreparedEffectProgram::prepare(&[bad_position], &[], WS)
        .expect_err("prepare must reject bad position");
    invalid(&error, "position.y");

    // Tampered legacy descriptor must match the frozen contract, not the fresh
    // schema; the frozen one-amount bag still validates.
    let mut tampered_legacy = serde_json::to_value(&legacy).unwrap();
    tampered_legacy["properties"]["properties"][path("amount")]["descriptor"]["schema"]
        ["default_value"] = serde_json::json!({"Float": 1.0});
    let tampered_legacy: EffectNode = serde_json::from_value(tampered_legacy).unwrap();
    let error =
        crate::prepared::validate_effect_schema_in_project(&tampered_legacy, &definition, None)
            .expect_err("tampered legacy schema must fail");
    invalid(&error, "frozen contract");
}

#[test]
fn universe_counts_and_effect_key_round_trip_are_unchanged() {
    // STY-17 adds no EffectType, builtin key, category or option. The registry
    // also holds registered extension types; only non-External builtins count.
    let builtin_count = effect_library_types()
        .into_iter()
        .filter(|effect_type| !matches!(effect_type, EffectType::External(_)))
        .count();
    assert_eq!(
        builtin_count,
        crate::EXPECTED_BUILTIN_COUNT,
        "COL-23 adds the 189th builtin effect; CMT-07 the 190th, COL-01 the 191st"
    );
    assert_eq!(
        EffectType::ChromaticAberration.key(),
        "builtin.chromatic_aberration"
    );
    assert_eq!(
        EffectType::from_key("builtin.chromatic_aberration"),
        EffectType::ChromaticAberration
    );
    assert_eq!(
        EffectType::ChromaticAberration.property_namespace(),
        "chromatic_aberration"
    );
    assert_eq!(
        EffectType::ChromaticAberration.property_path("position"),
        "effect.chromatic_aberration.position"
    );

    // The public parameter list exposes exactly the legacy amount plus six v2
    // keys (7 rows; position is one Vec2 serving x, y and the aggregate alias).
    assert_eq!(crate::PRISM_BLUR_V2_PARAMETER_IDS.len(), 6);
    let fresh = EffectNode::with_defaults(EffectType::ChromaticAberration);
    let names: Vec<&str> = fresh
        .properties
        .iter()
        .map(|(_, property)| {
            property.descriptor.schema.parameter_id.as_str().rsplit('.').next().unwrap()
        })
        .collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(
        sorted,
        [
            "aberration_distance",
            "aberration_strength",
            "amount",
            "blur_strength",
            "position",
            "vignette_sharpness",
            "vignette_size",
        ]
    );
    let definitions: HashMap<&str, _> = names.iter().map(|name| (*name, id(name))).collect();
    assert_eq!(definitions.len(), 7);
}
