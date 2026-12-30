//! KEY-14 Stage-A/B HSL Keyer schema, dialect, graph, hash and admission tests.
//!
//! The clean-room kernel oracles live in `qualifier_keyer.rs`; these tests pin
//! the public authoring boundary, the additive 41-key fresh schema (with the
//! frozen 39-key Stage-A bag accepted), the frozen 19-key legacy dialect and
//! the typed Float32 contract on both backends.

use std::hash::Hasher;
use std::sync::Arc;

use mondrian_core::{
    automation::{Keyframe, PropertyDescriptor, PropertyValue, PropertyValueType},
    ColorFrameAlpha, ImageSampling, ParameterUnit, TimelineTime, WorkingColorSpace,
};

use crate::{
    apply_compiled_effect_graph_rgba_f32, build_effect_render_graph, compile_clip_effect_graph,
    compiled_effect_graph_supports_rgba_f32, effect_definition, instantiate_effect_node,
    legacy_qualifier_properties, qualifier_keyer_dialect, EffectColorDomain, EffectDeterminism,
    EffectExecutionModes, EffectFloatFrameView, EffectFrameExtent, EffectGraphBuildError,
    EffectGraphNodeKind, EffectGraphTopology, EffectNode, EffectNodeExt, EffectProcessingBackend,
    EffectRenderGraph, EffectRenderOp, EffectRoiPropagation, EffectTemporalInputExtent, EffectType,
    EffectValueFormat, EffectWorkingPrecision, PreparedQualifierKeyer, QualifierGarbageMatteShape,
    QualifierKeyerDialect, QualifierMorphOperation, QualifierMorphShape,
};

const TEST_WORKING_SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;

const LEGACY_NAMES: [&str; 19] = [
    "mode",
    "samples",
    "hue_center",
    "hue_width",
    "hue_softness",
    "saturation_low",
    "saturation_high",
    "saturation_softness",
    "luminance_low",
    "luminance_high",
    "luminance_softness",
    "three_d_tolerance",
    "three_d_softness",
    "blur_radius",
    "clean_black",
    "clean_white",
    "denoise_radius",
    "invert",
    "matte_preview",
];
const NEW_NAMES: [&str; 22] = [
    "use_hue",
    "use_saturation",
    "use_luminance",
    "pre_filter",
    "black_clip",
    "white_clip",
    "in_out_ratio",
    "morph_operation",
    "morph_shape",
    "morph_radius",
    "morph_iterations",
    "shadow",
    "midtone",
    "highlight",
    "post_filter",
    "garbage_matte_shape",
    "garbage_matte_softness",
    "garbage_matte_invert",
    "garbage_matte_center",
    "garbage_matte_width",
    "garbage_matte_height",
    "garbage_matte_rotation",
];

type OptionSpec = (&'static str, &'static str, &'static str);

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("valid test time")
}

fn parameter_id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::Qualifier
        .parameter_id(parameter)
        .unwrap_or_else(|_| panic!("{parameter} should be a Qualifier parameter"))
}

fn parameter_path(parameter: &str) -> String {
    EffectType::Qualifier.property_path(parameter)
}

fn fresh(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = instantiate_effect_node(EffectType::Qualifier).expect("Qualifier definition");
    for (parameter, value) in parameters {
        effect
            .set_static_value_by_parameter(&parameter_id(parameter), value.clone())
            .unwrap_or_else(|error| panic!("set {parameter}: {error:?}"));
    }
    effect
}

/// The frozen 39-key Stage-A fresh bag: today's fresh 41-key node without the
/// two Stage-B filter controls. Its absent filters must read as `0.0`.
fn stage_a(parameters: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = fresh(parameters);
    for parameter in ["pre_filter", "post_filter"] {
        let path = parameter_path(parameter);
        assert!(
            effect.properties.remove_property(&path).is_some(),
            "fresh node should carry {parameter}"
        );
    }
    assert_eq!(effect.properties.iter().count(), 39);
    effect
}

fn legacy_node() -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::Qualifier);
    effect.properties = legacy_qualifier_properties();
    effect
}

fn remove_parameter(effect: &EffectNode, parameter: &str) -> EffectNode {
    let mut document = serde_json::to_value(effect).expect("serialize Qualifier");
    let bag = document
        .get_mut("properties")
        .and_then(|value| value.get_mut("properties"))
        .and_then(serde_json::Value::as_object_mut)
        .expect("serialized property bag");
    assert!(
        bag.remove(&parameter_path(parameter)).is_some(),
        "the test node should carry {parameter}"
    );
    serde_json::from_value(document).expect("reopen reduced node")
}

fn replace_static(
    effect: &EffectNode,
    parameter: &str,
    replacement: serde_json::Value,
) -> EffectNode {
    let mut document = serde_json::to_value(effect).expect("serialize Qualifier");
    let bag = document
        .get_mut("properties")
        .and_then(|value| value.get_mut("properties"))
        .and_then(serde_json::Value::as_object_mut)
        .expect("serialized property bag");
    let property = bag
        .get_mut(&parameter_path(parameter))
        .and_then(serde_json::Value::as_object_mut)
        .unwrap_or_else(|| panic!("{parameter} should be serialized as a property object"));
    assert!(
        property.contains_key("static_value"),
        "{parameter} should have a static value slot"
    );
    property.insert("static_value".to_owned(), replacement);
    serde_json::from_value(document).expect("reopen tampered node")
}

fn with_unknown_property(effect: &EffectNode) -> EffectNode {
    let mut copy = effect.clone();
    copy.properties.define(
        PropertyDescriptor::new(
            "mondrian.effect.builtin.qualifier.unknown",
            "Unknown",
            PropertyValue::Float(0.0),
        )
        .with_parameter_id(EffectType::LumaKey.parameter_id("key_type").expect("foreign id")),
    );
    copy
}

fn with_duplicate_property(effect: &EffectNode, parameter: &str) -> EffectNode {
    let mut copy = effect.clone();
    let mut duplicate = copy
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &parameter_id(parameter))
        .map(|(_, property)| property.clone())
        .unwrap_or_else(|| panic!("the bag should carry {parameter}"));
    // Keep the owner-wide animation-track identity valid so the bag reaches
    // the dialect classifier's duplicate-parameter check.
    duplicate.fork_author_identities();
    duplicate.descriptor.path.push_str("#duplicate");
    copy.properties.upsert(duplicate);
    copy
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

fn built_keyers(graph: &EffectRenderGraph) -> Vec<Arc<PreparedQualifierKeyer>> {
    graph_ops(graph)
        .into_iter()
        .filter_map(|op| match op {
            EffectRenderOp::QualifierKeyer { keyer } => Some(Arc::clone(keyer)),
            _ => None,
        })
        .collect()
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

fn assert_build_invalid(effect: &EffectNode, expected: &str) {
    let error = build_effect_render_graph(
        std::slice::from_ref(effect),
        TimelineTime::ZERO,
        TEST_WORKING_SPACE,
    )
    .expect_err("malformed Qualifier bag must fail closed");
    assert_invalid_author(&error, expected);
}

fn built_graph(effect: &EffectNode) -> EffectRenderGraph {
    build_effect_render_graph(
        std::slice::from_ref(effect),
        TimelineTime::ZERO,
        TEST_WORKING_SPACE,
    )
    .expect("valid Qualifier should build")
}

fn signature_at(effect: &EffectNode, time: TimelineTime) -> u64 {
    compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, TEST_WORKING_SPACE)
        .expect("valid Qualifier should compile")
        .signature_hash()
}

fn signature(effect: &EffectNode) -> u64 {
    signature_at(effect, tt(0))
}

fn run_frame(effect: &EffectNode, pixels: &[[f32; 4]], width: u32, height: u32) -> Vec<[f32; 4]> {
    run_frame_at(effect, pixels, width, height, tt(0))
}

fn run_frame_at(
    effect: &EffectNode,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
    time: TimelineTime,
) -> Vec<[f32; 4]> {
    let compiled =
        compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, TEST_WORKING_SPACE)
            .expect("compile Qualifier graph");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let view = EffectFloatFrameView::new(
        EffectFrameExtent::new(width, height),
        format,
        ImageSampling::UNIT_SQUARE,
        pixels,
    );
    apply_compiled_effect_graph_rgba_f32(view, &compiled, 0)
        .expect("execute Qualifier Float32 graph")
        .pixels()
        .to_vec()
}

#[derive(Default)]
struct RecordingHasher(Vec<u8>);

impl Hasher for RecordingHasher {
    fn finish(&self) -> u64 {
        0
    }

    fn write(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }
}

fn op_hash_bytes(op: &EffectRenderOp) -> Vec<u8> {
    let mut hasher = RecordingHasher::default();
    op.hash_signature(&mut hasher);
    hasher.0
}

fn shape_tag(op: &EffectRenderOp) -> u8 {
    crate::heterogeneous_execution::effect_operation_shape_tag(op)
}

