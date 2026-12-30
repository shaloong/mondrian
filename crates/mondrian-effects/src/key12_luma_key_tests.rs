//! Schema, compatibility, graph and CPU execution contracts for the KEY-12
//! workbook Luma Key dialect. The exhaustive low-level kernel oracle lives in
//! `luma_key.rs`; these tests pin the public graph and authoring boundary.

use std::collections::HashMap;

use mondrian_core::{
    automation::Keyframe, ColorFrameAlpha, ImageSampling, ParameterUnit, PropertyValue,
    PropertyValueType, TimelineTime, WorkingColorSpace,
};

use crate::{
    apply_compiled_effect_graph_rgba_f32, build_effect_render_graph, compile_clip_effect_graph,
    compiled_effect_graph_supports_rgba_f32, luma_key_level, BoxBlurDirection,
    EffectFloatFrameView, EffectFrameExtent, EffectGraphBuildError, EffectGraphNodeKind,
    EffectNode, EffectNodeExt, EffectProcessingBackend, EffectRenderGraph, EffectRenderOp,
    EffectType, EffectValueFormat, EffectWorkingPrecision, LumaKeyMattePrepared, LumaKeyType,
};

const TEST_WORKING_SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("valid test time")
}

fn property_path(parameter: &str) -> String {
    EffectType::LumaKey.property_path(parameter)
}

fn property_id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::LumaKey
        .parameter_id(parameter)
        .unwrap_or_else(|_| panic!("{parameter} should be a Luma Key parameter"))
}

fn workbook(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::LumaKey);
    for (parameter, value) in parameters {
        effect
            .set_static_value_by_parameter(&property_id(parameter), value.clone())
            .unwrap_or_else(|error| panic!("set {parameter}: {error:?}"));
    }
    effect
}

fn legacy_node() -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::LumaKey);
    effect.properties = crate::effect::legacy_luma_key_properties();
    effect
}

fn remove_parameter(effect: &EffectNode, parameter: &str) -> EffectNode {
    let mut document = serde_json::to_value(effect).expect("serialize Luma Key");
    let bag = document
        .get_mut("properties")
        .and_then(|value| value.get_mut("properties"))
        .and_then(serde_json::Value::as_object_mut)
        .expect("serialized property bag");
    assert!(
        bag.remove(&property_path(parameter)).is_some(),
        "the test node should carry {parameter}"
    );
    serde_json::from_value(document).expect("reopen reduced node")
}

fn replace_static(
    effect: &EffectNode,
    parameter: &str,
    replacement: serde_json::Value,
) -> EffectNode {
    let mut document = serde_json::to_value(effect).expect("serialize Luma Key");
    let bag = document
        .get_mut("properties")
        .and_then(|value| value.get_mut("properties"))
        .and_then(serde_json::Value::as_object_mut)
        .expect("serialized property bag");
    let property = bag
        .get_mut(&property_path(parameter))
        .and_then(serde_json::Value::as_object_mut)
        .unwrap_or_else(|| panic!("{parameter} should be serialized as a property object"));
    assert!(
        property.contains_key("static_value"),
        "{parameter} should have a static value slot"
    );
    property.insert("static_value".to_owned(), replacement);
    serde_json::from_value(document).expect("reopen tampered node")
}

fn graph_ops(graph: &EffectRenderGraph) -> Vec<&EffectRenderOp> {
    graph
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect { op, .. }
            | EffectGraphNodeKind::DomainEffect { op, .. } => Some(op),
            _ => None,
        })
        .collect()
}

fn built_mattes(graph: &EffectRenderGraph) -> Vec<LumaKeyMattePrepared> {
    graph_ops(graph)
        .into_iter()
        .filter_map(|op| match op {
            EffectRenderOp::LumaKeyMatte { prepared } => Some(*prepared),
            _ => None,
        })
        .collect()
}

fn built_graph(effect: &EffectNode) -> EffectRenderGraph {
    build_effect_render_graph(std::slice::from_ref(effect), tt(0), TEST_WORKING_SPACE)
        .expect("valid Luma Key should build")
}

fn signature_at(effect: &EffectNode, time: TimelineTime) -> u64 {
    compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, TEST_WORKING_SPACE)
        .expect("valid Luma Key should compile")
        .signature_hash()
}

