//! Six-control Chroma Key schema, graph execution and color-selection parity.

use std::collections::HashMap;

use mondrian_core::{
    automation::Keyframe, Color, ColorFrameAlpha, ImageSampling, ParameterUnit, PropertyValue,
    PropertyValueType, TimelineTime, WorkingColorSpace,
};

use crate::{
    apply_compiled_effect_graph_rgba_f32, build_effect_render_graph, compile_clip_effect_graph,
    compiled_effect_graph_supports_rgba_f32, BoxBlurDirection, EffectFloatFrameView,
    EffectFrameExtent, EffectGraphBuildError, EffectGraphNodeKind, EffectNode, EffectNodeExt,
    EffectProcessingBackend, EffectRenderGraph, EffectRenderOp, EffectType, EffectValueFormat,
    EffectWorkingPrecision, PreparedChromaKeyWorkbook,
};

const TEST_WORKING_SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("valid test time")
}

fn property_path(parameter: &str) -> String {
    EffectType::ChromaKey.property_path(parameter)
}

fn property_id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::ChromaKey
        .parameter_id(parameter)
        .unwrap_or_else(|_| panic!("{parameter} should be a Chroma Key parameter"))
}

fn workbook(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::ChromaKey);
    for (parameter, value) in parameters {
        effect
            .set_static_value_by_parameter(&property_id(parameter), value.clone())
            .unwrap_or_else(|error| panic!("set {parameter}: {error:?}"));
    }
    effect
}

fn four_control_node() -> EffectNode {
    let mut effect = workbook(&[]);
    for key in ["threshold", "cutoff", "smoothing"] {
        effect.properties.remove_property(&property_path(key)).unwrap();
    }
    effect.properties.define(
        mondrian_core::automation::PropertyDescriptor::new(
            property_path("invert"),
            "Invert",
            PropertyValue::Bool(false),
        )
        .with_parameter_id(property_id("invert")),
    );
    effect
}

fn color_selection(invert: bool) -> std::sync::Arc<crate::CompiledEffectGraph> {
    let mut graph = crate::EffectGraphBuilderState::new();
    let source = graph.current_output();
    let matte = graph.append_unary_in_domain(
        EffectRenderOp::ChromaKey {
            keyer: crate::PreparedChromaKey::new(Color::from_hex(0x00ff00), 0.2, 0.1).unwrap(),
        },
        crate::EffectColorDomainContract {
            input: crate::EffectColorDomain::SceneLinearRgb,
            output: crate::EffectColorDomain::AlphaMask,
        },
    );
    let output = graph.add_mask(source, matte, invert, crate::MaskOp::Add);
    graph.set_current_output(output);
    crate::compile_reference_render_graph(graph.finish()).unwrap()
}

fn remove_parameter(effect: &EffectNode, parameter: &str) -> EffectNode {
    let mut document = serde_json::to_value(effect).expect("serialize Chroma Key");
    let bag = document
        .get_mut("properties")
        .and_then(|value| value.get_mut("properties"))
        .and_then(serde_json::Value::as_object_mut)
        .expect("serialized property bag");
    assert!(
        bag.remove(&property_path(parameter)).is_some(),
        "test node should carry {parameter}"
    );
    serde_json::from_value(document).expect("reopen reduced Chroma Key")
}