#[test]
fn fresh_schema_has_exactly_the_41_ordered_rows_defaults_ranges_steps_units_and_menus() {
    use std::collections::HashMap;
    let effect = fresh(&[]);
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
    let expected_names: Vec<_> = LEGACY_NAMES.iter().chain(NEW_NAMES.iter()).copied().collect();
    assert_eq!(actual_names, expected_names);
    assert_eq!(properties.len(), 41);

    // All 19 legacy identities remain, with the fresh shared descriptors
    // differing exactly where the design says: invert default and blur range.
    let legacy = legacy_qualifier_properties();
    let legacy_map: HashMap<String, _> = legacy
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
                    .expect("legacy parameter suffix")
                    .to_owned(),
                property.descriptor.clone(),
            )
        })
        .collect();
    assert_eq!(legacy_map.len(), 19);
    for name in LEGACY_NAMES {
        assert_eq!(
            properties[name].schema.parameter_id.as_str(),
            legacy_map[name].schema.parameter_id.as_str(),
            "{name} keeps its stable parameter identity"
        );
        if name != "invert" && name != "blur_radius" {
            assert_eq!(
                properties[name].schema, legacy_map[name].schema,
                "fresh {name} keeps the legacy descriptors"
            );
        }
    }
    assert_eq!(
        properties["invert"].schema.default_value,
        PropertyValue::Bool(true)
    );
    assert_eq!(
        legacy_map["invert"].schema.default_value,
        PropertyValue::Bool(false)
    );
    assert_eq!(
        properties["invert"].schema.value_type,
        PropertyValueType::Bool
    );
    let fresh_blur = properties["blur_radius"].schema.numeric.as_ref().expect("blur numeric");
    assert_eq!(fresh_blur[0].hard_range.min, 0.0);
    assert_eq!(fresh_blur[0].hard_range.max, 2000.0);
    assert_eq!(fresh_blur[0].step, Some(0.1));
    assert_eq!(properties["blur_radius"].schema.unit, ParameterUnit::Pixels);
    let legacy_blur = legacy_map["blur_radius"].schema.numeric.as_ref().expect("legacy numeric");
    assert_eq!(legacy_blur[0].hard_range.max, 12.0);
    assert_eq!(properties["blur_radius"].display_name, "模糊半径");
    assert_eq!(legacy_map["blur_radius"].display_name, "Matte 羽化");
    assert_eq!(properties["clean_black"].display_name, "净化黑场");
    assert_eq!(properties["clean_white"].display_name, "净化白场");
    assert_eq!(properties["denoise_radius"].display_name, "降噪");
    assert_eq!(properties["invert"].display_name, "反向");

    let groups: HashMap<&str, &str> = [
        ("mode", "Qualifier"),
        ("samples", "Qualifier · 3D"),
        ("hue_center", "Qualifier"),
        ("hue_width", "Qualifier"),
        ("hue_softness", "Qualifier"),
        ("saturation_low", "Qualifier"),
        ("saturation_high", "Qualifier"),
        ("saturation_softness", "Qualifier"),
        ("luminance_low", "Qualifier"),
        ("luminance_high", "Qualifier"),
        ("luminance_softness", "Qualifier"),
        ("three_d_tolerance", "Qualifier"),
        ("three_d_softness", "Qualifier"),
        ("blur_radius", "Qualifier"),
        ("clean_black", "Qualifier"),
        ("clean_white", "Qualifier"),
        ("denoise_radius", "Qualifier · Matte"),
        ("invert", "Qualifier · Matte"),
        ("matte_preview", "Qualifier · Matte"),
        ("use_hue", "HSL Keyer"),
        ("use_saturation", "HSL Keyer"),
        ("use_luminance", "HSL Keyer"),
        ("pre_filter", "HSL Keyer · Finesse"),
        ("black_clip", "HSL Keyer · Finesse"),
        ("white_clip", "HSL Keyer · Finesse"),
        ("in_out_ratio", "HSL Keyer · Finesse"),
        ("morph_operation", "HSL Keyer · Finesse"),
        ("morph_shape", "HSL Keyer · Finesse"),
        ("morph_radius", "HSL Keyer · Finesse"),
        ("morph_iterations", "HSL Keyer · Finesse"),
        ("shadow", "HSL Keyer · Finesse"),
        ("midtone", "HSL Keyer · Finesse"),
        ("highlight", "HSL Keyer · Finesse"),
        ("post_filter", "HSL Keyer · Finesse"),
        ("garbage_matte_shape", "HSL Keyer · Garbage Matte"),
        ("garbage_matte_softness", "HSL Keyer · Garbage Matte"),
        ("garbage_matte_invert", "HSL Keyer · Garbage Matte"),
        ("garbage_matte_center", "HSL Keyer · Garbage Matte"),
        ("garbage_matte_width", "HSL Keyer · Garbage Matte"),
        ("garbage_matte_height", "HSL Keyer · Garbage Matte"),
        ("garbage_matte_rotation", "HSL Keyer · Garbage Matte"),
    ]
    .into_iter()
    .collect();
    for (name, group) in &groups {
        assert_eq!(
            properties[*name].ui_metadata.group_name.as_deref(),
            Some(*group),
            "{name} group"
        );
    }

    // 10 new enum options, non-animatable, stable English keys, exact message ids.
    let menus: [(&str, &str, &[OptionSpec]); 3] = [
        (
            "morph_operation",
            "closing",
            &[
                ("shrink", "收缩", "builtin.qualifier.morph_operation.shrink"),
                ("grow", "扩展", "builtin.qualifier.morph_operation.grow"),
                (
                    "opening",
                    "开放",
                    "builtin.qualifier.morph_operation.opening",
                ),
                (
                    "closing",
                    "闭合",
                    "builtin.qualifier.morph_operation.closing",
                ),
            ],
        ),
        (
            "morph_shape",
            "circle",
            &[
                ("circle", "圆形", "builtin.qualifier.morph_shape.circle"),
                ("square", "方形", "builtin.qualifier.morph_shape.square"),
                ("diamond", "菱形", "builtin.qualifier.morph_shape.diamond"),
            ],
        ),
        (
            "garbage_matte_shape",
            "none",
            &[
                ("none", "无", "builtin.qualifier.garbage_matte_shape.none"),
                (
                    "rectangle",
                    "矩形",
                    "builtin.qualifier.garbage_matte_shape.rectangle",
                ),
                (
                    "ellipse",
                    "椭圆",
                    "builtin.qualifier.garbage_matte_shape.ellipse",
                ),
            ],
        ),
    ];
    let mut option_count = 0_usize;
    for (parameter, default_key, options) in menus {
        let schema = &properties[parameter].schema;
        assert_eq!(schema.value_type, PropertyValueType::Enum, "{parameter}");
        assert_eq!(
            schema.default_value,
            PropertyValue::Enum(default_key.to_owned())
        );
        assert!(!schema.is_animatable, "{parameter} is a static menu");
        let actual: Vec<_> = schema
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
            actual.as_slice(),
            options,
            "{parameter} stable option table"
        );
        option_count += actual.len();
    }
    assert_eq!(option_count, 10);
    // The legacy selector's two old mode options keep their message ids.
    let mode_options: Vec<_> = properties["mode"]
        .schema
        .enum_options
        .iter()
        .map(|option| (option.key.as_str(), option.message_id.as_str()))
        .collect();
    assert_eq!(
        mode_options,
        [
            ("hsl", "mondrian.effect.qualifier.mode.hsl"),
            (
                "three_dimensional",
                "mondrian.effect.qualifier.mode.three_dimensional"
            ),
        ]
    );
    assert_eq!(
        properties["samples"].schema.value_type,
        PropertyValueType::QualifierSamples
    );
    assert!(!properties["samples"].schema.is_animatable);
    assert_eq!(
        properties["matte_preview"].schema.cache_impact,
        mondrian_core::automation::ParameterCacheImpact::Topology
    );

    // New Boolean rows evaluate at exact time and are animatable.
    for (name, default) in [
        ("use_hue", true),
        ("use_saturation", true),
        ("use_luminance", true),
        ("garbage_matte_invert", false),
    ] {
        let schema = &properties[name].schema;
        assert_eq!(schema.value_type, PropertyValueType::Bool, "{name}");
        assert_eq!(schema.default_value, PropertyValue::Bool(default), "{name}");
        assert!(schema.is_animatable, "{name}");
        assert!(schema.numeric.is_none());
    }

    // New Float rows: exact defaults, hard ranges, steps and units.
    for (name, default, min, max, step, unit) in [
        (
            "black_clip",
            0.0_f64,
            0.0_f64,
            100.0_f64,
            1.0_f64,
            ParameterUnit::Unitless,
        ),
        (
            "pre_filter",
            0.0_f64,
            0.0_f64,
            1.0_f64,
            0.01_f64,
            ParameterUnit::Unitless,
        ),
        (
            "post_filter",
            0.0_f64,
            0.0_f64,
            1.0_f64,
            0.01_f64,
            ParameterUnit::Unitless,
        ),
        (
            "white_clip",
            100.0,
            0.0,
            100.0,
            1.0,
            ParameterUnit::Unitless,
        ),
        (
            "in_out_ratio",
            0.0,
            -100.0,
            100.0,
            1.0,
            ParameterUnit::Unitless,
        ),
        ("morph_radius", 0.0, 0.0, 8.0, 0.1, ParameterUnit::Pixels),
        ("shadow", 1.0, 0.0, 2.0, 0.01, ParameterUnit::Unitless),
        ("midtone", 1.0, 0.0, 2.0, 0.01, ParameterUnit::Unitless),
        ("highlight", 1.0, 0.0, 2.0, 0.01, ParameterUnit::Unitless),
        (
            "garbage_matte_softness",
            0.35,
            0.0,
            1.0,
            0.01,
            ParameterUnit::Unitless,
        ),
        (
            "garbage_matte_width",
            0.75,
            0.0,
            2.0,
            0.01,
            ParameterUnit::Unitless,
        ),
        (
            "garbage_matte_height",
            0.75,
            0.0,
            2.0,
            0.01,
            ParameterUnit::Unitless,
        ),
        (
            "garbage_matte_rotation",
            0.0,
            -180.0,
            180.0,
            1.0,
            ParameterUnit::Degrees,
        ),
    ] {
        let schema = &properties[name].schema;
        assert_eq!(schema.value_type, PropertyValueType::Float, "{name}");
        assert_eq!(
            schema.default_value,
            PropertyValue::Float(default as f32),
            "{name}"
        );
        assert!(schema.is_animatable, "{name}");
        assert_eq!(schema.unit, unit, "{name}");
        let numeric = schema.numeric.as_ref().expect("bounded numeric contract");
        let contract = numeric.first().expect("single scalar contract");
        assert_eq!(contract.hard_range.min, min, "{name}");
        assert_eq!(contract.hard_range.max, max, "{name}");
        assert_eq!(contract.step, Some(step), "{name}");
    }
    let iterations = &properties["morph_iterations"].schema;
    assert_eq!(iterations.value_type, PropertyValueType::Int);
    assert_eq!(iterations.default_value, PropertyValue::Int(1));
    assert!(iterations.is_animatable);
    assert_eq!(iterations.unit, ParameterUnit::Unitless);
    let iterations_numeric = iterations.numeric.as_ref().expect("integer contract");
    assert_eq!(iterations_numeric[0].hard_range.min, 1.0);
    assert_eq!(iterations_numeric[0].hard_range.max, 4.0);
    assert_eq!(iterations_numeric[0].step, Some(1.0));

    let center = &properties["garbage_matte_center"].schema;
    assert_eq!(center.value_type, PropertyValueType::Vec2);
    assert_eq!(
        center.default_value,
        PropertyValue::Vec2(glam::Vec2::new(0.5, 0.5))
    );
    assert!(center.is_animatable);
    assert_eq!(center.unit, ParameterUnit::Unitless);
    let center_numeric = center.numeric.as_ref().expect("vec2 range contract");
    assert_eq!(center_numeric[0].hard_range.min, 0.0);
    assert_eq!(center_numeric[0].hard_range.max, 1.0);
    assert_eq!(center_numeric[0].step, None);

    // Shared zeros and counts: no fake placeholder rows exist.
    assert_eq!(
        properties["clean_black"].schema.numeric.as_ref().unwrap()[0].hard_range.max,
        0.49
    );
    assert_eq!(
        properties["clean_white"].schema.numeric.as_ref().unwrap()[0].hard_range.max,
        0.49
    );
    assert_eq!(
        properties["denoise_radius"].schema.value_type,
        PropertyValueType::Int
    );
    assert_eq!(
        properties["denoise_radius"].schema.numeric.as_ref().unwrap()[0].hard_range.max,
        4.0
    );
    assert_eq!(
        properties["denoise_radius"].schema.unit,
        ParameterUnit::Pixels
    );
    assert_eq!(properties["hue_center"].schema.unit, ParameterUnit::Degrees);
}