fn signature(effect: &EffectNode) -> u64 {
    signature_at(effect, tt(0))
}

fn assert_invalid_author(error: &EffectGraphBuildError, expected: &str) {
    match error {
        EffectGraphBuildError::InvalidAuthorState { reason, .. } => assert!(
            reason.contains(expected),
            "reason should mention {expected:?}, got {reason:?}"
        ),
        other => panic!("expected InvalidAuthorState mentioning {expected:?}, got {other:?}"),
    }
}

fn run_frame(effect: &EffectNode, pixels: &[[f32; 4]], width: u32, height: u32) -> Vec<[f32; 4]> {
    let compiled =
        compile_clip_effect_graph(std::slice::from_ref(effect), &[], tt(0), TEST_WORKING_SPACE)
            .expect("compile workbook Luma Key");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        crate::EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let view = EffectFloatFrameView::new(
        EffectFrameExtent::new(width, height),
        format,
        ImageSampling::UNIT_SQUARE,
        pixels,
    );
    apply_compiled_effect_graph_rgba_f32(view, &compiled, 0)
        .expect("execute workbook Luma Key Float32 graph")
        .pixels()
        .to_vec()
}

fn assert_close(actual: f32, expected: f32, context: &str) {
    assert!(
        (actual - expected).abs() <= 1.0e-6,
        "{context}: expected {expected}, got {actual}"
    );
}

#[test]
fn workbook_schema_has_five_ordered_properties_defaults_ranges_steps_units_and_menu() {
    let effect = EffectNode::with_defaults(EffectType::LumaKey);
    let properties: HashMap<String, _> = effect
        .properties
        .iter()
        .map(|(_, property)| {
            (
                property
                    .descriptor
                    .schema
                    .parameter_id
                    .as_str()
                    .rsplit('.')
                    .next()
                    .expect("parameter name suffix")
                    .to_owned(),
                property.descriptor.clone(),
            )
        })
        .collect();
    let expected_names = [
        "key_type",
        "threshold_levels",
        "tolerance_levels",
        "edge_thin",
        "edge_feather",
    ];
    let mut ordered = effect.properties.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|(_, property)| {
        property.descriptor.ui_metadata.display_order.unwrap_or(u32::MAX)
    });
    let actual_names: Vec<_> = ordered
        .iter()
        .map(|(_, property)| {
            property
                .descriptor
                .schema
                .parameter_id
                .as_str()
                .rsplit('.')
                .next()
                .expect("parameter name suffix")
                .to_owned()
        })
        .collect();
    assert_eq!(actual_names, expected_names);
    assert_eq!(
        properties.len(),
        5,
        "old three controls are not fresh defaults"
    );

    let key_type = &properties["key_type"].schema;
    assert_eq!(key_type.value_type, PropertyValueType::Enum);
    assert_eq!(
        key_type.default_value,
        PropertyValue::Enum("darker".to_owned())
    );
    assert!(!key_type.is_animatable, "menu changes are discrete");
    let options: Vec<_> = key_type
        .enum_options
        .iter()
        .map(|option| {
            (
                option.key.as_str(),
                option.display_name.as_str(),
                option.message_id.as_str(),
            )
        })
        .collect();
    assert_eq!(
        options,
        [
            ("brighter", "更亮", "builtin.luma_key.key_type.brighter"),
            ("darker", "更暗", "builtin.luma_key.key_type.darker"),
            ("similar", "相近", "builtin.luma_key.key_type.similar"),
            (
                "dissimilar",
                "不相似",
                "builtin.luma_key.key_type.dissimilar"
            ),
        ]
    );
    for name in expected_names {
        assert_eq!(
            properties[name].ui_metadata.group_name.as_deref(),
            Some("亮度键"),
            "{name}"
        );
    }
    for (name, min, max, step, unit) in [
        (
            "threshold_levels",
            0.0_f64,
            255.0_f64,
            1.0_f64,
            ParameterUnit::Unitless,
        ),
        (
            "tolerance_levels",
            0.0_f64,
            255.0_f64,
            1.0_f64,
            ParameterUnit::Unitless,
        ),
        (
            "edge_thin",
            -5.0_f64,
            5.0_f64,
            0.1_f64,
            ParameterUnit::Pixels,
        ),
        (
            "edge_feather",
            0.0_f64,
            100.0_f64,
            1.0_f64,
            ParameterUnit::Pixels,
        ),
    ] {
        let schema = &properties[name].schema;
        assert_eq!(schema.value_type, PropertyValueType::Float, "{name}");
        assert_eq!(schema.default_value, PropertyValue::Float(0.0), "{name}");
        assert!(schema.is_animatable, "{name}");
        assert_eq!(schema.unit, unit, "{name}");
        let numeric = schema.numeric.as_ref().expect("bounded numeric contract");
        let contract = numeric.first().expect("single scalar contract");
        assert_eq!(contract.hard_range.min, min, "{name}");
        assert_eq!(contract.hard_range.max, max, "{name}");
        assert_eq!(contract.step, Some(step), "{name}");
    }
}

