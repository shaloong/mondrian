//! Public graph, schema, compatibility and execution contracts for the
//! additive Basic Correction exposure dialect.

use std::collections::HashMap;

use mondrian_core::{
    automation::Keyframe, ColorFrameAlpha, ImageSampling, PropertyValue, PropertyValueType,
    TimelineTime, WorkingColorSpace,
};

use crate::{
    apply_compiled_effect_graph_rgba_f32, basic_correction_dialect, build_effect_render_graph,
    compile_clip_effect_graph, compiled_effect_graph_supports_rgba_f32, exposure_grade_from_node,
    exposure_grade_from_v2_node, BasicCorrectionDialect, EffectColorDomain, EffectFloatFrameView,
    EffectFrameExtent, EffectGraphBuildError, EffectGraphNodeKind, EffectNode, EffectNodeExt,
    EffectProcessingBackend, EffectRenderGraph, EffectRenderOp, EffectType, EffectValueFormat,
    EffectWorkingPrecision, ExposureChannels, ExposureGrade, ExposureStage, ExposureStageNumber,
    EXPOSURE_V2_PARAMETER_IDS,
};

const TEST_WORKING_SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("valid test time")
}

fn property_path(parameter: &str) -> String {
    EffectType::BasicCorrection.property_path(parameter)
}

fn property_id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::BasicCorrection
        .parameter_id(parameter)
        .unwrap_or_else(|_| panic!("{parameter} should be an exposure parameter"))
}

fn v2_effect(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::BasicCorrection);
    for (parameter, value) in parameters {
        effect
            .set_static_value_by_parameter(&property_id(parameter), value.clone())
            .unwrap_or_else(|error| panic!("set {parameter}: {error:?}"));
    }
    effect
}

fn legacy_effect(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let fresh = v2_effect(parameters);
    let mut document = serde_json::to_value(&fresh).expect("serialize Basic Correction");
    {
        let bag = document
            .get_mut("properties")
            .and_then(|value| value.get_mut("properties"))
            .and_then(serde_json::Value::as_object_mut)
            .expect("serialized property bag");
        for parameter in EXPOSURE_V2_PARAMETER_IDS {
            bag.remove(&property_path(parameter));
        }
    }
    serde_json::from_value(document).expect("reopen the three-property legacy node")
}

fn remove_parameter(effect: &EffectNode, parameter: &str) -> EffectNode {
    let mut document = serde_json::to_value(effect).expect("serialize Basic Correction");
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
    let mut document = serde_json::to_value(effect).expect("serialize Basic Correction");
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

fn grades(graph: &EffectRenderGraph) -> Vec<ExposureGrade> {
    graph
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::ExposureGrade { grade },
                ..
            } => Some(*grade),
            _ => None,
        })
        .collect()
}

fn built_graph(effect: &EffectNode) -> EffectRenderGraph {
    build_effect_render_graph(std::slice::from_ref(effect), tt(0), TEST_WORKING_SPACE)
        .expect("valid Basic Correction should build")
}