#[test]
fn fresh_default_builds_typed_qualifier_keyer_graph_with_tag_202_cost8_and_preview() {
    let effect = fresh(&[]);
    let graph = built_graph(&effect);
    let keyers = built_keyers(&graph);
    assert_eq!(keyers.len(), 1, "exactly one QualifierKeyer producer");
    let op = graph_ops(&graph)
        .into_iter()
        .find(|op| matches!(op, EffectRenderOp::QualifierKeyer { .. }))
        .expect("QualifierKeyer op");
    let fingerprint = *keyers[0].semantic_fingerprint();
    assert_ne!(fingerprint, [0; 32]);
    assert!(
        graph_ops(&graph)
            .iter()
            .all(|op| !matches!(op, EffectRenderOp::Qualifier { .. })),
        "fresh bag must never emit the legacy Qualifier op"
    );
    assert_eq!(shape_tag(op), 202);
    assert_eq!(op_hash_bytes(op)[0], 202, "hash tag 202");
    assert_eq!(op.estimated_cost(), 8);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(op), 1);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(op),
        1
    );
    assert_eq!(
        crate::adjustment::render_op_tile_scratch_bytes(op, 16, 9),
        0
    );
    assert!(crate::gpu_pipeline::spatial_pass_for(op).is_none());
    assert_eq!(
        crate::execution::effect_render_op_name(op),
        "qualifier_keyer"
    );
    assert_eq!(crate::gpu_plan::operation_name(op), "qualifier_keyer");
    assert_eq!(
        crate::temporal_execution::render_op_name(op),
        "qualifier_keyer"
    );
    // 202 was free; legacy tag 14 stays untouched.
    for consumed in [1u8, 14, 188, 189, 195, 196, 197, 198, 199, 200, 201] {
        assert_ne!(op_hash_bytes(op)[0], consumed);
    }
    assert!(matches!(
        crate::gpu_plan::lower_point_op(crate::EffectGraphNodeId(0), op)
            .expect_err("HSL selection cannot be a point operation"),
        crate::EffectGpuPlanBlocker::UnsupportedOperation { op: "qualifier_keyer", .. }
    ));
    let node = graph
        .nodes
        .iter()
        .find(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::QualifierKeyer { .. }, .. }
            )
        })
        .expect("QualifierKeyer graph node");
    assert_eq!(
        crate::heterogeneous_execution::cpu_node_scratch_frames(node).expect("scratch accounting"),
        1
    );

    let compiled = compile_clip_effect_graph(
        std::slice::from_ref(&effect),
        &[],
        tt(0),
        TEST_WORKING_SPACE,
    )
    .expect("compile fresh default");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    assert!(!compiled.requires_primary_temporal_execution());
    assert!(compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Cpu,
            EffectWorkingPrecision::Float32
        )
        .is_ok());
    compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32,
        )
        .expect("fresh typed keyer admits the device");
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
    assert!(matches!(pipeline.stages(),[crate::EffectGpuStage::Spatial{
        pass:crate::EffectGpuSpatialPass::KeyMatte{
            producer:crate::GpuMatteSelection::QualifierKeyer(k),
            feather:None, invert:false
        }, ..
    }] if !k.matte_preview() && k.gpu_pass_count()==1));
    assert!(crate::GpuMatteSelection::for_graph_op(
        op,
        crate::EffectColorDomainContract::SCENE_LINEAR
    )
    .is_none());
    assert!(
        crate::lower_effect_graph_to_gpu_plan(&compiled).is_err(),
        "the point-only plan cannot lower a typed selection branch"
    );
    assert!(
        crate::apply_compiled_effect_graph(&[0u8; 4], 1, 1, &compiled, 0).is_err(),
        "compiled U8 route refuses the Float32 op"
    );
    // Raw RGBA8 op arm refuses with the op name and requires_float32, without
    // touching the destination.
    let mut u8_buffer = vec![37_u8; 4];
    match crate::adjustment::apply_render_op(&mut u8_buffer, 1, 1, op, 0)
        .expect_err("fresh HSL Keyer must refuse RGBA8")
    {
        crate::EffectExecutionError::InvalidRenderParameter { op, parameter } => {
            assert_eq!(op, "qualifier_keyer");
            assert_eq!(parameter, "requires_float32");
        }
        other => panic!("unexpected U8 error: {other:?}"),
    }
    assert_eq!(u8_buffer, vec![37_u8; 4]);

    // The fresh branch keeps full-frame support while the old one expands by its halo.
    let contract = compiled.stage_bindings()[0].contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
    assert_eq!(contract.determinism, EffectDeterminism::Deterministic);
    assert_eq!(
        contract.temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(contract.topology, EffectGraphTopology::GeneralDag);
    assert_eq!(
        contract.resource_lifetime,
        crate::EffectResourceLifetime::Frame
    );
    let definition = effect_definition(&EffectType::Qualifier).expect("definition");
    assert_eq!(
        definition.execution_contract().execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "definition envelope keeps both backends for the legacy dialect"
    );
    assert_eq!(
        definition.execution_contract().roi_propagation,
        EffectRoiPropagation::FullFrame
    );

    // The fresh default keys green out and retains every other colour.
    let input = [
        [0.0, 1.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0, 0.5],
        [0.2, 0.5, 0.3, 0.0],
    ];
    let output = run_frame(&effect, &input, 4, 1);
    assert_eq!(output[0][3], 0.0, "fresh default removes green");
    assert_eq!(output[1][3], 1.0, "fresh default keeps red");
    assert_eq!(
        output[2][3], 0.5,
        "retained coverage multiplies existing alpha"
    );
    assert_eq!(output[3][3], 0.0, "zero coverage stays transparent");
    assert_eq!(&output[0][..3], &input[0][..3], "Mask keeps source RGB");
    assert_eq!(&output[1][..3], &input[1][..3]);

    // Matte preview is the final matte, opaque gray, and must not re-invert.
    let preview = fresh(&[("matte_preview", PropertyValue::Bool(true))]);
    let preview_graph = built_graph(&preview);
    assert!(preview_graph.nodes.iter().any(|node| matches!(
        &node.kind,
        EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::MattePreview { invert: false },
            ..
        }
    )));
    let preview_output = run_frame(&preview, &input, 4, 1);
    assert_eq!(preview_output[0], [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(preview_output[1], [1.0, 1.0, 1.0, 1.0]);
    assert!(preview_output
        .iter()
        .all(|pixel| pixel[0] == pixel[1] && pixel[1] == pixel[2] && pixel[3] == 1.0));
}

#[test]
fn frozen_legacy_19_key_bag_keeps_hash_14_shape_15_gpu_lane_and_old_pixels() {
    let legacy = legacy_node();
    assert_eq!(legacy.properties.iter().count(), 19);
    assert_eq!(
        qualifier_keyer_dialect(&legacy).expect("legacy dialect"),
        QualifierKeyerDialect::Legacy
    );
    let graph = built_graph(&legacy);
    assert!(built_keyers(&graph).is_empty());
    let op = graph_ops(&graph)
        .into_iter()
        .find(|op| matches!(op, EffectRenderOp::Qualifier { .. }))
        .expect("legacy Qualifier op");
    assert_eq!(shape_tag(op), 15, "legacy shape tag 15");
    assert_eq!(op_hash_bytes(op)[0], 14, "legacy hash tag 14");
    assert!(matches!(
        &op,
        EffectRenderOp::Qualifier { qualifier }
            if qualifier.semantic_fingerprint() != &[0; 32]
    ));
    // Legacy cost formula stays `4 + denoise_radius + input_halo`.
    assert_eq!(op.estimated_cost(), 4);
    let compiled = compile_clip_effect_graph(
        std::slice::from_ref(&legacy),
        &[],
        tt(0),
        TEST_WORKING_SPACE,
    )
    .expect("compile legacy Qualifier");
    assert!(compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        )
        .is_ok());
    let contract = compiled.stage_bindings()[0].contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "legacy keeps the GPU-admitted qualifier lane"
    );
    assert_eq!(
        contract.roi_propagation,
        EffectRoiPropagation::Expand { horizontal_pixels: 0, vertical_pixels: 0 }
    );
    assert_eq!(contract.topology, EffectGraphTopology::GeneralDag);

    // Old pixels: default legacy invert=false and the old smoothstep clean
    // mapping keep the selected green range and key red.
    let input = [
        [0.0, 1.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 0.5],
        [1.0, 0.0, 0.0, 0.25],
    ];
    let output = run_frame(&legacy, &input, 4, 1);
    assert!(output[0][3] > 0.99, "legacy default keeps green");
    assert!(output[1][3] < 0.01, "legacy default keys red");
    assert!(output[2][3] > 0.49 && output[2][3] < 0.51);
    assert!(output[3][3] < 0.01);
    // Legacy invert is applied at the Mask, exactly as before.
    let legacy_invert = with_legacy_static(&legacy, "invert", PropertyValue::Bool(true));
    let inverted = run_frame(&legacy_invert, &input, 4, 1);
    assert!(inverted[0][3] < 0.01);
    assert!(inverted[1][3] > 0.99);
    let invert_graph = built_graph(&legacy_invert);
    assert!(invert_graph
        .nodes
        .iter()
        .any(|node| matches!(&node.kind, EffectGraphNodeKind::Mask { invert: true, .. })));
    // Legacy matte preview keeps its own invert at MattePreview.
    let legacy_preview = with_legacy_static(&legacy, "matte_preview", PropertyValue::Bool(true));
    let preview_graph = built_graph(&legacy_preview);
    assert!(preview_graph.nodes.iter().any(|node| matches!(
        &node.kind,
        EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::MattePreview { invert: false },
            ..
        }
    )));
    let inverted_preview = with_legacy_static(&legacy_preview, "invert", PropertyValue::Bool(true));
    assert!(
        built_graph(&inverted_preview).nodes.iter().any(|node| matches!(
            &node.kind,
            EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::MattePreview { invert: true },
                ..
            }
        ))
    );

    // Legacy round trips as 19 keys and rebuilds to the same old signature.
    let wire = serde_json::to_vec(&legacy).expect("serialize legacy");
    let reopened: EffectNode = serde_json::from_slice(&wire).expect("reopen legacy");
    assert_eq!(reopened.properties.iter().count(), 19);
    assert_eq!(signature(&reopened), signature(&legacy));
    assert_eq!(run_frame(&reopened, &input, 4, 1), output);
}