fn replace_static(
    effect: &EffectNode,
    parameter: &str,
    replacement: serde_json::Value,
) -> EffectNode {
    let mut document = serde_json::to_value(effect).expect("serialize Chroma Key");
    let bag = document
        .get_mut("properties")
        .and_then(|value| value.get_mut("properties"))
        .and_then(serde_json::Value::as_object_mut)
        .expect("serialized property bag");
    let property = bag
        .get_mut(&property_path(parameter))
        .and_then(serde_json::Value::as_object_mut)
        .unwrap_or_else(|| panic!("{parameter} serialized as a property object"));
    assert!(
        property.contains_key("static_value"),
        "{parameter} should have a static value slot"
    );
    property.insert("static_value".to_owned(), replacement);
    serde_json::from_value(document).expect("reopen tampered Chroma Key")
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

fn workbook_keyers(graph: &EffectRenderGraph) -> Vec<PreparedChromaKeyWorkbook> {
    graph_ops(graph)
        .into_iter()
        .filter_map(|op| match op {
            EffectRenderOp::ChromaKeyWorkbook { keyer } => Some(*keyer),
            _ => None,
        })
        .collect()
}

fn built_graph(effect: &EffectNode) -> EffectRenderGraph {
    build_effect_render_graph(std::slice::from_ref(effect), tt(0), TEST_WORKING_SPACE)
        .expect("valid Chroma Key should build")
}

fn signature_at(effect: &EffectNode, time: TimelineTime) -> u64 {
    compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, TEST_WORKING_SPACE)
        .expect("valid Chroma Key should compile")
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

fn run_frame_at(
    effect: &EffectNode,
    time: TimelineTime,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
) -> Vec<[f32; 4]> {
    let compiled =
        compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, TEST_WORKING_SPACE)
            .expect("compile workbook Chroma Key");
    run_compiled(&compiled, pixels, width, height)
}
fn run_compiled(
    compiled: &crate::CompiledEffectGraph,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
) -> Vec<[f32; 4]> {
    assert!(compiled_effect_graph_supports_rgba_f32(compiled));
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
    apply_compiled_effect_graph_rgba_f32(view, compiled, 0)
        .expect("execute workbook Chroma Key Float32 graph")
        .pixels()
        .to_vec()
}

fn run_frame(effect: &EffectNode, pixels: &[[f32; 4]], width: u32, height: u32) -> Vec<[f32; 4]> {
    run_frame_at(effect, tt(0), pixels, width, height)
}

fn assert_close(actual: f32, expected: f32, context: &str) {
    assert!(
        (actual - expected).abs() <= 1.0e-6,
        "{context}: expected {expected}, got {actual}"
    );
}

#[test]
fn workbook_schema_has_six_ordered_properties_defaults_ranges_units_and_menu() {
    let effect = EffectNode::with_defaults(EffectType::ChromaKey);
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
        "key_color",
        "similarity",
        "blend",
        "threshold",
        "cutoff",
        "smoothing",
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
    assert_eq!(properties.len(), 6, "fresh Chroma Key has no legacy invert");

    let color = &properties["key_color"].schema;
    assert_eq!(color.value_type, PropertyValueType::Color);
    assert_eq!(
        color.default_value,
        PropertyValue::Color(Color::from_hex(0x00FF00))
    );
    assert!(color.is_animatable);
    for (name, default, min, max, step) in [
        ("similarity", 0.2_f32, 0.0_f64, 1.0_f64, 0.01_f64),
        ("blend", 0.1_f32, 0.0_f64, 1.0_f64, 0.01_f64),
        ("threshold", 0.0_f32, 0.0_f64, 255.0_f64, 1.0_f64),
        ("cutoff", 0.0_f32, 0.0_f64, 255.0_f64, 1.0_f64),
    ] {
        let schema = &properties[name].schema;
        assert_eq!(schema.value_type, PropertyValueType::Float, "{name}");
        assert_eq!(
            schema.default_value,
            PropertyValue::Float(default),
            "{name}"
        );
        assert!(schema.is_animatable, "{name}");
        assert_eq!(schema.unit, ParameterUnit::Unitless, "{name}");
        let numeric = schema.numeric.as_ref().expect("bounded numeric contract");
        let contract = numeric.first().expect("single scalar contract");
        assert_eq!(contract.hard_range.min, min, "{name}");
        assert_eq!(contract.hard_range.max, max, "{name}");
        assert_eq!(contract.step, Some(step), "{name}");
    }
    let smoothing = &properties["smoothing"].schema;
    assert_eq!(smoothing.value_type, PropertyValueType::Enum);
    assert_eq!(
        smoothing.default_value,
        PropertyValue::Enum("none".to_owned())
    );
    assert!(!smoothing.is_animatable, "smoothing menu is discrete");
    let options: Vec<_> = smoothing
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
            ("none", "无", "builtin.chroma_key.smoothing.none"),
            ("low", "弱", "builtin.chroma_key.smoothing.low"),
            ("high", "强", "builtin.chroma_key.smoothing.high"),
        ]
    );
    for name in expected_names {
        assert_eq!(
            properties[name].ui_metadata.group_name.as_deref(),
            Some("抠像"),
            "{name}"
        );
    }
}