#[test]
fn default_workbook_keeps_every_pixel_and_emits_a_device_admitted_matte_graph() {
    let effect = workbook(&[]);
    assert_eq!(effect.properties.iter().count(), 5);
    assert_eq!(
        built_mattes(&built_graph(&effect)),
        vec![LumaKeyMattePrepared::default()],
        "the explicit default matte is retained rather than conditionally omitted"
    );
    let graph = built_graph(&effect);
    let matte_ops: Vec<_> = graph_ops(&graph)
        .into_iter()
        .filter(|op| matches!(op, EffectRenderOp::LumaKeyMatte { .. }))
        .collect();
    assert_eq!(matte_ops.len(), 1);
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(matte_ops[0]),
        188
    );
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile default workbook");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    assert!(
        compiled
            .execution_envelope()
            .admit_single_frame_backend(
                EffectProcessingBackend::Gpu,
                EffectWorkingPrecision::Float32,
            )
            .is_ok(),
        "the complete typed matte and Add branch must admit device execution"
    );
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).expect("inline key");
    assert!(matches!(
        pipeline.stages(),
        [crate::EffectGpuStage::Spatial {
            pass: crate::EffectGpuSpatialPass::KeyMatte {
                producer: crate::GpuMatteSelection::LumaKey(_),
                feather: None,
                invert: false,
            },
            ..
        }]
    ));

    let input = [
        [0.0, 0.0, 0.0, 0.5],
        [1.0, 1.0, 1.0, 0.25],
        [0.2, 0.5, 2.0, 1.0],
        [1.0, 0.0, 0.0, 0.0],
    ];
    let output = run_frame(&workbook(&[]), &input, 4, 1);
    for (actual, source) in output.iter().zip(input) {
        assert_eq!(
            actual[3].to_bits(),
            source[3].to_bits(),
            "default keeps coverage"
        );
        if source[3] > 0.0 {
            assert_eq!(actual[..3], source[..3], "mask add preserves original RGB");
        }
    }
}

#[test]
fn four_key_types_match_the_independent_predicates_and_preserve_source_alpha_rgb() {
    let levels = [
        0.0_f32,
        0.3,
        99.0 / 255.0,
        100.0 / 255.0,
        110.0 / 255.0,
        120.0 / 255.0,
        121.0 / 255.0,
        0.7,
        1.0,
    ];
    let pixels: Vec<_> = levels
        .iter()
        .enumerate()
        .map(|(index, value)| [*value, *value, *value, 0.25 + index as f32 * 0.075])
        .collect();
    let names = ["brighter", "darker", "similar", "dissimilar"];
    let types = [
        LumaKeyType::Brighter,
        LumaKeyType::Darker,
        LumaKeyType::Similar,
        LumaKeyType::Dissimilar,
    ];
    for (name, key_type) in names.into_iter().zip(types) {
        let effect = workbook(&[
            ("key_type", PropertyValue::Enum(name.to_owned())),
            ("threshold_levels", PropertyValue::Float(100.0)),
            ("tolerance_levels", PropertyValue::Float(20.0)),
        ]);
        let expected_matte = LumaKeyType::from_key(name)
            .and_then(|parsed| LumaKeyMattePrepared::new(parsed, 100.0, 20.0, 0.0))
            .expect("valid threshold and tolerance");
        assert_eq!(expected_matte.key_type(), key_type);
        assert_eq!(built_mattes(&built_graph(&effect)), vec![expected_matte]);
        let output = run_frame(&effect, &pixels, pixels.len() as u32, 1);
        for (index, (actual, source)) in output.iter().zip(&pixels).enumerate() {
            let level = 255.0 * luma_key_level([source[0], source[1], source[2]]);
            let kept = match name {
                "brighter" => level <= 100.0,
                "darker" => level >= 100.0,
                "similar" => (level - 100.0).abs() > 20.0,
                "dissimilar" => (level - 100.0).abs() <= 20.0,
                _ => unreachable!(),
            };
            let expected_alpha = if kept { source[3] } else { 0.0 };
            assert_close(actual[3], expected_alpha, &format!("{name} pixel {index}"));
            if kept {
                assert_eq!(actual[..3], source[..3], "{name} must keep original RGB");
            }
        }
    }
}