fn with_legacy_static(effect: &EffectNode, parameter: &str, value: PropertyValue) -> EffectNode {
    let mut copy = effect.clone();
    copy.set_static_value_by_parameter(&parameter_id(parameter), value)
        .unwrap_or_else(|error| panic!("set legacy {parameter}: {error:?}"));
    copy
}

#[test]
fn mixed_partial_missing_unknown_and_stale_bags_fail_closed() {
    let base = fresh(&[]);
    let stage_a_base = stage_a(&[]);
    // Missing any fresh property is a partial bag, never silently repaired.
    for parameter in [
        "use_hue",
        "black_clip",
        "morph_operation",
        "garbage_matte_rotation",
        "pre_filter",
        "post_filter",
        "invert",
        "blur_radius",
    ] {
        let partial = remove_parameter(&base, parameter);
        let error =
            build_effect_render_graph(std::slice::from_ref(&partial), tt(0), TEST_WORKING_SPACE)
                .expect_err("partial fresh bag must fail");
        assert_invalid_author(&error, parameter);
    }
    assert_build_invalid(&remove_parameter(&base, "use_hue"), "missing:");
    // A 40-key bag with exactly one of the two filters is partial: removing
    // either filter from the fresh bag must fail naming the missing one.
    assert_build_invalid(
        &remove_parameter(&base, "pre_filter"),
        "missing: [\"mondrian.effect.builtin.qualifier.pre_filter\"]",
    );
    assert_build_invalid(
        &remove_parameter(&base, "post_filter"),
        "missing: [\"mondrian.effect.builtin.qualifier.post_filter\"]",
    );

    // The frozen 39-key Stage-A fresh bag is exact: no filter key at all is a
    // recognized Stage-A dialect (absent filters read 0.0), but removing any
    // Stage-A row is still a partial bag and fails closed.
    assert_eq!(
        qualifier_keyer_dialect(&stage_a_base).expect("Stage-A dialect"),
        QualifierKeyerDialect::HslKeyer
    );
    built_graph(&stage_a_base);
    for parameter in ["use_hue", "blur_radius", "morph_operation", "invert"] {
        let partial = remove_parameter(&stage_a_base, parameter);
        let error =
            build_effect_render_graph(std::slice::from_ref(&partial), tt(0), TEST_WORKING_SPACE)
                .expect_err("partial Stage-A bag must fail");
        assert_invalid_author(&error, "HSL Keyer must carry exactly");
        assert_invalid_author(&error, parameter);
    }

    // A partial legacy bag is rejected against the frozen 19-key contract.
    let legacy = legacy_node();
    for parameter in ["hue_center", "samples", "invert", "matte_preview"] {
        let partial = remove_parameter(&legacy, parameter);
        let error =
            build_effect_render_graph(std::slice::from_ref(&partial), tt(0), TEST_WORKING_SPACE)
                .expect_err("partial legacy bag must fail");
        assert_invalid_author(&error, "legacy Qualifier must carry exactly");
        assert_invalid_author(&error, parameter);
    }
    let bare = EffectNode::new(EffectType::Qualifier);
    let error = build_effect_render_graph(std::slice::from_ref(&bare), tt(0), TEST_WORKING_SPACE)
        .expect_err("empty bag must fail");
    assert_invalid_author(&error, "legacy Qualifier must carry exactly");

    // A legacy bag plus one fresh key looks like a partial fresh bag and is
    // rejected; it never falls back to the legacy path.
    let mut legacy_plus_new = legacy.clone();
    for (_, property) in fresh(&[]).properties.iter() {
        if property.descriptor.parameter_id() == &parameter_id("use_hue") {
            legacy_plus_new.properties.upsert(property.clone());
        }
    }
    let error = build_effect_render_graph(
        std::slice::from_ref(&legacy_plus_new),
        tt(0),
        TEST_WORKING_SPACE,
    )
    .expect_err("mixed legacy/fresh bag must fail");
    assert_invalid_author(&error, "HSL Keyer must carry exactly");
    assert_invalid_author(&error, "use_saturation");

    // Legacy keys plus only a Stage-B filter are still a partial fresh bag,
    // never a legacy node that stores an inert filter.
    let mut legacy_plus_filter = legacy.clone();
    for (_, property) in fresh(&[]).properties.iter() {
        if property.descriptor.parameter_id() == &parameter_id("pre_filter") {
            legacy_plus_filter.properties.upsert(property.clone());
        }
    }
    let error = build_effect_render_graph(
        std::slice::from_ref(&legacy_plus_filter),
        tt(0),
        TEST_WORKING_SPACE,
    )
    .expect_err("legacy bag plus one filter must fail");
    assert_invalid_author(&error, "HSL Keyer must carry exactly");
    assert_invalid_author(&error, "use_saturation");

    // Unknown keys fail in both dialects.
    assert_build_invalid(&with_unknown_property(&base), "unexpected");
    assert_build_invalid(&with_unknown_property(&legacy), "unexpected");
    assert_build_invalid(&with_unknown_property(&stage_a_base), "unexpected");

    // Duplicate stable identities fail even when an authoring path differs.
    // Effect identity validation catches them before graph classification;
    // both layers fail closed and the error names the duplicated parameter.
    for (bag, parameter) in [
        (&base, "use_hue"),
        (&base, "pre_filter"),
        (&stage_a_base, "use_hue"),
    ] {
        let duplicated = with_duplicate_property(bag, parameter);
        let error =
            build_effect_render_graph(std::slice::from_ref(&duplicated), tt(0), TEST_WORKING_SPACE)
                .expect_err("duplicate parameter identity must fail");
        let reason = format!("{error:?}");
        assert!(reason.contains("duplicate"), "{reason}");
        assert!(reason.contains(parameter), "{reason}");
    }

    // Stale shared descriptors fail: the fresh invert must not carry the old
    // default, and the legacy blur_radius must not carry the widened range.
    let mut stale_fresh = base.clone();
    for (_, property) in legacy_qualifier_properties().iter() {
        if property.descriptor.parameter_id() == &parameter_id("invert") {
            stale_fresh.properties.upsert(property.clone());
        }
    }
    assert_build_invalid(&stale_fresh, "schema differs");
    assert_build_invalid(&stale_fresh, "invert");

    let mut stale_legacy = legacy.clone();
    for (_, property) in fresh(&[]).properties.iter() {
        if property.descriptor.parameter_id() == &parameter_id("blur_radius") {
            stale_legacy.properties.upsert(property.clone());
        }
    }
    assert_build_invalid(&stale_legacy, "schema differs");
    assert_build_invalid(&stale_legacy, "blur_radius");

    // Stage-B filter descriptors are bound to the fresh schema as well.
    let mut stale_filter = base.clone();
    let mut stale_pre = stale_filter
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &parameter_id("pre_filter"))
        .map(|(_, property)| property.clone())
        .expect("fresh pre_filter");
    stale_pre.descriptor.schema.default_value = PropertyValue::Float(0.5);
    stale_filter.properties.upsert(stale_pre);
    assert_build_invalid(&stale_filter, "schema differs");
    assert_build_invalid(&stale_filter, "pre_filter");

    // Prepared schema validation agrees and accepts the exact fresh/legacy bags.
    let definition = effect_definition(&EffectType::Qualifier).expect("Qualifier definition");
    crate::prepared::validate_effect_schema_in_project(&base, &definition, None)
        .expect("fresh 41-key bag validates");
    crate::prepared::validate_effect_schema_in_project(&stage_a_base, &definition, None)
        .expect("frozen 39-key Stage-A bag validates");
    crate::prepared::validate_effect_schema_in_project(&legacy, &definition, None)
        .expect("frozen legacy 19-key bag validates");
    let error = crate::prepared::validate_effect_schema_in_project(
        &remove_parameter(&base, "use_hue"),
        &definition,
        None,
    )
    .expect_err("partial fresh bag must fail prepared validation");
    assert_invalid_author(&error, "use_hue");
    let error = crate::prepared::validate_effect_schema_in_project(
        &remove_parameter(&base, "post_filter"),
        &definition,
        None,
    )
    .expect_err("40-key filter bag must fail prepared validation");
    assert_invalid_author(&error, "post_filter");
    let error = crate::prepared::validate_effect_schema_in_project(
        &with_unknown_property(&legacy),
        &definition,
        None,
    )
    .expect_err("unknown legacy key must fail prepared validation");
    assert_invalid_author(&error, "unexpected");
    let error =
        crate::prepared::validate_effect_schema_in_project(&legacy_plus_new, &definition, None)
            .expect_err("mixed bag must fail prepared validation");
    assert_invalid_author(&error, "HSL Keyer must carry exactly");
}