#[test]
fn default_key_matches_direct_color_selection_and_admits_gpu() {
    let effect = workbook(&[]);
    let graph = built_graph(&effect);
    assert_eq!(workbook_keyers(&graph).len(), 1);
    assert!(workbook_keyers(&graph)[0].smoothing().key() == "none");
    assert!(!graph_ops(&graph)
        .iter()
        .any(|op| matches!(op, EffectRenderOp::ChromaKey { .. })));
    assert_eq!(
        crate::heterogeneous_execution::effect_operation_shape_tag(
            graph_ops(&graph)
                .into_iter()
                .find(|op| matches!(op, EffectRenderOp::ChromaKeyWorkbook { .. }))
                .expect("workbook op")
        ),
        189
    );
    let compiled = compile_clip_effect_graph(
        std::slice::from_ref(&effect),
        &[],
        tt(0),
        TEST_WORKING_SPACE,
    )
    .expect("compile default workbook");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32,
        )
        .expect("compiled chroma key supports GPU f32");

    let input = [
        [0.0, 1.0, 0.0, 1.0],
        [0.0, 0.8, 0.2, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.1, 0.2, 0.3, 0.25],
        [0.0, 2.0, 0.0, 0.5],
        [0.0, 1.0, 0.0, 0.0],
        [0.4, 0.6, 0.2, 0.75],
    ];
    let actual = run_frame(&effect, &input, input.len() as u32, 1);
    let direct = color_selection(true);
    let expected = run_compiled(&direct, &input, input.len() as u32, 1);
    assert_eq!(actual, expected);
    assert_eq!(actual[0][3], 0.0, "default green is fully keyed");
    assert_eq!(actual[2][3], 1.0, "red stays opaque");

    assert!(graph_ops(direct.graph())
        .iter()
        .any(|op| matches!(op, EffectRenderOp::ChromaKey { .. })));
    assert!(workbook_keyers(direct.graph()).is_empty());
}

#[test]
fn chroma_key_graph_lowers_only_complete_selection_mask_pairs() {
    use crate::{EffectGpuSpatialPass, EffectGpuStage, GpuMatteSelection};
    for (mode, direct, invert, halo) in [
        ("none", false, true, 0),
        ("low", false, true, 3),
        ("high", false, true, 3),
        ("none", true, true, 0),
        ("none", true, false, 0),
    ] {
        let compiled = if direct {
            color_selection(invert)
        } else {
            let effect = workbook(&[("smoothing", PropertyValue::Enum(mode.into()))]);
            compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE).unwrap()
        };
        let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
        let [EffectGpuStage::Spatial { pass, node_id }] = pipeline.stages() else {
            panic!("a closed key must consume its own mask")
        };
        let EffectGpuSpatialPass::KeyMatte { producer, feather, invert: actual } = pass else {
            panic!("expected key selection")
        };
        assert_eq!(*actual, invert);
        assert_eq!(matches!(producer, GpuMatteSelection::ChromaKey(_)), direct);
        assert_eq!(producer.gpu_controls_size(), 48);
        assert_eq!(producer.gpu_pass_count(), 1);
        assert_eq!(feather.is_some(), halo > 0);
        assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (halo, halo));
        assert_eq!(Some(*node_id), compiled.graph().output);
        assert_eq!(*node_id, pipeline.output_value());
        assert_eq!(
            pipeline.graph_fingerprint(),
            compiled.semantic_fingerprint()
        );
        assert!(matches!(
            compiled.graph().node(pipeline.source_value()).map(|n| &n.kind),
            Some(EffectGraphNodeKind::Source)
        ));
    }

    let op = EffectRenderOp::ChromaKeyWorkbook {
        keyer: workbook_keyers(&built_graph(&workbook(&[])))[0],
    };
    assert!(
        GpuMatteSelection::for_graph_op(&op, crate::EffectColorDomainContract::SCENE_LINEAR)
            .is_none()
    );
    let mut graph = crate::EffectGraphBuilderState::new();
    let source = graph.current_output();
    let mask = graph.append_unary_in_domain(
        op,
        crate::EffectColorDomainContract {
            input: crate::EffectColorDomain::SceneLinearRgb,
            output: crate::EffectColorDomain::AlphaMask,
        },
    );
    let output = graph.add_mask(source, mask, true, crate::MaskOp::Difference);
    graph.set_current_output(output);
    let graph = crate::compile_reference_render_graph(graph.finish()).unwrap();
    assert!(matches!(
        crate::lower_effect_graph_to_gpu_pipeline(&graph),
        Err(crate::EffectGpuPlanBlocker::UnsupportedTopology { .. })
    ));
}