fn signature(effect: &EffectNode) -> u64 {
    compile_clip_effect_graph(std::slice::from_ref(effect), &[], tt(0), TEST_WORKING_SPACE)
        .expect("valid Basic Correction should compile")
        .signature_hash()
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

fn run_cpu(effect: &EffectNode, pixels: &[[f32; 4]]) -> Vec<[f32; 4]> {
    let compiled =
        compile_clip_effect_graph(std::slice::from_ref(effect), &[], tt(0), TEST_WORKING_SPACE)
            .expect("compile exposure effect");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let view = EffectFloatFrameView::new(
        EffectFrameExtent::new(pixels.len() as u32, 1),
        format,
        ImageSampling::UNIT_SQUARE,
        pixels,
    );
    apply_compiled_effect_graph_rgba_f32(view, &compiled, 0)
        .expect("execute exposure Float32 graph")
        .pixels()
        .to_vec()
}

#[test]
fn exposure_schema_has_ordered_defaults_ranges_steps_and_units() {
    let effect = EffectNode::with_defaults(EffectType::BasicCorrection);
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
        "exposure",
        "contrast",
        "saturation",
        "exposure_channels",
        "master_exposure",
        "master_offset",
        "master_gamma",
        "red_exposure",
        "red_offset",
        "red_gamma",
        "green_exposure",
        "green_offset",
        "green_gamma",
        "blue_exposure",
        "blue_offset",
        "blue_gamma",
        "bypass_linear_light",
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
    for (index, (_, property)) in ordered.iter().enumerate() {
        assert_eq!(
            property.descriptor.ui_metadata.display_order,
            Some(index as u32)
        );
    }

    let channels = &properties["exposure_channels"].schema;
    assert_eq!(channels.value_type, PropertyValueType::Enum);
    assert_eq!(
        channels.default_value,
        PropertyValue::Enum("master".to_owned())
    );
    assert!(!channels.is_animatable);
    let options: Vec<_> = channels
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
            (
                "master",
                "主音轨",
                "builtin.basic_correction.exposure_channels.master"
            ),
            (
                "individual_channels",
                "单个通道",
                "builtin.basic_correction.exposure_channels.individual_channels"
            ),
        ]
    );
    let bypass = &properties["bypass_linear_light"].schema;
    assert_eq!(bypass.value_type, PropertyValueType::Bool);
    assert_eq!(bypass.default_value, PropertyValue::Bool(false));
    assert!(!bypass.is_animatable);

    for number in ExposureStageNumber::ALL {
        let name = number.parameter_name();
        let schema = &properties[name].schema;
        assert_eq!(schema.value_type, PropertyValueType::Float, "{name}");
        assert_eq!(
            schema.default_value,
            PropertyValue::Float(number.neutral()),
            "{name}"
        );
        assert!(schema.is_animatable, "{name} should be animatable");
        let numeric = schema.numeric.as_ref().expect("bounded numeric contract");
        let contract = numeric.first().expect("single scalar contract");
        // The schema stores its bounds as authored f64 values (the visible
        // slider limits), while the validated runtime representation is f32.
        // Compare against those authored decimal bounds rather than widening
        // the nearest f32 values and introducing a binary rounding mismatch.
        let (expected_min, expected_max) = match number {
            ExposureStageNumber::MasterExposure
            | ExposureStageNumber::RedExposure
            | ExposureStageNumber::GreenExposure
            | ExposureStageNumber::BlueExposure => (-100.0_f64, 100.0_f64),
            ExposureStageNumber::MasterOffset
            | ExposureStageNumber::RedOffset
            | ExposureStageNumber::GreenOffset
            | ExposureStageNumber::BlueOffset => (-2.0_f64, 2.0_f64),
            ExposureStageNumber::MasterGamma
            | ExposureStageNumber::RedGamma
            | ExposureStageNumber::GreenGamma
            | ExposureStageNumber::BlueGamma => (0.1_f64, 10.0_f64),
        };
        assert_eq!(contract.hard_range.min, expected_min, "{name}");
        assert_eq!(contract.hard_range.max, expected_max, "{name}");
        assert_eq!(contract.step, Some(0.01), "{name}");
        let expected_unit = if matches!(
            number,
            ExposureStageNumber::MasterExposure
                | ExposureStageNumber::RedExposure
                | ExposureStageNumber::GreenExposure
                | ExposureStageNumber::BlueExposure
        ) {
            mondrian_core::ParameterUnit::Stops
        } else {
            mondrian_core::ParameterUnit::Unitless
        };
        assert_eq!(schema.unit, expected_unit, "{name}");
    }
    for name in ["master_gamma", "red_gamma", "green_gamma", "blue_gamma"] {
        assert_eq!(
            properties[name].schema.default_value,
            PropertyValue::Float(1.0),
            "{name}"
        );
    }
    for (name, group) in [
        ("exposure_channels", "Exposure"),
        ("master_exposure", "Master"),
        ("red_offset", "Red"),
        ("green_gamma", "Green"),
        ("blue_exposure", "Blue"),
        ("bypass_linear_light", "Exposure"),
    ] {
        assert_eq!(
            properties[name].ui_metadata.group_name.as_deref(),
            Some(group),
            "{name}"
        );
    }
}