#[test]
fn malformed_values_and_unknown_enum_keys_fail_closed_naming_the_parameter() {
    let base = fresh(&[]);
    let cases: Vec<(&str, serde_json::Value, &str)> = vec![
        ("use_hue", serde_json::json!({"Int": 1}), "use_hue"),
        (
            "use_saturation",
            serde_json::json!({"Float": 1.0}),
            "use_saturation",
        ),
        ("pre_filter", serde_json::json!({"Int": 1}), "pre_filter"),
        (
            "post_filter",
            serde_json::json!({"Bool": true}),
            "post_filter",
        ),
        (
            "pre_filter",
            serde_json::json!({"Float": 1.01}),
            "pre_filter",
        ),
        (
            "pre_filter",
            serde_json::json!({"Float": -0.01}),
            "pre_filter",
        ),
        (
            "post_filter",
            serde_json::json!({"Float": 2.0}),
            "post_filter",
        ),
        (
            "post_filter",
            serde_json::json!({"Float": -1.0}),
            "post_filter",
        ),
        (
            "black_clip",
            serde_json::json!({"Float": 100.1}),
            "black_clip",
        ),
        (
            "black_clip",
            serde_json::json!({"Float": -0.1}),
            "black_clip",
        ),
        (
            "white_clip",
            serde_json::json!({"Float": 100.1}),
            "white_clip",
        ),
        (
            "in_out_ratio",
            serde_json::json!({"Float": 100.1}),
            "in_out_ratio",
        ),
        (
            "in_out_ratio",
            serde_json::json!({"Float": -100.1}),
            "in_out_ratio",
        ),
        (
            "morph_operation",
            serde_json::json!({"Enum": "unknown"}),
            "morph_operation",
        ),
        (
            "morph_operation",
            serde_json::json!({"Float": 1.0}),
            "morph_operation",
        ),
        (
            "morph_shape",
            serde_json::json!({"Enum": "unknown"}),
            "morph_shape",
        ),
        (
            "morph_radius",
            serde_json::json!({"Float": 8.1}),
            "morph_radius",
        ),
        (
            "morph_radius",
            serde_json::json!({"Float": -0.1}),
            "morph_radius",
        ),
        (
            "morph_iterations",
            serde_json::json!({"Int": 0}),
            "morph_iterations",
        ),
        (
            "morph_iterations",
            serde_json::json!({"Int": 5}),
            "morph_iterations",
        ),
        (
            "morph_iterations",
            serde_json::json!({"Float": 1.0}),
            "morph_iterations",
        ),
        ("shadow", serde_json::json!({"Float": 2.1}), "shadow"),
        ("midtone", serde_json::json!({"Float": -0.01}), "midtone"),
        ("highlight", serde_json::json!({"Float": 2.1}), "highlight"),
        (
            "garbage_matte_shape",
            serde_json::json!({"Enum": "unknown"}),
            "garbage_matte_shape",
        ),
        (
            "garbage_matte_shape",
            serde_json::json!({"Bool": true}),
            "garbage_matte_shape",
        ),
        (
            "garbage_matte_softness",
            serde_json::json!({"Float": 1.1}),
            "garbage_matte_softness",
        ),
        (
            "garbage_matte_invert",
            serde_json::json!({"Int": 1}),
            "garbage_matte_invert",
        ),
        (
            "garbage_matte_center",
            serde_json::json!({"Vec2": [1.1, 0.5]}),
            "garbage_matte_center",
        ),
        (
            "garbage_matte_center",
            serde_json::json!({"Vec2": [0.5, -0.1]}),
            "garbage_matte_center",
        ),
        (
            "garbage_matte_center",
            serde_json::json!({"Float": 0.5}),
            "garbage_matte_center",
        ),
        (
            "garbage_matte_width",
            serde_json::json!({"Float": 2.1}),
            "garbage_matte_width",
        ),
        (
            "garbage_matte_height",
            serde_json::json!({"Float": -0.1}),
            "garbage_matte_height",
        ),
        (
            "garbage_matte_rotation",
            serde_json::json!({"Float": 181.0}),
            "garbage_matte_rotation",
        ),
        (
            "garbage_matte_rotation",
            serde_json::json!({"Float": -181.0}),
            "garbage_matte_rotation",
        ),
        (
            "blur_radius",
            serde_json::json!({"Float": 2000.1}),
            "blur_radius",
        ),
        (
            "blur_radius",
            serde_json::json!({"Float": -0.1}),
            "blur_radius",
        ),
        (
            "clean_black",
            serde_json::json!({"Float": 0.5}),
            "clean_black",
        ),
        (
            "clean_white",
            serde_json::json!({"Float": 0.5}),
            "clean_white",
        ),
        (
            "denoise_radius",
            serde_json::json!({"Int": 5}),
            "denoise_radius",
        ),
        (
            "denoise_radius",
            serde_json::json!({"Int": -1}),
            "denoise_radius",
        ),
        ("mode", serde_json::json!({"Enum": "unknown"}), "mode"),
        ("invert", serde_json::json!({"Float": 1.0}), "invert"),
        (
            "hue_center",
            serde_json::json!({"Float": 361.0}),
            "hue_center",
        ),
        ("samples", serde_json::json!({"Float": 0.0}), "samples"),
        (
            "samples",
            serde_json::json!({"QualifierSamples": [{"rgb": [0.0, 0.0, 0.0], "operation": "exclude"}]}),
            "samples",
        ),
    ];
    for (parameter, replacement, expected) in cases {
        let tampered = replace_static(&base, parameter, replacement);
        let error =
            build_effect_render_graph(std::slice::from_ref(&tampered), tt(0), TEST_WORKING_SPACE)
                .expect_err("malformed fresh control must fail closed");
        let reason = match &error {
            EffectGraphBuildError::InvalidAuthorState { reason, .. } => reason.clone(),
            other => panic!("expected InvalidAuthorState, got {other:?}"),
        };
        assert!(
            reason.contains(expected),
            "reason {reason:?} should identify {expected}"
        );
    }
    // Invalid samples only matter for the active 3D selection: under HSL they
    // are stored/hashed but still rejected when the bag itself is malformed.
    let tampered = replace_static(
        &fresh(&[("mode", PropertyValue::Enum("three_dimensional".to_owned()))]),
        "samples",
        serde_json::json!({"QualifierSamples": []}),
    );
    let error =
        build_effect_render_graph(std::slice::from_ref(&tampered), tt(0), TEST_WORKING_SPACE)
            .expect_err("empty 3D samples must fail");
    assert_invalid_author(&error, "samples");
    assert_build_invalid(&tampered, "sample");
}