#[test]
fn threshold_cutoff_and_smoothing_change_pixels_only_through_the_workbook_op() {
    let absorbed = [0.0, 1.0, 0.0, 0.5];
    let partial = [0.0, 0.8, 0.2, 0.5];
    let light = [1.0, 0.0, 0.0, 0.5];
    let input = [absorbed, partial, light];

    let default = workbook(&[]);
    let default_keyer = workbook_keyers(&built_graph(&default))[0];
    for (actual, source) in run_frame(&default, &input, 3, 1).iter().zip(input) {
        let expected = source[3] * (1.0 - default_keyer.selection(source));
        assert_close(actual[3], expected, "default workbook alpha");
    }

    let lifted = workbook(&[("threshold", PropertyValue::Float(127.5))]);
    let lifted_keyer = workbook_keyers(&built_graph(&lifted))[0];
    let lifted_pixels = run_frame(&lifted, &input, 3, 1);
    assert_close(
        lifted_pixels[0][3],
        0.25,
        "threshold lifts key shadow to 50%",
    );
    assert_close(
        lifted_pixels[1][3],
        input[1][3] * (1.0 - lifted_keyer.selection(input[1])),
        "threshold shape for partial pixel",
    );
    assert_close(lifted_pixels[2][3], 0.5, "unmatched pixel stays opaque");

    let full_threshold = workbook(&[("threshold", PropertyValue::Float(255.0))]);
    let full_pixels = run_frame(&full_threshold, &input, 3, 1);
    for (actual, source) in full_pixels.iter().zip(input) {
        assert_eq!(actual[3], source[3], "full threshold lifts all shadows");
        assert_eq!(actual[..3], source[..3], "RGB stays intact");
    }

    let all_cut = workbook(&[("cutoff", PropertyValue::Float(255.0))]);
    for actual in run_frame(&all_cut, &input, 3, 1) {
        assert_eq!(actual[3], 0.0, "cutoff 255 makes all pixels transparent");
    }

    let low = workbook(&[("smoothing", PropertyValue::Enum("low".to_owned()))]);
    let high = workbook(&[("smoothing", PropertyValue::Enum("high".to_owned()))]);
    for (effect, expected_radius) in [(&low, 1.0), (&high, 2.0)] {
        let graph = built_graph(effect);
        assert_eq!(
            workbook_keyers(&graph)[0].smoothing_feather_radius(),
            expected_radius
        );
        assert!(graph.nodes.iter().any(|node| matches!(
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
        )));
    }
    assert!(!built_graph(&default).nodes.iter().any(|node| matches!(
        &node.kind,
        EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::BoxBlur { .. }, .. }
    )));

    let row = [
        [1.0, 0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
    ];
    let sharp = run_frame(&default, &row, 5, 1);
    let soft = run_frame(&low, &row, 5, 1);
    assert_eq!(sharp[2][3], 0.0);
    assert_eq!(sharp[1][3], 1.0);
    assert!(soft[2][3] > 0.0, "anti-alias raises keyed center alpha");
    assert!(
        soft[1][3] < 1.0,
        "anti-alias spreads transparency to neighbor"
    );
    assert_eq!(
        soft[1][..3],
        row[1][..3],
        "smoothing preserves original RGB"
    );
    assert_eq!(soft[2][..3], row[2][..3]);
}