#[test]
fn edge_thin_and_feather_run_on_the_alpha_mask_before_masking_the_source() {
    let white = [0.9, 0.4, 0.2, 1.0];
    let black = [0.0, 0.0, 0.0, 1.0];
    let row = [white, white, white, black, black, black, white, white];

    let plain = workbook(&[
        ("threshold_levels", PropertyValue::Float(100.0)),
        ("edge_thin", PropertyValue::Float(1.0)),
    ]);
    let plain_output = run_frame(&plain, &row, 8, 1);
    let plain_alpha: Vec<_> = plain_output.iter().map(|pixel| pixel[3]).collect();
    for (actual, expected) in plain_alpha.iter().zip([1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0]) {
        assert_close(
            *actual,
            expected,
            "positive thin removes one boundary sample",
        );
    }
    assert_eq!(plain_output[0][..3], white[..3]);
    assert_eq!(plain_output[1][..3], white[..3]);
    let plain_graph = built_graph(&plain);
    assert_eq!(built_mattes(&plain_graph)[0].thin_pixels(), 1.0);
    let plain = workbook(&[
        ("threshold_levels", PropertyValue::Float(100.0)),
        ("edge_thin", PropertyValue::Float(1.0)),
        ("edge_feather", PropertyValue::Float(1.0)),
    ]);
    let graph = built_graph(&plain);
    assert_eq!(built_mattes(&graph)[0].thin_pixels(), 1.0);
    assert!(
        graph.nodes.iter().any(|node| matches!(
            &node.kind,
            EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::BoxBlur {
                    iterations: 3,
                    direction: BoxBlurDirection::HorizontalAndVertical,
                    repeat_edge_pixels: true,
                    radius,
                    ..
                },
                ..
            } if *radius > 0.0
        )),
        "edge_feather must lower through the existing AlphaMask MatteFeather box kernel"
    );
    let feathered = run_frame(&plain, &row, 8, 1);
    let feathered_alpha: Vec<_> = feathered.iter().map(|pixel| pixel[3]).collect();
    assert!(
        feathered_alpha
            .iter()
            .zip(plain_alpha.iter())
            .any(|(left, right)| (left - right).abs() > 1.0e-4),
        "nonzero feather must change the mask boundary"
    );
    assert!(feathered_alpha.iter().all(|alpha| (0.0..=1.0).contains(alpha)));
    assert_eq!(
        feathered[0][..3],
        white[..3],
        "feather never makes RGB grayscale"
    );

    // A uniform retained frame has no opposite sample; positive thin cannot
    // invent a border and feather of a constant matte remains constant.
    let uniform: Vec<_> = (0..32).map(|index| [index as f32 / 255.0, 0.4, 0.8, 0.25]).collect();
    let node = workbook(&[
        ("threshold_levels", PropertyValue::Float(0.0)),
        ("edge_thin", PropertyValue::Float(5.0)),
        ("edge_feather", PropertyValue::Float(9.0)),
    ]);
    for (actual, source) in run_frame(&node, &uniform, 32, 1).iter().zip(&uniform) {
        assert_close(
            actual[3],
            source[3],
            "uniform retained matte under thin+feather",
        );
        assert_eq!(actual[..3], source[..3]);
    }
}