#[test]
fn fresh_default_is_identity_and_omits_the_exposure_op() {
    let effect = v2_effect(&[]);
    assert!(crate::basic_correction_uses_exposure_dialect(&effect));
    let grade = exposure_grade_from_v2_node(&effect, tt(0)).expect("fresh v2 grade");
    assert_eq!(grade.channels(), ExposureChannels::Master);
    assert!(grade.is_identity());
    assert!(grades(&built_graph(&effect)).is_empty());
    assert!(!grade.bypass_linear_light());
    // Bypass changes nothing for a fully effective identity, and the builder
    // must not introduce a needless transfer roundtrip.
    let bypass = v2_effect(&[("bypass_linear_light", PropertyValue::Bool(true))]);
    assert!(grades(&built_graph(&bypass)).is_empty());
    assert_eq!(signature(&effect), signature(&bypass));
}

#[test]
fn master_identity_ignores_hidden_individual_stages_and_individual_uses_them() {
    let hidden = v2_effect(&[("red_exposure", PropertyValue::Float(2.0))]);
    assert!(grades(&built_graph(&hidden)).is_empty());
    assert_eq!(signature(&v2_effect(&[])), signature(&hidden));

    let both = v2_effect(&[
        (
            "exposure_channels",
            PropertyValue::Enum("individual_channels".to_owned()),
        ),
        ("red_exposure", PropertyValue::Float(2.0)),
    ]);
    let grade = exposure_grade_from_v2_node(&both, tt(0)).expect("individual grade");
    assert_eq!(grade.channels(), ExposureChannels::IndividualChannels);
    assert!(!grade.is_identity());
    let authored = grades(&built_graph(&both));
    assert_eq!(authored, vec![grade]);
    let output = grade.apply_direct_rgb([0.25, 0.5, 0.75]);
    assert_eq!(output[0], 1.0);
    assert_eq!(output[1], 0.5);
    assert_eq!(output[2], 0.75);

    let bypassed = v2_effect(&[
        (
            "exposure_channels",
            PropertyValue::Enum("individual_channels".to_owned()),
        ),
        ("red_exposure", PropertyValue::Float(2.0)),
        ("bypass_linear_light", PropertyValue::Bool(true)),
    ]);
    assert!(!exposure_grade_from_v2_node(&bypassed, tt(0)).unwrap().is_identity());
    assert_ne!(signature(&both), signature(&bypassed));
}

#[test]
fn legacy_nodes_keep_color_adjust_and_v2_nodes_ignore_all_three_legacy_fields() {
    let legacy = legacy_effect(&[("exposure", PropertyValue::Float(1.0))]);
    assert_eq!(
        basic_correction_dialect(&legacy).expect("legacy dialect"),
        BasicCorrectionDialect::Legacy
    );
    assert_eq!(
        exposure_grade_from_node(&legacy, tt(0)).expect("legacy grade"),
        None
    );
    let legacy_graph = built_graph(&legacy);
    assert!(grades(&legacy_graph).is_empty());
    assert!(legacy_graph.nodes.iter().any(|node| matches!(
        &node.kind,
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ColorAdjust { .. }, .. }
    )));

    let v2 = v2_effect(&[
        ("exposure", PropertyValue::Float(2.0)),
        ("contrast", PropertyValue::Float(1.5)),
        ("saturation", PropertyValue::Float(0.5)),
    ]);
    let graph = built_graph(&v2);
    assert!(
        grades(&graph).is_empty(),
        "legacy fields are inert under the v2 marker"
    );
    assert!(!graph.nodes.iter().any(|node| matches!(
        &node.kind,
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ColorAdjust { .. }, .. }
    )));

    let active = v2_effect(&[
        ("exposure", PropertyValue::Float(2.0)),
        ("master_exposure", PropertyValue::Float(1.0)),
    ]);
    let graph = built_graph(&active);
    assert_eq!(grades(&graph).len(), 1);
    assert!(!graph.nodes.iter().any(|node| matches!(
        &node.kind,
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ColorAdjust { .. }, .. }
    )));
}