#[test]
fn chroma_key_rejects_incomplete_mixed_bad_types_unknown_smoothing_and_out_of_range() {
    let base = workbook(&[]);
    for parameter in [
        "key_color",
        "similarity",
        "blend",
        "threshold",
        "cutoff",
        "smoothing",
    ] {
        let error = build_effect_render_graph(
            &[remove_parameter(&base, parameter)],
            tt(0),
            TEST_WORKING_SPACE,
        )
        .expect_err("incomplete workbook bag must fail");
        assert_invalid_author(&error, parameter);
    }
    let mut mixed = workbook(&[]);
    for (_, property) in four_control_node().properties.iter() {
        if property.descriptor.parameter_id().as_str().ends_with(".invert") {
            mixed.properties.upsert(property.clone());
        }
    }
    assert_invalid_author(
        &build_effect_render_graph(&[mixed], tt(0), TEST_WORKING_SPACE)
            .expect_err("legacy invert cannot mix into workbook"),
        ".invert",
    );

    let cases: Vec<(&str, serde_json::Value, &str)> = vec![
        ("key_color", serde_json::json!({"Float": 1.0}), "key_color"),
        (
            "similarity",
            serde_json::json!({"Float": 1.1}),
            "similarity",
        ),
        (
            "similarity",
            serde_json::json!({"Bool": true}),
            "similarity",
        ),
        ("blend", serde_json::json!({"Float": -0.1}), "blend"),
        (
            "threshold",
            serde_json::json!({"Float": 256.0}),
            "threshold",
        ),
        ("threshold", serde_json::json!({"Float": -1.0}), "threshold"),
        ("threshold", serde_json::json!({"Bool": true}), "threshold"),
        ("cutoff", serde_json::json!({"Float": 255.1}), "cutoff"),
        ("cutoff", serde_json::json!({"Float": -0.1}), "cutoff"),
        (
            "smoothing",
            serde_json::json!({"Enum": "medium"}),
            "smoothing",
        ),
        ("smoothing", serde_json::json!({"Float": 1.0}), "smoothing"),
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
            reason.to_ascii_lowercase().contains(expected),
            "reason {reason:?} should identify {expected}"
        );
    }

    for (parameter, value) in [
        ("similarity", 0.0),
        ("similarity", 1.0),
        ("blend", 0.0),
        ("blend", 1.0),
        ("threshold", 0.0),
        ("threshold", 255.0),
        ("cutoff", 0.0),
        ("cutoff", 255.0),
    ] {
        let effect = workbook(&[(parameter, PropertyValue::Float(value))]);
        assert!(
            !workbook_keyers(&built_graph(&effect)).is_empty(),
            "{parameter}={value}"
        );
    }
    for smoothing in ["none", "low", "high"] {
        let effect = workbook(&[("smoothing", PropertyValue::Enum(smoothing.to_owned()))]);
        assert_eq!(
            workbook_keyers(&built_graph(&effect))[0].smoothing().key(),
            smoothing
        );
    }
}