#[test]
fn workbook_dialect_rejects_incomplete_mixed_unknown_and_out_of_range_bags() {
    let base = workbook(&[]);
    for parameter in ["key_type", "threshold_levels", "edge_feather"] {
        let error = build_effect_render_graph(
            &[remove_parameter(&base, parameter)],
            tt(0),
            TEST_WORKING_SPACE,
        )
        .expect_err("incomplete workbook bag must fail");
        assert_invalid_author(
            &error,
            "key_type, threshold_levels, tolerance_levels, edge_thin and edge_feather",
        );
    }

    let mut mixed = workbook(&[]);
    for (_, property) in crate::effect::legacy_luma_key_properties().iter() {
        mixed.properties.upsert(property.clone());
    }
    let error = build_effect_render_graph(&[mixed], tt(0), TEST_WORKING_SPACE)
        .expect_err("mixed workbook and legacy bag must fail");
    assert_invalid_author(&error, "must not be mixed with legacy");

    let cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "key_type",
            serde_json::json!({"Enum": "unknown"}),
            "key_type",
        ),
        ("key_type", serde_json::json!({"Float": 1.0}), "key_type"),
        (
            "threshold_levels",
            serde_json::json!({"Float": 256.0}),
            "threshold_levels",
        ),
        (
            "threshold_levels",
            serde_json::json!({"Float": -0.1}),
            "threshold_levels",
        ),
        (
            "threshold_levels",
            serde_json::json!({"Bool": true}),
            "threshold_levels",
        ),
        (
            "tolerance_levels",
            serde_json::json!({"Float": 255.1}),
            "tolerance_levels",
        ),
        ("edge_thin", serde_json::json!({"Float": 5.1}), "edge_thin"),
        ("edge_thin", serde_json::json!({"Float": -5.1}), "edge_thin"),
        (
            "edge_feather",
            serde_json::json!({"Float": 100.1}),
            "edge_feather",
        ),
        (
            "edge_feather",
            serde_json::json!({"Float": -1.0}),
            "edge_feather",
        ),
    ];
    for (parameter, replacement, expected) in cases {
        let tampered = replace_static(&base, parameter, replacement);
        let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
            .expect_err("malformed workbook control must fail");
        let reason = match &error {
            EffectGraphBuildError::InvalidAuthorState { reason, .. } => reason.clone(),
            other => panic!("expected InvalidAuthorState, got {other:?}"),
        };
        assert!(
            reason.contains(expected),
            "reason {reason:?} should identify {expected}"
        );
    }

    for (parameter, value, expected) in [
        ("threshold_levels", 255.0, 255.0),
        ("tolerance_levels", 255.0, 255.0),
        ("edge_thin", -5.0, -5.0),
        ("edge_thin", 5.0, 5.0),
    ] {
        let effect = workbook(&[(parameter, PropertyValue::Float(value))]);
        let matte = built_mattes(&built_graph(&effect))[0];
        let actual = match parameter {
            "threshold_levels" => matte.threshold_level(),
            "tolerance_levels" => matte.tolerance_level(),
            _ => matte.thin_pixels(),
        };
        assert_eq!(actual, expected, "inclusive endpoint {parameter}={value}");
    }
    let feather = workbook(&[("edge_feather", PropertyValue::Float(100.0))]);
    assert!(!built_graph(&feather).nodes.is_empty());
}