#[test]
fn serialization_round_trip_and_animation_retarget_op_fingerprint_and_pixels_at_exact_times() {
    let samples = mondrian_core::automation::QualifierSampleSet::new(vec![
        mondrian_core::automation::QualifierSample::new(
            [0.0, 1.0, 0.0],
            mondrian_core::automation::QualifierSampleOperation::Include,
        ),
        mondrian_core::automation::QualifierSample::new(
            [1.0, 0.0, 0.0],
            mondrian_core::automation::QualifierSampleOperation::Exclude,
        ),
    ])
    .expect("samples");
    let effect = fresh(&[
        ("samples", PropertyValue::QualifierSamples(samples.clone())),
        ("mode", PropertyValue::Enum("three_dimensional".to_owned())),
        ("three_d_tolerance", PropertyValue::Float(0.2)),
        ("three_d_softness", PropertyValue::Float(0.15)),
        ("pre_filter", PropertyValue::Float(0.35)),
        ("morph_operation", PropertyValue::Enum("grow".to_owned())),
        ("morph_shape", PropertyValue::Enum("diamond".to_owned())),
        ("morph_radius", PropertyValue::Float(1.5)),
        ("morph_iterations", PropertyValue::Int(2)),
        (
            "garbage_matte_shape",
            PropertyValue::Enum("ellipse".to_owned()),
        ),
        (
            "garbage_matte_center",
            PropertyValue::Vec2(glam::Vec2::new(0.4, 0.6)),
        ),
        ("blur_radius", PropertyValue::Float(4.0)),
        ("post_filter", PropertyValue::Float(0.25)),
    ]);
    let wire = serde_json::to_vec(&effect).expect("serialize fresh Qualifier");
    let decoded: EffectNode = serde_json::from_slice(&wire).expect("deserialize fresh Qualifier");
    assert_eq!(decoded, effect);
    assert_eq!(
        qualifier_keyer_dialect(&decoded).expect("dialect"),
        QualifierKeyerDialect::HslKeyer
    );
    let rebuilt =
        build_effect_render_graph(std::slice::from_ref(&decoded), tt(0), TEST_WORKING_SPACE)
            .expect("rebuild fresh graph");
    let rebuilt_keyer = built_keyers(&rebuilt)[0].clone();
    let original_keyer = built_keyers(&built_graph(&effect))[0].clone();
    assert_eq!(
        rebuilt_keyer.semantic_fingerprint(),
        original_keyer.semantic_fingerprint()
    );
    assert_eq!(signature(&decoded), signature(&effect));
    // The prepared keyer evaluates the authored controls, samples included.
    assert_eq!(rebuilt_keyer.mode(), crate::QualifierMode::ThreeDimensional);
    assert_eq!(rebuilt_keyer.samples().len(), 2);
    assert_eq!(
        rebuilt_keyer.morph_operation(),
        QualifierMorphOperation::Grow
    );
    assert_eq!(rebuilt_keyer.morph_shape(), QualifierMorphShape::Diamond);
    assert_eq!(rebuilt_keyer.morph_radius(), 1.5);
    assert_eq!(rebuilt_keyer.morph_iterations(), 2);
    assert_eq!(rebuilt_keyer.blur_radius(), 4.0);
    assert_eq!(rebuilt_keyer.pre_filter(), 0.35);
    assert_eq!(rebuilt_keyer.post_filter(), 0.25);
    assert_eq!(
        rebuilt_keyer.garbage_matte_shape(),
        QualifierGarbageMatteShape::Ellipse
    );
    assert_eq!(rebuilt_keyer.garbage_matte_center(), [0.4, 0.6]);
    assert_eq!(rebuilt_keyer.garbage_matte_extent(), [0.75, 0.75]);
    let prepared_by_parameters =
        crate::qualifier_keyer_parameters(&effect, tt(0), TEST_WORKING_SPACE).expect("parameters");
    assert_eq!(
        prepared_by_parameters.semantic_fingerprint(),
        original_keyer.semantic_fingerprint()
    );
    assert!(original_keyer.retained_bytes_estimate() > 0);
    assert_eq!(original_keyer.estimated_cost(), 8);

    // Animated numeric control: in_out_ratio ramps 0 -> 100 over ten frames.
    // A partial-hue pixel starts around matte 0.5 and is expanded at t=5/t=10.
    let mut animated = fresh(&[]);
    let ratio_path = parameter_path("in_out_ratio");
    animated
        .properties
        .set_keyframe(
            &ratio_path,
            Keyframe::linear(tt(0), PropertyValue::Float(0.0)),
        )
        .expect("ratio start");
    animated
        .properties
        .set_keyframe(
            &ratio_path,
            Keyframe::linear(tt(10), PropertyValue::Float(100.0)),
        )
        .expect("ratio end");
    let partial = [0.0_f32, 0.8, 0.666, 1.0];
    let frames = [tt(0), tt(5), tt(10)];
    let ratios: Vec<f32> = frames
        .iter()
        .map(|time| {
            built_keyers(
                &build_effect_render_graph(
                    std::slice::from_ref(&animated),
                    *time,
                    TEST_WORKING_SPACE,
                )
                .expect("animated graph"),
            )[0]
            .in_out_ratio()
        })
        .collect();
    assert_eq!(ratios, [0.0, 50.0, 100.0]);
    let outputs: Vec<_> = frames
        .iter()
        .map(|time| run_frame_at(&animated, &[partial], 1, 1, *time))
        .collect();
    assert!(
        outputs[0][0][3] > 0.2 && outputs[0][0][3] < 0.8,
        "default ratio keeps midtone"
    );
    assert!(
        outputs[1][0][3] > outputs[0][0][3],
        "ratio 50 expands midtone"
    );
    assert_eq!(outputs[2][0][3], 1.0, "ratio 100 expands to white");
    let signatures: Vec<_> = frames.iter().map(|time| signature_at(&animated, *time)).collect();
    assert_ne!(signatures[0], signatures[1]);
    assert_ne!(signatures[1], signatures[2]);

    // Animated Boolean with Hold semantics: use_hue true at t=0, false at t=5.
    // With invert=true and all else default, red is retained while hue applies
    // and keyed once hue is disabled (saturation and luminance both pass).
    let mut animated_bool = fresh(&[]);
    for (frame, value) in [(0, true), (5, false)] {
        animated_bool
            .properties
            .set_keyframe(
                &parameter_path("use_hue"),
                Keyframe::from_preset(
                    tt(frame),
                    PropertyValue::Bool(value),
                    mondrian_core::automation::InterpolationType::Hold,
                ),
            )
            .expect("use_hue keyframe");
    }
    let red = [1.0_f32, 0.0, 0.0, 1.0];
    let at_three = run_frame_at(&animated_bool, &[red], 1, 1, tt(3));
    let at_five = run_frame_at(&animated_bool, &[red], 1, 1, tt(5));
    assert_eq!(at_three[0][3], 1.0, "use_hue still true at t=3");
    assert_eq!(at_five[0][3], 0.0, "use_hue false at t=5");
    assert_ne!(
        signature_at(&animated_bool, tt(3)),
        signature_at(&animated_bool, tt(5))
    );
    assert_eq!(
        built_keyers(
            &build_effect_render_graph(
                std::slice::from_ref(&animated_bool),
                tt(5),
                TEST_WORKING_SPACE,
            )
            .expect("graph at t=5")
        )[0]
        .use_controls(),
        [false, true, true]
    );

    // Fresh sample sets round trip under both HSL and 3D modes.
    for mode in ["hsl", "three_dimensional"] {
        let node = fresh(&[
            ("mode", PropertyValue::Enum(mode.to_owned())),
            ("samples", PropertyValue::QualifierSamples(samples.clone())),
        ]);
        let reopened: EffectNode =
            serde_json::from_slice(&serde_json::to_vec(&node).expect("serialize")).expect("reopen");
        assert_eq!(
            reopened.evaluate_parameter(&parameter_id("samples"), tt(0)),
            Some(PropertyValue::QualifierSamples(samples.clone())),
            "{mode} samples round trip"
        );
        assert_eq!(built_keyers(&built_graph(&reopened))[0].samples().len(), 2);
    }
}

#[test]
fn placement_namespacing_keeps_parameter_ids_evaluation_signature_and_pixels() {
    let unplaced = fresh(&[("shadow", PropertyValue::Float(1.4))]);
    let mut placed = unplaced.clone();
    placed.instantiate_for_clip("HSL 键控".to_owned());
    assert!(
        placed.properties.iter().all(|(stored_path, _)| !stored_path
            .starts_with("mondrian.effect.builtin.qualifier.")
            || stored_path.contains(&placed.id.to_string())),
        "clip placement must namespace authoring paths"
    );
    for parameter in LEGACY_NAMES.iter().chain(NEW_NAMES.iter()) {
        assert_eq!(
            placed
                .properties
                .iter()
                .filter(
                    |(_, property)| property.descriptor.parameter_id() == &parameter_id(parameter)
                )
                .count(),
            1,
            "placed {parameter} keeps its definition-stable identity"
        );
    }
    assert_eq!(
        qualifier_keyer_dialect(&placed).expect("placed dialect"),
        QualifierKeyerDialect::HslKeyer
    );
    let definition = effect_definition(&EffectType::Qualifier).expect("definition");
    crate::prepared::validate_effect_schema_in_project(&placed, &definition, None)
        .expect("placed fresh keyer validates");
    let placed_keyer = crate::qualifier_keyer_parameters(&placed, tt(0), TEST_WORKING_SPACE)
        .expect("placed parameters");
    let unplaced_keyer = crate::qualifier_keyer_parameters(&unplaced, tt(0), TEST_WORKING_SPACE)
        .expect("unplaced parameters");
    assert_eq!(
        placed_keyer.semantic_fingerprint(),
        unplaced_keyer.semantic_fingerprint()
    );
    assert_eq!(signature(&placed), signature(&unplaced));
    let input = [[0.0, 1.0, 0.0, 1.0], [1.0, 0.0, 0.0, 0.5]];
    assert_eq!(
        run_frame(&placed, &input, 2, 1),
        run_frame(&unplaced, &input, 2, 1)
    );

    let mut edited = placed.clone();
    edited
        .set_static_value_by_parameter(&parameter_id("shadow"), PropertyValue::Float(0.5))
        .expect("edit placed shadow");
    assert_ne!(signature(&edited), signature(&placed));
    assert_eq!(
        crate::qualifier_keyer_parameters(&edited, tt(0), TEST_WORKING_SPACE)
            .expect("edited parameters")
            .tone_controls(),
        [0.5, 1.0, 1.0]
    );

    // Placed legacy nodes keep the frozen dialect and legacy graph.
    let mut placed_legacy = legacy_node();
    placed_legacy.instantiate_for_clip("颜色选择器".to_owned());
    assert_eq!(
        qualifier_keyer_dialect(&placed_legacy).expect("placed legacy dialect"),
        QualifierKeyerDialect::Legacy
    );
    assert!(built_keyers(&built_graph(&placed_legacy)).is_empty());
    assert_eq!(signature(&placed_legacy), signature(&legacy_node()));
}