#[test]
fn chroma_key_requires_the_full_schema_on_project_load_and_render() {
    let node = four_control_node();
    assert_eq!(node.properties.iter().count(), 4);
    let document = serde_json::to_vec(&node).unwrap();
    let reopened: EffectNode = serde_json::from_slice(&document).unwrap();
    let definition = crate::effect_definition(&EffectType::ChromaKey).unwrap();
    let error = crate::prepared::validate_effect_schema_in_project(&reopened, &definition, None)
        .unwrap_err();
    for key in ["threshold", "cutoff", "smoothing", "invert"] {
        assert_invalid_author(&error, key);
    }
    assert_invalid_author(
        &build_effect_render_graph(&[reopened], tt(0), TEST_WORKING_SPACE).unwrap_err(),
        "invert",
    );
    crate::prepared::validate_effect_schema_in_project(&workbook(&[]), &definition, None)
        .expect("fresh workbook schema validates");
    let missing = remove_parameter(&workbook(&[]), "smoothing");
    let error = crate::prepared::validate_effect_schema_in_project(&missing, &definition, None)
        .expect_err("partial workbook schema must fail prepared validation");
    assert_invalid_author(&error, "smoothing");
}

#[test]
fn hash_identity_tracks_all_six_controls_and_animated_threshold_at_exact_time() {
    let base = workbook(&[]);
    let base_signature = signature(&base);
    let variants = [
        workbook(&[("key_color", PropertyValue::Color(Color::from_hex(0x0000FF)))]),
        workbook(&[("similarity", PropertyValue::Float(0.21))]),
        workbook(&[("blend", PropertyValue::Float(0.11))]),
        workbook(&[("threshold", PropertyValue::Float(1.0))]),
        workbook(&[("cutoff", PropertyValue::Float(1.0))]),
        workbook(&[("smoothing", PropertyValue::Enum("low".to_owned()))]),
        workbook(&[("smoothing", PropertyValue::Enum("high".to_owned()))]),
    ];
    let mut changed = Vec::new();
    for effect in variants {
        let value = signature(&effect);
        assert_ne!(value, base_signature);
        changed.push(value);
    }
    changed.sort_unstable();
    changed.dedup();
    assert_eq!(
        changed.len(),
        7,
        "every control has independent hash identity"
    );

    let mut animated = workbook(&[]);
    let path = property_path("threshold");
    animated
        .properties
        .set_keyframe(&path, Keyframe::linear(tt(0), PropertyValue::Float(0.0)))
        .expect("zero threshold keyframe");
    animated
        .properties
        .set_keyframe(&path, Keyframe::linear(tt(10), PropertyValue::Float(255.0)))
        .expect("full threshold keyframe");
    let input = [[0.0, 1.0, 0.0, 0.5]];
    let start = run_frame_at(&animated, tt(0), &input, 1, 1);
    let middle = run_frame_at(&animated, tt(5), &input, 1, 1);
    let end = run_frame_at(&animated, tt(10), &input, 1, 1);
    assert_eq!(start[0][3], 0.0, "threshold 0 removes green");
    assert_close(
        middle[0][3],
        0.25,
        "threshold 127.5 keeps half shadow of alpha .5",
    );
    assert_eq!(end[0][3], 0.5, "threshold 255 retains source alpha");
    let start_signature = signature(&animated);
    let middle_signature = signature_at(&animated, tt(5));
    let end_signature = signature_at(&animated, tt(10));
    assert_ne!(start_signature, middle_signature);
    assert_ne!(middle_signature, end_signature);
    assert_ne!(start_signature, end_signature);
}

#[test]
fn zero_alpha_hidden_green_does_not_seed_smoothing_or_reappear() {
    let input = [
        [0.0, 1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
    ];
    let smoothed = workbook(&[("smoothing", PropertyValue::Enum("low".to_owned()))]);
    let output = run_frame(&smoothed, &input, 5, 1);
    assert_eq!(output[0][3], 0.0, "hidden green stays transparent");
    for (index, actual) in output.iter().enumerate().skip(1) {
        assert_eq!(
            actual[3], 1.0,
            "hidden zero alpha must not seed smoothing at {index}"
        );
        assert_eq!(actual[..3], input[index][..3]);
    }
}