#[test]
fn v2_missing_new_properties_take_defaults_while_the_sentinel_is_present() {
    let mut effect = v2_effect(&[]);
    for parameter in [
        "master_exposure",
        "master_offset",
        "master_gamma",
        "red_exposure",
        "red_offset",
        "red_gamma",
        "green_exposure",
        "green_offset",
        "green_gamma",
        "blue_exposure",
        "blue_offset",
        "blue_gamma",
        "bypass_linear_light",
    ] {
        effect = remove_parameter(&effect, parameter);
        assert_eq!(
            effect.evaluate_parameter(&property_id(parameter), tt(0)),
            None,
            "{parameter} is genuinely absent"
        );
    }
    let grade = exposure_grade_from_v2_node(&effect, tt(0)).expect("optional fields default");
    assert!(grade.is_identity());
    assert!(grades(&built_graph(&effect)).is_empty());

    let active = v2_effect(&[
        ("master_exposure", PropertyValue::Float(1.0)),
        ("red_gamma", PropertyValue::Float(2.0)),
        ("bypass_linear_light", PropertyValue::Bool(true)),
    ]);
    let reduced = remove_parameter(&remove_parameter(&active, "red_gamma"), "master_exposure");
    assert_eq!(
        exposure_grade_from_v2_node(&reduced, tt(0)).unwrap().master().exposure_stops(),
        0.0
    );
    assert!(exposure_grade_from_v2_node(&reduced, tt(0)).unwrap().bypass_linear_light());
    assert!(
        grades(&built_graph(&reduced)).is_empty(),
        "the remaining optional values are neutral"
    );
}

#[test]
fn v2_property_without_sentinel_fails_closed_in_builder_and_prepared_paths() {
    let base = v2_effect(&[("master_exposure", PropertyValue::Float(1.0))]);
    let partial = remove_parameter(&base, "exposure_channels");
    assert_eq!(
        basic_correction_dialect(&partial).unwrap_err().to_string(),
        "invalid exposure parameter master_exposure: exposure v2 property is present without the exposure_channels sentinel"
    );
    assert_invalid_author(
        &build_effect_render_graph(std::slice::from_ref(&partial), tt(0), TEST_WORKING_SPACE)
            .unwrap_err(),
        "exposure_channels",
    );
    let error = compile_clip_effect_graph(&[partial], &[], tt(0), TEST_WORKING_SPACE).unwrap_err();
    assert_invalid_author(&error, "exposure_channels");
}

#[test]
fn legacy_basic_correction_rejects_three_properties_without_the_canonical_triad() {
    let mut document = serde_json::to_value(legacy_effect(&[])).expect("serialize legacy fixture");
    let vignette = serde_json::to_value(EffectNode::with_defaults(EffectType::Vignette))
        .expect("serialize Vignette fixture");
    let vignette_path = EffectType::Vignette.property_path("intensity");
    let vignette_property = vignette
        .get("properties")
        .and_then(|value| value.get("properties"))
        .and_then(|value| value.get(&vignette_path))
        .cloned()
        .expect("Vignette intensity property");
    let bag = document
        .get_mut("properties")
        .and_then(|value| value.get_mut("properties"))
        .and_then(serde_json::Value::as_object_mut)
        .expect("serialized property bag");
    assert!(bag.remove(&property_path("saturation")).is_some());
    bag.insert(vignette_path, vignette_property);
    let mismatched: EffectNode =
        serde_json::from_value(document).expect("reopen three-property mismatched node");

    let error = compile_clip_effect_graph(&[mismatched], &[], tt(0), TEST_WORKING_SPACE)
        .expect_err("canonical legacy triad must be required");
    assert_invalid_author(
        &error,
        "legacy Basic Correction must carry exactly exposure, contrast and saturation",
    );
}