#[test]
fn luma_key_branch_requires_the_same_source_and_add_operation() {
    for (same_source, mask_op) in [
        (true, crate::MaskOp::Add),
        (false, crate::MaskOp::Add),
        (true, crate::MaskOp::Difference),
    ] {
        let mut builder = crate::EffectGraphBuilderState::new();
        let original = builder.current_output();
        let source = builder.append_unary(EffectRenderOp::Invert {
            channels: crate::InvertChannels::Rgb,
            blend_with_original: 0.25,
        });
        let prepared = LumaKeyMattePrepared::new(LumaKeyType::Darker, 127., 0., -4.625).unwrap();
        builder.append_unary_in_domain(
            EffectRenderOp::LumaKeyMatte { prepared },
            crate::EffectColorDomainContract {
                input: crate::EffectColorDomain::SceneLinearRgb,
                output: crate::EffectColorDomain::AlphaMask,
            },
        );
        let matte = builder.append_matte_feather(100.).unwrap();
        let mask = builder.add_mask(
            if same_source { source } else { original },
            matte,
            false,
            mask_op,
        );
        builder.set_current_output(mask);
        let graph = crate::compile_reference_render_graph(builder.finish()).unwrap();
        let result = crate::lower_effect_graph_to_gpu_pipeline(&graph);
        if !same_source || mask_op != crate::MaskOp::Add {
            assert!(matches!(
                result,
                Err(crate::EffectGpuPlanBlocker::UnsupportedTopology {
                    kind: "key_matte_branch",
                    ..
                })
            ));
            continue;
        }
        let pipeline = result.unwrap();
        let [crate::EffectGpuStage::PointOps { .. }, crate::EffectGpuStage::Spatial { pass, node_id }] =
            pipeline.stages()
        else {
            panic!("one closed selection, feather and mask branch")
        };
        assert_eq!(*node_id, mask);
        let crate::EffectGpuSpatialPass::KeyMatte { feather: Some(kernel), .. } = pass else {
            panic!("expected feathered selection")
        };
        let halo = prepared.required_input_halo_pixels() + 3 * kernel.box_radius().ceil() as u32;
        assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (halo, halo));
        let op = EffectRenderOp::LumaKeyMatte { prepared };
        assert_eq!(
            crate::adjustment::render_op_tile_scratch_bytes(&op, 4096, 2160),
            4096 * 2160 / 8
        );
        assert_eq!(
            crate::adjustment::render_op_tile_scratch_bytes(&op, 3, 3),
            2
        );
    }
}

#[test]
fn legacy_luma_key_bags_remain_legacy_and_never_gain_the_workbook_dialect() {
    let legacy = legacy_node();
    assert_eq!(legacy.properties.iter().count(), 3);
    let graph = built_graph(&legacy);
    assert!(built_mattes(&graph).is_empty());
    assert!(graph_ops(&graph)
        .iter()
        .any(|op| matches!(op, EffectRenderOp::Qualifier { .. })));

    let compiled = compile_clip_effect_graph(
        std::slice::from_ref(&legacy),
        &[],
        tt(0),
        TEST_WORKING_SPACE,
    )
    .expect("legacy Luma Key compiles");
    assert!(
        compiled
            .execution_envelope()
            .admit_single_frame_backend(
                EffectProcessingBackend::Gpu,
                EffectWorkingPrecision::Float32
            )
            .is_ok(),
        "legacy Luma Key keeps its GPU-admitted qualifier lane"
    );
    let document = serde_json::to_vec(&legacy).expect("serialize legacy node");
    let reopened: EffectNode = serde_json::from_slice(&document).expect("reopen legacy node");
    assert_eq!(reopened.properties.iter().count(), 3);
    assert!(built_mattes(&built_graph(&reopened)).is_empty());

    // A tab with key_type but none of the other new fields is a malformed
    // workbook, not a reason to fall back to the old threshold kernel.
    let partial = remove_parameter(&workbook(&[]), "edge_thin");
    assert_invalid_author(
        &build_effect_render_graph(&[partial], tt(0), TEST_WORKING_SPACE)
            .expect_err("partial workbook must not fall back"),
        "exactly key_type, threshold_levels, tolerance_levels, edge_thin and edge_feather",
    );
}

#[test]
fn prepared_schema_validation_accepts_the_workbook_and_frozen_legacy_contracts() {
    let definition = crate::effect_definition(&EffectType::LumaKey).expect("Luma Key definition");
    crate::prepared::validate_effect_schema_in_project(&workbook(&[]), &definition, None)
        .expect("fresh workbook schema must validate");
    crate::prepared::validate_effect_schema_in_project(&legacy_node(), &definition, None)
        .expect("frozen legacy schema must stay loadable");

    let missing = remove_parameter(&workbook(&[]), "edge_feather");
    let error = crate::prepared::validate_effect_schema_in_project(&missing, &definition, None)
        .expect_err("partial workbook schema must fail prepared validation");
    assert_invalid_author(
        &error,
        "exactly key_type, threshold_levels, tolerance_levels, edge_thin and edge_feather",
    );
    let mut mixed = workbook(&[]);
    for (_, property) in crate::effect::legacy_luma_key_properties().iter() {
        mixed.properties.upsert(property.clone());
    }
    let error = crate::prepared::validate_effect_schema_in_project(&mixed, &definition, None)
        .expect_err("mixed schema must fail prepared validation");
    assert_invalid_author(&error, "must not be mixed with legacy");
}