#[test]
fn cpu_graph_kernel_parity_honours_alpha_nonfinite_edges_and_checkpoint_cancellation() {
    let node = fresh(&[
        ("invert", PropertyValue::Bool(false)),
        ("blur_radius", PropertyValue::Float(2.0)),
        ("in_out_ratio", PropertyValue::Float(35.0)),
        ("morph_operation", PropertyValue::Enum("opening".to_owned())),
        ("morph_shape", PropertyValue::Enum("square".to_owned())),
        ("morph_radius", PropertyValue::Float(1.0)),
        ("denoise_radius", PropertyValue::Int(1)),
        ("shadow", PropertyValue::Float(1.25)),
        ("midtone", PropertyValue::Float(0.8)),
        ("highlight", PropertyValue::Float(1.1)),
        (
            "garbage_matte_shape",
            PropertyValue::Enum("ellipse".to_owned()),
        ),
        ("garbage_matte_softness", PropertyValue::Float(0.4)),
        (
            "garbage_matte_center",
            PropertyValue::Vec2(glam::Vec2::new(0.4, 0.45)),
        ),
        ("garbage_matte_width", PropertyValue::Float(1.2)),
        ("garbage_matte_height", PropertyValue::Float(1.1)),
        ("garbage_matte_rotation", PropertyValue::Float(27.0)),
    ]);
    let (width, height) = (9_usize, 7_usize);
    let mut pixels = Vec::with_capacity(width * height);
    for row in 0..height {
        for column in 0..width {
            let u = column as f32 / (width - 1) as f32;
            let v = row as f32 / (height - 1) as f32;
            let alpha = if (column, row) == (0, 0) {
                0.0
            } else if (column, row) == (8, 6) {
                0.35
            } else {
                (0.2 + 0.8 * u).clamp(0.0, 1.0)
            };
            let pixel = if (column, row) == (4, 3) {
                // Zero coverage hides selection-ineligible RGB from neighbours.
                [0.45, 0.2, 0.25, 0.0]
            } else if (column, row) == (7, 1) {
                // Strongly selected green with partial straight coverage; its
                // graph alpha proves source coverage is applied exactly once.
                [0.0, 0.9, 0.0, 0.6]
            } else {
                [
                    0.1 + 0.8 * u,
                    0.15 + 0.7 * (1.0 - v),
                    0.1 + 0.5 * ((u + v) * 0.5),
                    alpha,
                ]
            };
            pixels.push(pixel);
        }
    }
    let keyer = built_keyers(&built_graph(&node))[0].clone();
    let mut kernel_pixels = pixels.clone();
    crate::apply_qualifier_keyer_rgba_f32_controlled(
        &mut kernel_pixels,
        width,
        height,
        &keyer,
        &mut || Ok::<(), ()>(()),
    )
    .expect("direct kernel");
    let graph_output = run_frame(&node, &pixels, width as u32, height as u32);
    for (index, (source, graph_pixel)) in pixels.iter().zip(graph_output.iter()).enumerate() {
        // The kernel AlphaMask carries the matte and the graph Mask applies the
        // source coverage exactly once: final alpha = clamp(a) * matte.
        let matte = kernel_pixels[index][3].clamp(0.0, 1.0);
        let expected_alpha = source[3].clamp(0.0, 1.0) * matte;
        assert_eq!(graph_pixel[3], expected_alpha, "alpha parity pixel {index}");
        // The graph Mask preserves the source RGB; the direct AlphaMask output
        // writes canonical zeros.
        assert_eq!(&graph_pixel[..3], &source[..3], "mask RGB at {index}");
        assert_eq!(
            &kernel_pixels[index][..3],
            &[0.0; 3],
            "canonical kernel RGB"
        );
    }
    assert_eq!(graph_output[0][3], 0.0, "zero alpha stays transparent");
    assert_eq!(
        graph_output[3 * width + 4][3],
        0.0,
        "hidden RGB under zero alpha never leaks"
    );
    // Partial coverage multiplies the matte exactly once (straight alpha).
    assert!(graph_output[width + 7][3] > 0.0 && graph_output[width + 7][3] < 0.6);
    assert!(graph_output.iter().all(|pixel| pixel[3].is_finite()));

    // Preview parity: the graph output equals the direct kernel pixel for pixel.
    let mut preview_node = node.clone();
    preview_node
        .set_static_value_by_parameter(&parameter_id("matte_preview"), PropertyValue::Bool(true))
        .expect("enable preview");
    let mut preview_kernel = pixels.clone();
    let preview_keyer = built_keyers(&built_graph(&preview_node))[0].clone();
    crate::apply_qualifier_keyer_rgba_f32_controlled(
        &mut preview_kernel,
        width,
        height,
        &preview_keyer,
        &mut || Ok::<(), ()>(()),
    )
    .expect("preview kernel");
    let graph_preview = run_frame(&preview_node, &pixels, width as u32, height as u32);
    for (index, (graph_pixel, kernel_pixel)) in
        graph_preview.iter().zip(preview_kernel.iter()).enumerate()
    {
        // The preview branch carries `[m,m,m,m]`; the following MattePreview
        // node makes it opaque `[m,m,m,1]` without changing the matte.
        assert_eq!(
            kernel_pixel[0], kernel_pixel[3],
            "preview carrier alpha {index}"
        );
        assert_eq!(kernel_pixel[0], kernel_pixel[1]);
        assert_eq!(kernel_pixel[1], kernel_pixel[2]);
        assert_eq!(
            &graph_pixel[..3],
            &kernel_pixel[..3],
            "preview matte {index}"
        );
        assert_eq!(graph_pixel[3], 1.0, "graph preview is opaque {index}");
    }

    // Cancellation through the controlled op: entry checkpoint succeeds, the
    // second (row-band) checkpoint cancels and the error propagates.
    let op = graph_ops(&built_graph(&node))
        .into_iter()
        .find(|op| matches!(op, EffectRenderOp::QualifierKeyer { .. }))
        .expect("QualifierKeyer op")
        .clone();
    let mut working = pixels.clone();
    let mut calls = 0_usize;
    let result = crate::adjustment::apply_render_op_f32_controlled(
        &mut working,
        width as u32,
        height as u32,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut || {
            calls += 1;
            if calls >= 2 {
                Err("cancel")
            } else {
                Ok(())
            }
        },
    );
    assert!(result.is_err(), "second checkpoint must cancel the keyer");
    assert_eq!(calls, 2);

    // A non-finite RGB sample is excluded from selection/tone and forced to
    // matte 1.0 at the controlled op boundary (the public float-frame view
    // would reject non-finite input before execution). The keyer never reads
    // it, so the output matte is finite; the following Mask would apply zero
    // coverage to the zero-alpha sample and `clamp(a)` to the other.
    let default_op = graph_ops(&built_graph(&fresh(&[])))[0].clone();
    let nonfinite = vec![[f32::NAN, 0.3, 0.2, 0.0], [f32::INFINITY, 0.3, 0.2, 0.6]];
    let mut expected_nonfinite = nonfinite.clone();
    crate::apply_qualifier_keyer_rgba_f32_controlled(
        &mut expected_nonfinite,
        2,
        1,
        &built_keyers(&built_graph(&fresh(&[])))[0],
        &mut || Ok::<(), ()>(()),
    )
    .expect("nonfinite kernel");
    let mut working_nonfinite = nonfinite.clone();
    let supported = crate::adjustment::apply_render_op_f32_controlled(
        &mut working_nonfinite,
        2,
        1,
        ImageSampling::UNIT_SQUARE,
        &default_op,
        0,
        &mut || Ok::<(), ()>(()),
    )
    .expect("controlled op accepts ineligible RGB without panicking");
    assert!(supported);
    assert_eq!(working_nonfinite, expected_nonfinite);
    assert_eq!(
        working_nonfinite[0][3], 1.0,
        "ineligible sample gets the forced matte"
    );
    assert_eq!(working_nonfinite[1][3], 1.0);
    assert_eq!(&working_nonfinite[0][..3], &[0.0; 3]);
    assert!(working_nonfinite.iter().all(|pixel| pixel.iter().all(|c| c.is_finite())));
    // The public graph view still rejects non-finite frame samples before the
    // keyer runs, as it does for every effect.
    let compiled = compile_clip_effect_graph(&[fresh(&[])], &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile default keyer");
    let view = EffectFloatFrameView::new(
        EffectFrameExtent::new(2, 1),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        &nonfinite,
    );
    assert!(apply_compiled_effect_graph_rgba_f32(view, &compiled, 0).is_err());
}

#[test]
fn fresh_heterogeneous_work_keeps_the_typed_selection_and_mask_on_device() {
    use crate::{
        EffectExecutionEnvironment, EffectExecutionLane, EffectExecutionLaneId,
        EffectExecutionTransfer, EffectGraphExecutionBudget, EffectGraphExecutionRequest,
        EffectValueResidency, PreparedHeterogeneousEffectWork,
    };
    const CPU_LANE: EffectExecutionLaneId = EffectExecutionLaneId::new(1);
    const GPU_LANE: EffectExecutionLaneId = EffectExecutionLaneId::new(2);
    let environment = EffectExecutionEnvironment::new(
        Arc::from([
            EffectExecutionLane::new(
                CPU_LANE,
                EffectProcessingBackend::Cpu,
                crate::EffectWorkingPrecisions::FLOAT32,
                10,
            ),
            EffectExecutionLane::new(
                GPU_LANE,
                EffectProcessingBackend::Gpu,
                crate::EffectWorkingPrecisions::FLOAT32,
                1,
            ),
        ]),
        Arc::from([
            EffectExecutionTransfer::new(
                CPU_LANE,
                EffectWorkingPrecision::Float32,
                GPU_LANE,
                EffectWorkingPrecision::Float32,
                2,
            ),
            EffectExecutionTransfer::new(
                GPU_LANE,
                EffectWorkingPrecision::Float32,
                CPU_LANE,
                EffectWorkingPrecision::Float32,
                3,
            ),
        ]),
    )
    .expect("environment");
    let extent = EffectFrameExtent::new(3, 2);
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let request = EffectGraphExecutionRequest::new(
        extent,
        EffectValueResidency::new(CPU_LANE, format),
        EffectValueResidency::new(GPU_LANE, format),
        EffectGraphExecutionBudget::new(
            512 * 1024 * 1024,
            512 * 1024 * 1024,
            1024 * 1024 * 1024,
            128,
            256,
        ),
    );
    let nodes = [
        EffectNode::with_defaults(EffectType::GaussianBlur),
        fresh(&[]),
    ];
    let compiled = compile_clip_effect_graph(&nodes, &[], tt(0), TEST_WORKING_SPACE)
        .expect("compile fresh keyer");
    let work = PreparedHeterogeneousEffectWork::prepare(compiled, &environment, request)
        .expect("fresh keyer graph prepares for the heterogeneous runtime");
    assert_eq!(
        work.cpu_nodes().len(),
        1,
        "only the prefix blur runs on CPU"
    );
    assert_eq!(work.gpu_suffix().node_ids().len(), 2);
    assert!(work.gpu_suffix().steps().iter().any(|step| matches!(
        step,
        crate::PreparedHeterogeneousGpuStep::Dispatch(
            crate::PreparedHeterogeneousGpuDispatch::KeyMatte {
                producer: crate::GpuMatteSelection::QualifierKeyer(_),
                ..
            }
        )
    )));
}

#[test]
fn stage_a_39_bag_is_inert_filters_with_same_tag_202_while_stage_b_41_bags_are_exact_and_hashed() {
    let full = fresh(&[]);
    let stage_a_node = stage_a(&[]);
    assert_eq!(full.properties.iter().count(), 41);
    assert_eq!(stage_a_node.properties.iter().count(), 39);
    assert_eq!(
        qualifier_keyer_dialect(&stage_a_node).expect("Stage-A dialect"),
        QualifierKeyerDialect::HslKeyer
    );
    let explicit_zero = fresh(&[
        ("pre_filter", PropertyValue::Float(0.0)),
        ("post_filter", PropertyValue::Float(0.0)),
    ]);

    let input = [
        [0.5_f32, 0.5, 0.5, 1.0],
        [0.0, 1.0, 0.0, 0.75],
        [1.0, 0.0, 0.0, 0.25],
        [0.3, 0.4, 0.5, 0.0],
        [-0.25, 0.2, 0.3, 0.8],
    ];
    let stage_a_output = run_frame(&stage_a_node, &input, 5, 1);

    for node in [&stage_a_node, &full, &explicit_zero] {
        let graph = built_graph(node);
        let keyers = built_keyers(&graph);
        assert_eq!(keyers.len(), 1);
        assert_eq!(keyers[0].pre_filter(), 0.0);
        assert_eq!(keyers[0].post_filter(), 0.0);
        let op = graph_ops(&graph)
            .into_iter()
            .find(|op| matches!(op, EffectRenderOp::QualifierKeyer { .. }))
            .expect("QualifierKeyer op");
        assert_eq!(shape_tag(op), 202);
        assert_eq!(op_hash_bytes(op)[0], 202);
        assert_eq!(op.estimated_cost(), 8);
        assert_eq!(crate::adjustment::render_op_f32_scratch_frames(op), 1);
        assert_eq!(
            crate::adjustment::render_op_f32_scratch_frame_upper_bound(op),
            1
        );
        let compiled =
            compile_clip_effect_graph(std::slice::from_ref(node), &[], tt(0), TEST_WORKING_SPACE)
                .expect("compile filters-off fresh keyer");
        assert_eq!(
            compiled.stage_bindings()[0].contract().execution_modes,
            EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
        );
        assert_eq!(
            compiled.stage_bindings()[0].contract().roi_propagation,
            EffectRoiPropagation::FullFrame
        );
    }

    let stage_a_keyer = built_keyers(&built_graph(&stage_a_node))
        .into_iter()
        .next()
        .expect("Stage-A keyer");
    let full_keyer = built_keyers(&built_graph(&full)).into_iter().next().expect("full keyer");
    let zero_keyer = built_keyers(&built_graph(&explicit_zero))
        .into_iter()
        .next()
        .expect("zero keyer");
    assert_eq!(
        stage_a_keyer.semantic_fingerprint(),
        full_keyer.semantic_fingerprint(),
        "absent filters and explicit zero filters share the same semantic identity"
    );
    assert_eq!(
        stage_a_keyer.semantic_fingerprint(),
        zero_keyer.semantic_fingerprint()
    );
    assert_eq!(signature(&stage_a_node), signature(&full));
    assert_eq!(signature(&stage_a_node), signature(&explicit_zero));
    assert_eq!(run_frame(&full, &input, 5, 1), stage_a_output);
    assert_eq!(run_frame(&explicit_zero, &input, 5, 1), stage_a_output);

    // Namespacing placed Stage-A identity keeps the same fingerprint, pixels
    // and tag; no path-derived field participates in the semantic identity.
    let mut placed_stage_a = stage_a_node.clone();
    placed_stage_a.instantiate_for_clip("HSL 键控".to_owned());
    assert!(
        placed_stage_a.properties.iter().all(|(stored_path, _)| !stored_path
            .starts_with("mondrian.effect.builtin.qualifier.")
            || stored_path.contains(&placed_stage_a.id.to_string())),
        "placed Stage-A paths are namespaced"
    );
    let placed_keyer =
        crate::qualifier_keyer_parameters(&placed_stage_a, tt(0), TEST_WORKING_SPACE)
            .expect("placed Stage-A parameters");
    assert_eq!(
        placed_keyer.semantic_fingerprint(),
        stage_a_keyer.semantic_fingerprint()
    );
    assert_eq!(signature(&placed_stage_a), signature(&stage_a_node));
    assert_eq!(run_frame(&placed_stage_a, &input, 5, 1), stage_a_output);
    let definition = effect_definition(&EffectType::Qualifier).expect("Qualifier definition");
    crate::prepared::validate_effect_schema_in_project(&stage_a_node, &definition, None)
        .expect("frozen 39-key Stage-A bag validates");
    crate::prepared::validate_effect_schema_in_project(&placed_stage_a, &definition, None)
        .expect("placed frozen 39-key Stage-A bag validates");

    // A Stage-B filter participates in the fingerprint even while the other
    // filter is inert and even when the value would not change a given frame.
    for (parameter, value) in [("pre_filter", 0.5_f32), ("post_filter", 0.5)] {
        let active = fresh(&[(parameter, PropertyValue::Float(value))]);
        let active_graph = built_graph(&active);
        let active_keyer = built_keyers(&active_graph)[0].clone();
        assert_ne!(
            active_keyer.semantic_fingerprint(),
            stage_a_keyer.semantic_fingerprint(),
            "{parameter} is part of the fresh fingerprint"
        );
        assert_ne!(signature(&active), signature(&stage_a_node));
        let active_op = graph_ops(&active_graph)
            .into_iter()
            .find(|op| matches!(op, EffectRenderOp::QualifierKeyer { .. }))
            .expect("active filter op");
        assert_eq!(shape_tag(active_op), 202);
        assert_eq!(op_hash_bytes(active_op)[0], 202);
        assert_eq!(active_op.estimated_cost(), 8);
        assert_eq!(
            crate::adjustment::render_op_f32_scratch_frames(active_op),
            1
        );
    }
    let pre_only = fresh(&[("pre_filter", PropertyValue::Float(0.5))]);
    let post_only = fresh(&[("post_filter", PropertyValue::Float(0.5))]);
    assert_ne!(signature(&pre_only), signature(&post_only));
    assert_ne!(
        built_keyers(&built_graph(&pre_only))[0].semantic_fingerprint(),
        built_keyers(&built_graph(&post_only))[0].semantic_fingerprint()
    );
}

#[test]
fn stage_b_filters_animate_at_exact_times_and_change_pixels_and_fingerprints() {
    let base_parameters: [(&str, PropertyValue); 9] = [
        ("use_hue", PropertyValue::Bool(false)),
        ("use_saturation", PropertyValue::Bool(false)),
        ("use_luminance", PropertyValue::Bool(true)),
        ("luminance_low", PropertyValue::Float(0.4)),
        ("luminance_high", PropertyValue::Float(1.0)),
        ("luminance_softness", PropertyValue::Float(0.2)),
        ("invert", PropertyValue::Bool(false)),
        ("midtone", PropertyValue::Float(0.5)),
        ("pre_filter", PropertyValue::Float(0.0)),
    ];
    let mut animated = fresh(&base_parameters);
    for parameter in ["pre_filter", "post_filter"] {
        let path = parameter_path(parameter);
        animated
            .properties
            .set_keyframe(&path, Keyframe::linear(tt(0), PropertyValue::Float(0.0)))
            .unwrap_or_else(|error| panic!("{parameter} start key: {error:?}"));
        animated
            .properties
            .set_keyframe(&path, Keyframe::linear(tt(10), PropertyValue::Float(1.0)))
            .unwrap_or_else(|error| panic!("{parameter} end key: {error:?}"));
    }
    let frame = vec![
        [0.45_f32, 0.45, 0.45, 1.0],
        [0.50, 0.50, 0.50, 1.0],
        [2.0, 2.0, 2.0, 1.0],
    ];
    let frames = [tt(0), tt(5), tt(10)];
    let parameters = frames
        .iter()
        .map(|time| {
            let keyer = crate::qualifier_keyer_parameters(&animated, *time, TEST_WORKING_SPACE)
                .expect("animated keyer parameters");
            (
                keyer.pre_filter(),
                keyer.post_filter(),
                keyer.semantic_fingerprint().to_owned(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(parameters[0].0, 0.0);
    assert_eq!(parameters[0].1, 0.0);
    assert_eq!(parameters[1].0, 0.5);
    assert_eq!(parameters[1].1, 0.5);
    assert_eq!(parameters[2].0, 1.0);
    assert_eq!(parameters[2].1, 1.0);
    assert_ne!(parameters[0].2, parameters[1].2);
    assert_ne!(parameters[1].2, parameters[2].2);

    let outputs = frames
        .iter()
        .map(|time| run_frame_at(&animated, &frame, 3, 1, *time))
        .collect::<Vec<_>>();
    let signatures = frames.iter().map(|time| signature_at(&animated, *time)).collect::<Vec<_>>();
    assert_ne!(signatures[0], signatures[1]);
    assert_ne!(signatures[1], signatures[2]);
    assert_ne!(
        outputs[0][1][3], outputs[2][1][3],
        "post animation changes the centre alpha"
    );
    assert_ne!(outputs[1][1][3], outputs[2][1][3]);
    // At t=0 both animated filters are exactly zero, so the frame equals a
    // static filters-off node with the same selection and tone controls.
    let mut static_parameters = base_parameters.to_vec();
    static_parameters.push(("post_filter", PropertyValue::Float(0.0)));
    let static_node = fresh(&static_parameters);
    assert_eq!(
        run_frame_at(&animated, &frame, 3, 1, tt(0)),
        run_frame(&static_node, &frame, 3, 1)
    );
    assert_ne!(outputs[2], run_frame(&static_node, &frame, 3, 1));
}