#[test]
fn v2_malformed_types_unknown_choices_ranges_and_gamma_fail_closed() {
    let base = v2_effect(&[("master_exposure", PropertyValue::Float(1.0))]);
    let cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "exposure_channels",
            serde_json::json!({"Enum": "unknown"}),
            "exposure_channels",
        ),
        (
            "exposure_channels",
            serde_json::json!({"Float": 1.0}),
            "exposure_channels",
        ),
        (
            "bypass_linear_light",
            serde_json::json!({"Float": 1.0}),
            "bypass_linear_light",
        ),
        (
            "master_exposure",
            serde_json::json!({"Bool": true}),
            "master_exposure",
        ),
        (
            "master_offset",
            serde_json::json!({"Float": 2.01}),
            "master_offset",
        ),
        (
            "master_offset",
            serde_json::json!({"Float": -2.01}),
            "master_offset",
        ),
        (
            "master_gamma",
            serde_json::json!({"Float": 0.09}),
            "master_gamma",
        ),
        (
            "master_gamma",
            serde_json::json!({"Float": 10.01}),
            "master_gamma",
        ),
        (
            "red_exposure",
            serde_json::json!({"Float": 100.01}),
            "red_exposure",
        ),
        (
            "green_offset",
            serde_json::json!({"Float": 3.0}),
            "green_offset",
        ),
    ];
    for (parameter, replacement, expected) in cases {
        let tampered = replace_static(&base, parameter, replacement);
        let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
            .expect_err("malformed v2 value must fail");
        assert_invalid_author(&error, expected);
    }
    let invalid_gamma = ExposureStage::new(0.0, 0.0, 0.0).unwrap_err();
    assert!(invalid_gamma.to_string().contains("gamma"));
    for stage in [
        ExposureStage::new(f32::NAN, 0.0, 1.0).unwrap_err(),
        ExposureStage::new(0.0, 0.0, f32::INFINITY).unwrap_err(),
    ] {
        assert!(stage.to_string().contains("finite"), "{stage}");
    }
}

#[test]
fn v2_accepts_inclusive_hard_endpoints_and_their_exact_float_representations() {
    for (parameter, value) in [
        ("master_exposure", 100.0),
        ("master_exposure", -100.0),
        ("master_offset", 2.0),
        ("master_offset", -2.0),
        ("master_gamma", 0.1),
        ("master_gamma", 10.0),
    ] {
        let effect = v2_effect(&[(parameter, PropertyValue::Float(value))]);
        let grade = exposure_grade_from_v2_node(&effect, tt(0)).expect("inclusive endpoint");
        assert_eq!(
            grades(&built_graph(&effect)),
            vec![grade],
            "{parameter}={value}"
        );
    }
}

#[test]
fn v2_signature_tracks_every_effective_stage_choice_and_bypass() {
    let base = v2_effect(&[("master_exposure", PropertyValue::Float(1.0))]);
    let base_signature = signature(&base);
    for (parameter, value) in [
        ("master_offset", PropertyValue::Float(0.25)),
        ("master_gamma", PropertyValue::Float(2.0)),
        (
            "channels",
            PropertyValue::Enum("individual_channels".to_owned()),
        ),
        ("red_exposure", PropertyValue::Float(1.0)),
        ("red_offset", PropertyValue::Float(0.25)),
        ("red_gamma", PropertyValue::Float(2.0)),
        ("green_exposure", PropertyValue::Float(1.0)),
        ("green_offset", PropertyValue::Float(0.25)),
        ("green_gamma", PropertyValue::Float(2.0)),
        ("blue_exposure", PropertyValue::Float(1.0)),
        ("blue_offset", PropertyValue::Float(0.25)),
        ("blue_gamma", PropertyValue::Float(2.0)),
        ("bypass_linear_light", PropertyValue::Bool(true)),
    ] {
        let mut parameters = vec![("master_exposure", PropertyValue::Float(1.0))];
        if parameter == "channels" {
            parameters.push(("exposure_channels", value));
        } else {
            parameters.push((parameter, value));
        }
        let changed = v2_effect(&parameters);
        assert_ne!(base_signature, signature(&changed), "{parameter}");
        assert_eq!(grades(&built_graph(&changed)).len(), 1, "{parameter}");
    }
    assert_eq!(
        signature(&base),
        base_signature,
        "identical authored state is deterministic"
    );
}