#[test]
fn hash_identity_tracks_type_threshold_tolerance_thin_feather_and_exact_time() {
    let base = workbook(&[]);
    let base_signature = signature(&base);
    let mut changed = Vec::new();
    for effect in [
        workbook(&[("key_type", PropertyValue::Enum("brighter".to_owned()))]),
        workbook(&[("threshold_levels", PropertyValue::Float(1.0))]),
        workbook(&[("tolerance_levels", PropertyValue::Float(1.0))]),
        workbook(&[("edge_thin", PropertyValue::Float(0.1))]),
        workbook(&[("edge_feather", PropertyValue::Float(1.0))]),
    ] {
        let value = signature(&effect);
        assert_ne!(value, base_signature);
        changed.push(value);
    }
    changed.sort_unstable();
    changed.dedup();
    assert_eq!(
        changed.len(),
        5,
        "each semantic control has an independent hash"
    );
    // Tolerance is visually inert for directional types but remains part of
    // authored identity, so a stale cache can never bypass validation/change.
    let tolerance_only = workbook(&[
        ("key_type", PropertyValue::Enum("brighter".to_owned())),
        ("tolerance_levels", PropertyValue::Float(7.0)),
    ]);
    let directional = workbook(&[("key_type", PropertyValue::Enum("brighter".to_owned()))]);
    assert_ne!(signature(&tolerance_only), signature(&directional));

    let mut animated = workbook(&[]);
    let path = property_path("threshold_levels");
    animated
        .properties
        .set_keyframe(&path, Keyframe::linear(tt(0), PropertyValue::Float(0.0)))
        .expect("zero threshold keyframe");
    animated
        .properties
        .set_keyframe(&path, Keyframe::linear(tt(10), PropertyValue::Float(255.0)))
        .expect("full threshold keyframe");
    assert_eq!(
        built_mattes(&built_graph(&animated))[0].threshold_level(),
        0.0
    );
    let middle_graph = build_effect_render_graph(&[animated.clone()], tt(5), TEST_WORKING_SPACE)
        .expect("animated middle graph");
    assert_eq!(built_mattes(&middle_graph)[0].threshold_level(), 127.5);
    let end_graph = build_effect_render_graph(&[animated.clone()], tt(10), TEST_WORKING_SPACE)
        .expect("animated end graph");
    assert_eq!(built_mattes(&end_graph)[0].threshold_level(), 255.0);
    let start_signature = signature(&animated);
    let end_signature = signature_at(&animated, tt(10));
    assert_ne!(start_signature, end_signature);
    let middle_signature = signature_at(&animated, tt(5));
    assert_ne!(middle_signature, start_signature);
    assert_ne!(middle_signature, end_signature);

    let bright = workbook(&[("key_type", PropertyValue::Enum("brighter".to_owned()))]);
    let dark = workbook(&[("key_type", PropertyValue::Enum("darker".to_owned()))]);
    assert_ne!(signature(&bright), signature(&dark));
}

#[test]
fn alpha_zero_hidden_rgb_never_seeds_a_zero_thin_matte_or_gets_reactivated() {
    let pixels = [
        [1.0, 1.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 0.0],
        [1.0, 1.0, 1.0, 0.5],
        [0.0, 0.0, 0.0, 0.25],
    ];
    let effect = workbook(&[("threshold_levels", PropertyValue::Float(128.0))]);
    let output = run_frame(&effect, &pixels, 4, 1);
    assert_eq!(output[0][3], 0.0);
    assert_eq!(output[1][3], 0.0);
    assert_close(output[2][3], 0.5, "retained alpha is multiplied once");
    assert_eq!(output[3][3], 0.0);
    assert_eq!(output[2][..3], pixels[2][..3]);

    // With thin=0 there is no geometry to leak a hidden white zero-alpha pixel;
    // alpha>0 neighbors remain unchanged by that hidden sample.
    let no_thin = workbook(&[("threshold_levels", PropertyValue::Float(128.0))]);
    let plain = run_frame(&no_thin, &pixels, 4, 1);
    assert_eq!(plain[0][3], 0.0);
}