#[test]
fn exposure_op_is_admitted_for_scene_linear_cpu_and_gpu_float32_point_execution() {
    let effect = v2_effect(&[("master_exposure", PropertyValue::Float(1.0))]);
    let built = built_graph(&effect);
    let node = built
        .nodes
        .iter()
        .find(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::ExposureGrade { .. }, .. }
            )
        })
        .expect("one exposure node");
    assert_eq!(
        built.nodes.len(),
        2,
        "source plus exactly one exposure node"
    );
    let compiled = compile_clip_effect_graph(&[effect], &[], tt(0), TEST_WORKING_SPACE).unwrap();
    let modes = compiled.node_execution_modes(node.id).expect("exposure node execution modes");
    assert!(modes.contains(
        EffectProcessingBackend::Cpu,
        EffectWorkingPrecision::Float32
    ));
    assert!(modes.contains(
        EffectProcessingBackend::Gpu,
        EffectWorkingPrecision::Float32
    ));
    assert!(crate::compiled_effect_graph_has_rgba_f32_execution_shape(
        &compiled
    ));
}

#[test]
fn cpu_execution_applies_the_authored_grade_to_visible_pixels_and_preserves_alpha_and_hidden_rgb() {
    let effect = v2_effect(&[
        ("master_exposure", PropertyValue::Float(1.0)),
        ("master_offset", PropertyValue::Float(-0.125)),
        ("master_gamma", PropertyValue::Float(1.0)),
    ]);
    let input = [
        [0.25, -0.5, 2.0, 1.0],
        [0.0, 0.0, 0.0, 0.5],
        [0.25, 0.5, 1.0, 0.0],
        [0.25, 0.5, 1.0, f32::from_bits(1)],
    ];
    let grade = exposure_grade_from_v2_node(&effect, tt(0)).unwrap();
    let output = run_cpu(&effect, &input);
    assert_eq!(output[0], [0.375, -1.125, 3.875, 1.0]);
    assert_eq!(output[1], [-0.125, -0.125, -0.125, 0.5]);
    assert_eq!(output[2].map(f32::to_bits), input[2].map(f32::to_bits));
    assert_eq!(
        output[3].map(f32::to_bits),
        grade.apply_pixel(input[3]).map(f32::to_bits)
    );
    assert_eq!(output[3][3].to_bits(), 1);
    for alpha in [-1.0, f32::NEG_INFINITY, f32::NAN] {
        let pixel = [0.25, 0.5, 1.0, alpha];
        assert_eq!(
            grade.apply_pixel(pixel).map(f32::to_bits),
            pixel.map(f32::to_bits)
        );
    }
}

#[test]
fn cpu_and_gpu_control_slots_match_the_validated_grade_across_dialects() {
    let direct = v2_effect(&[
        (
            "exposure_channels",
            PropertyValue::Enum("individual_channels".to_owned()),
        ),
        ("master_exposure", PropertyValue::Float(1.0)),
        ("master_offset", PropertyValue::Float(-0.0625)),
        ("master_gamma", PropertyValue::Float(2.0)),
        ("red_exposure", PropertyValue::Float(-1.0)),
        ("green_offset", PropertyValue::Float(0.25)),
        ("blue_gamma", PropertyValue::Float(0.5)),
    ]);
    let grade = exposure_grade_from_v2_node(&direct, tt(0)).unwrap();
    let controls = grade.gpu_controls();
    assert_eq!(controls.channel_code, 1);
    assert_eq!(controls.bypass_flag, 0);
    assert_eq!(controls.master, [1.0, -0.0625, 2.0]);
    assert_eq!(controls.red, [-1.0, 0.0, 1.0]);
    assert_eq!(controls.green, [0.0, 0.25, 1.0]);
    assert_eq!(controls.blue, [0.0, 0.0, 0.5]);
    let input = [[0.125, -0.25, 2.0, 1.0], [0.5, 0.25, -1.0, 0.75]];
    let output = run_cpu(&direct, &input);
    for (actual, pixel) in output.iter().zip(input) {
        assert_eq!(
            actual.map(f32::to_bits),
            grade.apply_pixel(pixel).map(f32::to_bits)
        );
    }
    assert_ne!(output, input);

    let bypass = v2_effect(&[
        ("master_exposure", PropertyValue::Float(-1.0)),
        ("master_offset", PropertyValue::Float(0.125)),
        ("master_gamma", PropertyValue::Float(1.5)),
        ("bypass_linear_light", PropertyValue::Bool(true)),
    ]);
    let grade = exposure_grade_from_v2_node(&bypass, tt(0)).unwrap();
    assert_eq!(grade.gpu_controls().bypass_flag, 1);
    let input = [[0.18, -0.2, 2.0, 1.0], [0.0, 0.003, -0.5, 0.25]];
    let output = run_cpu(&bypass, &input);
    for (actual, pixel) in output.iter().zip(input) {
        assert!(actual[..3].iter().all(|value| value.is_finite()));
        assert_eq!(actual[3].to_bits(), pixel[3].to_bits());
        assert_eq!(
            actual.map(f32::to_bits),
            grade.apply_pixel(pixel).map(f32::to_bits)
        );
    }
    let linear = v2_effect(&[
        ("master_exposure", PropertyValue::Float(-1.0)),
        ("master_offset", PropertyValue::Float(0.125)),
        ("master_gamma", PropertyValue::Float(1.5)),
    ]);
    assert_ne!(output, run_cpu(&linear, &input));
}

#[test]
fn v2_numeric_animation_retargets_the_exposure_grade_per_exact_time() {
    let mut effect = v2_effect(&[]);
    let path = property_path("master_exposure");
    effect
        .properties
        .set_keyframe(&path, Keyframe::linear(tt(0), PropertyValue::Float(0.0)))
        .expect("zero-stop keyframe");
    effect
        .properties
        .set_keyframe(&path, Keyframe::linear(tt(10), PropertyValue::Float(2.0)))
        .expect("two-stop keyframe");

    let start = exposure_grade_from_v2_node(&effect, tt(0)).expect("start grade");
    assert!(start.is_identity());
    assert!(grades(&built_graph(&effect)).is_empty());
    let middle = exposure_grade_from_v2_node(&effect, tt(5)).expect("middle grade");
    assert_eq!(middle.master().exposure_stops(), 1.0);
    assert_eq!(middle.apply_direct_rgb([0.25, 0.5, 0.75]), [0.5, 1.0, 1.5]);
    assert_eq!(
        grades(
            &build_effect_render_graph(std::slice::from_ref(&effect), tt(5), TEST_WORKING_SPACE,)
                .expect("middle graph")
        ),
        vec![middle]
    );
    let end = exposure_grade_from_v2_node(&effect, tt(10)).expect("end grade");
    assert_eq!(end.master().exposure_stops(), 2.0);
    assert_eq!(end.apply_direct_rgb([0.25, 0.5, 0.75]), [1.0, 2.0, 3.0]);
    assert_ne!(signature(&effect), {
        compile_clip_effect_graph(
            std::slice::from_ref(&effect),
            &[],
            tt(5),
            TEST_WORKING_SPACE,
        )
        .expect("middle compile")
        .signature_hash()
    });
}
