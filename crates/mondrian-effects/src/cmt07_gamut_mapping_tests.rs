//! CMT-07 Gamut Mapping: schema, registry/tags, authored graph execution,
//! validation, animation, placement, working-space state, CPU and fused GPU admission
//! and CMT-08 / COL-23 / CMT-02 non-regression.
//!
//! The pixel model is the disclosed Mondrian clean-room contract in
//! `gamut_mapping_effect.rs`: decode gamma -> tone map -> gamut map -> OOTF ->
//! encode gamma on straight working-space RGB, with the working RGB cube as
//! the only target gamut. It is not a Blackmagic Design/Resolve parity claim;
//! see the module docs for every chosen formula and constant.

use std::collections::BTreeSet;
use std::hash::Hasher;

use crate::{
    apply_compiled_effect_graph, apply_compiled_effect_graph_rgba_f32, build_effect_render_graph,
    compile_clip_effect_graph, compiled_effect_graph_supports_rgba_f32, effect_definition,
    effect_library_types, gamut_mapping_frame_f32, gamut_mapping_grade_from_node,
    instantiate_effect_node, lower_effect_graph_to_gpu_plan, EffectColorDomain, EffectDeterminism,
    EffectExecutionModes, EffectFloatFrameView, EffectFrameExtent, EffectGraphBuildError,
    EffectGraphNodeId, EffectGraphNodeKind, EffectNode, EffectNodeExt, EffectProcessingBackend,
    EffectRenderGraph, EffectRenderOp, EffectResourceLifetime, EffectRoiPropagation,
    EffectTemporalInputExtent, EffectType, EffectValueFormat, EffectWorkingPrecision,
    GamutMappingDynamicRange, GamutMappingEffectError, GamutMappingGrade, GamutMappingMethod,
    GamutMappingParameters, GamutMappingToneMapping, GamutTransfer, GAMUT_MAPPING_PARAMETER_IDS,
};
use mondrian_core::{
    automation::Keyframe, ColorFrameAlpha, ImageSampling, ParameterInvalidValuePolicy,
    ParameterUnit, PropertyValue, PropertyValueType, TimelineTime, WorkingColorSpace,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;

/// One menu row's `(stored key, schema fallback caption)` pair table.
type MenuOptions = &'static [(&'static str, &'static str)];

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("time")
}

fn path(parameter: &str) -> String {
    EffectType::GamutMapping.property_path(parameter)
}

fn id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::GamutMapping
        .parameter_id(parameter)
        .expect("Gamut Mapping parameter id")
}

fn float(value: f32) -> PropertyValue {
    PropertyValue::Float(value)
}

fn menu(key: &str) -> PropertyValue {
    PropertyValue::Enum(key.to_owned())
}

fn fresh_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::GamutMapping);
    for (parameter, value) in params {
        effect
            .set_static_value_by_parameter(&id(parameter), value.clone())
            .expect("set fresh Gamut Mapping parameter");
    }
    effect
}

fn active_node() -> EffectNode {
    fresh_node(&[
        ("gamma", menu("srgb")),
        ("tone_mapping_method", menu("adaptive_chroma")),
        ("max_input_luminance", float(1000.0)),
        ("max_output_luminance", float(100.0)),
        ("average_input_luminance", float(18.0)),
        ("gamut_mapping_method", menu("saturation_compression")),
        ("saturation_knee", float(0.8)),
        ("saturation_max", float(0.5)),
        ("apply_forward_ootf", float(1.0)),
    ])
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
        EffectType::GamutMapping.property_path("bogus"),
        "Bogus",
        PropertyValue::Float(0.0),
    );
    node.define_property(descriptor);
    node
}

fn with_duplicate_identity(effect: &EffectNode, parameter: &str) -> EffectNode {
    let mut node = effect.clone();
    let descriptor = mondrian_core::automation::PropertyDescriptor::new(
        EffectType::GamutMapping.property_path(&format!("{parameter}_duplicate")),
        "Duplicate Gambit Mapping control",
        PropertyValue::Float(0.0),
    )
    .with_parameter_id(id(parameter));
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

fn gamut_op(graph: &EffectRenderGraph) -> Option<GamutMappingGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::GamutMapping { grade }, .. }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::GamutMapping { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn gamut_op_count(graph: &EffectRenderGraph) -> usize {
    graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::GamutMapping { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::GamutMapping { .. },
                        ..
                    }
            )
        })
        .count()
}

fn node_grade(effect: &EffectNode) -> GamutMappingGrade {
    gamut_mapping_grade_from_node(effect, tt(0), WS).expect("Gamut Mapping grade at t=0")
}

fn node_grade_at(effect: &EffectNode, time: TimelineTime) -> GamutMappingGrade {
    gamut_mapping_grade_from_node(effect, time, WS).expect("Gamut Mapping grade at time")
}

fn node_grade_in(effect: &EffectNode, working: WorkingColorSpace) -> GamutMappingGrade {
    gamut_mapping_grade_from_node(effect, tt(0), working).expect("Gamut Mapping grade in space")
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
    let fresh = EffectNode::with_defaults(EffectType::GamutMapping);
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
    let definition = effect_definition(&EffectType::GamutMapping).expect("definition");
    crate::prepared::validate_effect_schema_in_project(effect, &definition, None)
}

fn node_oracle(
    effect: &EffectNode,
    pixels: &[[f32; 4]],
    width: usize,
    height: usize,
) -> Vec<[f32; 4]> {
    let grade = node_grade(effect);
    let mut expected = pixels.to_vec();
    assert!(gamut_mapping_frame_f32(
        &mut expected,
        width,
        height,
        &grade
    ));
    expected
}

// ---------------------------------------------------------------------------
// Schema, identity and registration
// ---------------------------------------------------------------------------

#[test]
fn fresh_schema_has_exactly_fourteen_workbook_controls_in_order() {
    let fresh = EffectNode::with_defaults(EffectType::GamutMapping);
    let ordered = default_grouped_schema();
    let expected = [
        ("gamma", "伽马"),
        ("tone_mapping_method", "色调映射方式"),
        ("max_input_luminance", "最大输入亮度"),
        ("max_output_luminance", "最大输出亮度"),
        ("average_input_luminance", "平均输入亮度"),
        ("dynamic_range", "动态范围"),
        ("saturation_rolloff_start", "饱和度过渡开始（尼特）"),
        ("saturation_rolloff_limit", "饱和度过渡限制（尼特）"),
        ("gamut_mapping_method", "色域映射方式"),
        ("saturation_knee", "饱和度拐点"),
        ("saturation_max", "饱和度最大值"),
        ("advanced", "高级"),
        ("apply_forward_ootf", "应用正向OOTF"),
        ("apply_inverse_ootf", "应用反向OOTF"),
    ];
    assert_eq!(
        ordered,
        expected
            .iter()
            .map(|(parameter, label)| {
                (
                    parameter.to_string(),
                    label.to_string(),
                    "色域映射".to_string(),
                )
            })
            .collect::<Vec<_>>(),
        "fourteen workbook-order rows under the new 色域映射 group"
    );
    assert_eq!(ordered.len(), 14);
    assert_eq!(fresh.properties.iter().count(), 14);
    assert_eq!(
        instantiate_effect_node(EffectType::GamutMapping)
            .expect("instantiate")
            .properties
            .iter()
            .count(),
        14
    );

    // A new effect key with its own namespace/category and no legacy rows.
    assert_eq!(EffectType::GamutMapping.key(), "builtin.gamut_mapping");
    assert_eq!(
        EffectType::from_key("builtin.gamut_mapping"),
        EffectType::GamutMapping
    );
    assert_eq!(EffectType::GamutMapping.display_name(), "色域映射");
    assert_eq!(
        EffectType::GamutMapping.property_namespace(),
        "gamut_mapping"
    );
    assert_eq!(EffectType::GamutMapping.category_path(), ["颜色", "调色"]);
    for absent in [
        "amount",
        "intensity",
        "current_gamut",
        "current_gamma",
        "limiting_gamut",
        "input_color_space",
        "output_color_space",
        "input_gamma",
        "output_gamma",
        "preset",
        "compression",
        "tone_mapping",
        "gamut_mapping",
        "use_custom_max_input",
        "use_custom_max_output",
        "swap",
        "color_space_transform",
    ] {
        assert!(
            fresh.properties.property(&path(absent)).is_none(),
            "Gamut Mapping must not expose {absent}"
        );
    }
    assert_eq!(
        fresh
            .properties
            .iter()
            .filter(|(_, property)| !property.descriptor.schema.enum_options.is_empty())
            .count(),
        4,
        "exactly four menu rows carry option tables"
    );
    let mut schema_order = fresh.properties.iter().collect::<Vec<_>>();
    schema_order.sort_by_key(|(_, property)| {
        property.descriptor.ui_metadata.display_order.unwrap_or(u32::MAX)
    });
    assert_eq!(
        schema_order
            .iter()
            .map(|(_, property)| property.descriptor.schema.enum_options.len())
            .filter(|count| *count > 0)
            .collect::<Vec<_>>(),
        [14, 6, 2, 3],
        "menu option counts in workbook order"
    );

    // The four menus: keys/order/defaults/captions and non-animatable flags.
    let menus: [(&str, &str, MenuOptions); 4] = [
        (
            "gamma",
            "timeline",
            &[
                ("timeline", "Use timeline"),
                ("linear", "Linear"),
                ("srgb", "sRGB"),
                ("rec709", "Rec.709"),
                ("gamma_2_2", "Gamma 2.2"),
                ("gamma_2_4", "Gamma 2.4"),
                ("gamma_2_6", "Gamma 2.6"),
                ("gamma_2_5", "Gamma 2.5"),
                ("acescct", "ACEScct"),
                ("davinci_intermediate", "DaVinci Intermediate"),
                ("st2084", "ST2084"),
                ("rec2100_hlg", "Rec.2100 HLG"),
                ("arri_logc3", "ARRI LogC3"),
                ("arri_logc4", "ARRI LogC4"),
            ],
        ),
        (
            "tone_mapping_method",
            "adaptive_chroma",
            &[
                ("none", "None"),
                ("clip", "Clip"),
                ("simple", "Simple"),
                ("luminance_mapping", "Luminance Mapping"),
                ("adaptive_chroma", "Adaptive Chroma"),
                ("saturation_preserving", "Saturation Preserving"),
            ],
        ),
        (
            "dynamic_range",
            "compress",
            &[("compress", "Compress"), ("expand", "Expand")],
        ),
        (
            "gamut_mapping_method",
            "none",
            &[
                ("none", "None"),
                ("saturation_compression", "Saturation Compression"),
                ("clip", "Clip"),
            ],
        ),
    ];
    for (parameter, default_key, options) in menus {
        let descriptor = &fresh
            .properties
            .property(&path(parameter))
            .unwrap_or_else(|| panic!("fresh property {parameter}"))
            .descriptor;
        let schema = &descriptor.schema;
        assert_eq!(
            schema.parameter_id.as_str(),
            format!("mondrian.effect.builtin.gamut_mapping.{parameter}"),
            "{parameter} definition-stable identity"
        );
        assert_eq!(
            schema.message_id,
            format!("mondrian.effect.builtin.gamut_mapping.{parameter}.label")
        );
        assert_eq!(
            schema.value_type,
            PropertyValueType::Enum,
            "{parameter} type"
        );
        assert_eq!(
            schema.default_value,
            PropertyValue::Enum(default_key.to_owned()),
            "{parameter} default"
        );
        assert!(!schema.is_animatable, "{parameter} menu is non-animatable");
        assert!(
            schema.numeric.is_none(),
            "{parameter} menu has no numeric contract"
        );
        assert_eq!(
            schema.enum_options.iter().map(|option| option.key.as_str()).collect::<Vec<_>>(),
            options.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
            "{parameter} option order"
        );
        for (option, (key, caption)) in schema.enum_options.iter().zip(options) {
            assert_eq!(
                option.display_name, *caption,
                "{parameter}.{key} fallback caption"
            );
            assert_eq!(
                option.message_id,
                format!("builtin.gamut_mapping.{parameter}.{key}"),
                "{parameter}.{key} option message id"
            );
        }
    }

    // Ten Float rows: types, defaults, units, hard ranges, UI steps, animation.
    let floats: [(&str, &str, f32, f64, f64, f64); 10] = [
        (
            "max_input_luminance",
            "最大输入亮度",
            100.0,
            1.0,
            10_000.0,
            1.0,
        ),
        (
            "max_output_luminance",
            "最大输出亮度",
            100.0,
            1.0,
            10_000.0,
            1.0,
        ),
        (
            "average_input_luminance",
            "平均输入亮度",
            9.0,
            0.0,
            100.0,
            1.0,
        ),
        (
            "saturation_rolloff_start",
            "饱和度过渡开始（尼特）",
            100.0,
            1.0,
            10_000.0,
            1.0,
        ),
        (
            "saturation_rolloff_limit",
            "饱和度过渡限制（尼特）",
            10_000.0,
            1.0,
            10_000.0,
            1.0,
        ),
        ("saturation_knee", "饱和度拐点", 0.9, 0.0, 1.0, 0.01),
        ("saturation_max", "饱和度最大值", 1.0, 0.0, 1.0, 0.01),
        ("advanced", "高级", 1.0, 0.0, 1.0, 1.0),
        ("apply_forward_ootf", "应用正向OOTF", 0.0, 0.0, 1.0, 1.0),
        ("apply_inverse_ootf", "应用反向OOTF", 0.0, 0.0, 1.0, 1.0),
    ];
    let defaults = GamutMappingParameters::documented_defaults();
    for (parameter, label, default, minimum, maximum, step) in floats {
        let descriptor = &fresh
            .properties
            .property(&path(parameter))
            .unwrap_or_else(|| panic!("fresh property {parameter}"))
            .descriptor;
        let schema = &descriptor.schema;
        assert_eq!(descriptor.display_name, label, "{parameter} workbook label");
        assert_eq!(
            descriptor.ui_metadata.group_name.as_deref(),
            Some("色域映射")
        );
        assert_eq!(
            schema.parameter_id.as_str(),
            format!("mondrian.effect.builtin.gamut_mapping.{parameter}")
        );
        assert_eq!(
            schema.message_id,
            format!("mondrian.effect.builtin.gamut_mapping.{parameter}.label")
        );
        assert_eq!(schema.value_type, PropertyValueType::Float, "{parameter}");
        assert_eq!(schema.default_value, float(default), "{parameter} default");
        assert_eq!(
            schema.unit,
            ParameterUnit::Unitless,
            "{parameter} unit stays Unitless"
        );
        assert!(schema.is_animatable, "{parameter} must be animatable");
        assert!(schema.enum_options.is_empty(), "{parameter} has no options");
        let numeric = schema
            .numeric
            .as_ref()
            .unwrap_or_else(|| panic!("{parameter} numeric contract"));
        assert_eq!(numeric.len(), 1, "{parameter} channels");
        assert_eq!(numeric[0].hard_range.min, minimum, "{parameter} min");
        assert_eq!(numeric[0].hard_range.max, maximum, "{parameter} max");
        assert_eq!(numeric[0].soft_range.min, minimum, "{parameter} soft min");
        assert_eq!(numeric[0].soft_range.max, maximum, "{parameter} soft max");
        assert_eq!(numeric[0].step, Some(step), "{parameter} UI step");
        assert_eq!(
            numeric[0].invalid_value_policy,
            ParameterInvalidValuePolicy::Reject,
            "{parameter} fails closed on invalid authored values"
        );
    }

    // Schema defaults equal the documented defaults and the compiled grade.
    assert_eq!(node_grade(&fresh).parameters(), &defaults);
    assert_eq!(defaults.gamma, GamutTransfer::Timeline);
    assert_eq!(
        defaults.tone_mapping_method,
        GamutMappingToneMapping::AdaptiveChroma
    );
    assert_eq!(defaults.max_input_luminance, 100.0);
    assert_eq!(defaults.max_output_luminance, 100.0);
    assert_eq!(defaults.average_input_luminance, 9.0);
    assert_eq!(defaults.dynamic_range, GamutMappingDynamicRange::Compress);
    assert_eq!(defaults.saturation_rolloff_start, 100.0);
    assert_eq!(defaults.saturation_rolloff_limit, 10_000.0);
    assert_eq!(defaults.gamut_mapping_method, GamutMappingMethod::None);
    assert_eq!(defaults.saturation_knee, 0.9);
    assert_eq!(defaults.saturation_max, 1.0);
    assert_eq!(defaults.advanced, 1.0);
    assert_eq!(defaults.apply_forward_ootf, 0.0);
    assert_eq!(defaults.apply_inverse_ootf, 0.0);

    let definition = effect_definition(&EffectType::GamutMapping).expect("definition");
    assert_eq!(definition.key(), "builtin.gamut_mapping");
    assert!(definition.supports_visual_evaluation());
    validate_prepared(&fresh).expect("fresh schema validates");

    // Fresh serialization round-trips with the same descriptors and defaults.
    let serialized = serde_json::to_value(&fresh).expect("serialize fresh");
    let reopened: EffectNode = serde_json::from_value(serialized).expect("reopen fresh");
    assert_eq!(reopened, fresh);
    validate_prepared(&reopened).expect("reopened fresh validates");
    assert_eq!(node_grade(&reopened), GamutMappingGrade::default());
}

#[test]
fn registration_counters_tags_cost_scratch_and_requirements_use_the_reserved_free_pair() {
    let builtins = effect_library_types()
        .into_iter()
        .filter(|effect_type| !matches!(effect_type, EffectType::External(_)))
        .map(|effect_type| effect_type.key())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        builtins.len(),
        crate::EXPECTED_BUILTIN_COUNT,
        "CMT-07 adds the 190th builtin effect; COL-01 the 191st"
    );
    assert!(builtins.contains("builtin.gamut_mapping"));
    assert!(builtins.contains("builtin.gamut_compression"));
    assert!(builtins.contains("builtin.color_compressor"));
    assert!(builtins.contains("builtin.integrated_color"));
    assert_eq!(
        effect_library_types()
            .into_iter()
            .filter(|effect_type| !matches!(effect_type, EffectType::External(_)))
            .count(),
        crate::EXPECTED_BUILTIN_COUNT,
        "check the executable builtin count"
    );
    let colors = crate::effect_category_tree();
    let color = colors.iter().find(|node| node.name == "颜色").expect("颜色 category root");
    let grading = color
        .children
        .iter()
        .find(|node| node.name == "调色")
        .expect("颜色 / 调色 category");
    assert!(grading.effects.contains(&EffectType::GamutMapping));

    let default_grade = GamutMappingGrade::default();
    let op = EffectRenderOp::GamutMapping { grade: default_grade };
    assert_eq!(
        hash_tag(&op),
        201,
        "CMT-07 takes the next free hash tag after COL-14B's 200"
    );
    assert_eq!(
        shape_tag(&op),
        201,
        "CMT-07 takes the next free shape tag after COL-14B's 200"
    );
    assert_eq!(op.estimated_cost(), 4);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        0
    );
    assert_eq!(op.cache_policy(), crate::EffectCachePolicy::Deterministic);
    assert!(crate::gpu_pipeline::spatial_pass_for(&op).is_none());

    // 201 is free and unique: it advances beyond every already-consumed tag
    // and is not the next free pair (202/202) either.
    for consumed in [1u8, 5, 6, 17, 18, 19, 20, 194, 195, 196, 197, 198, 199, 200] {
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
    assert_ne!(hash_tag(&op), 202);

    let requirements = crate::graph::render_op_requirements(&op);
    assert_eq!(
        requirements.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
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

    // Both backends only require the current frame.
    let compiled = compile_clip_effect_graph(std::slice::from_ref(&active_node()), &[], tt(0), WS)
        .expect("compile active");
    assert!(!compiled.requires_primary_temporal_execution());
    let default_compiled =
        compile_clip_effect_graph(std::slice::from_ref(&fresh_node(&[])), &[], tt(0), WS)
            .expect("compile default");
    assert!(!default_compiled.requires_primary_temporal_execution());
}

#[test]
fn default_node_emits_one_op_and_identity_bag_emits_none() {
    let fresh = fresh_node(&[]);
    let graph = build(&fresh).expect("default builds");
    assert_eq!(
        gamut_op_count(&graph),
        1,
        "default node emits one Gamut Mapping op"
    );
    assert_eq!(gamut_op(&graph), Some(GamutMappingGrade::default()));
    validate_prepared(&fresh).expect("default prepared");

    let width = 7usize;
    let height = 5usize;
    let pixels = test_frame(width, height);
    let output = run_frame(&fresh, &pixels, width as u32, height as u32, tt(0));
    assert_eq!(
        output,
        node_oracle(&fresh, &pixels, width, height),
        "default graph == frame oracle"
    );

    // Keep the graph emitted (default tone method adaptive_chroma) but make every
    // non-tone stage and every non-tone numeric control choose other inert
    // values: the pixels are identical while the conservative hash differs.
    let inert_edited = fresh_node(&[
        ("average_input_luminance", float(100.0)),
        ("dynamic_range", menu("expand")),
        ("saturation_rolloff_start", float(5000.0)),
        ("saturation_rolloff_limit", float(5000.0)),
        ("saturation_knee", float(0.2)),
        ("saturation_max", float(0.3)),
    ]);
    assert_eq!(
        run_frame(&inert_edited, &pixels, width as u32, height as u32, tt(0)),
        output,
        "changing only inert fields reaches no pixel"
    );
    assert_ne!(node_grade(&inert_edited), node_grade(&fresh));
    assert_ne!(signature(&inert_edited), signature(&fresh));

    // gamma Linear + tone None + gamut None + no effective OOTF is the exact
    // identity: the builder emits no op and the frame is bit-preserved.
    let identity = fresh_node(&[
        ("gamma", menu("linear")),
        ("tone_mapping_method", menu("none")),
        ("gamut_mapping_method", menu("none")),
    ]);
    assert!(node_grade(&identity).is_identity());
    let identity_graph = build(&identity).expect("identity builds");
    assert_eq!(gamut_op_count(&identity_graph), 0, "identity emits no op");
    assert_eq!(gamut_op(&identity_graph), None);
    validate_prepared(&identity).expect("identity prepared");
    for (left, right) in run_frame(&identity, &pixels, width as u32, height as u32, tt(0))
        .iter()
        .zip(pixels.iter())
    {
        for channel in 0..4 {
            assert_eq!(left[channel].to_bits(), right[channel].to_bits());
        }
    }

    // advanced=0 masks a raw forward flag, so this bag is also the exact
    // identity and emits no op.
    let masked_identity = fresh_node(&[
        ("gamma", menu("linear")),
        ("tone_mapping_method", menu("none")),
        ("gamut_mapping_method", menu("none")),
        ("advanced", float(0.0)),
        ("apply_forward_ootf", float(1.0)),
    ]);
    assert!(node_grade(&masked_identity).is_identity());
    assert_eq!(
        gamut_op_count(&build(&masked_identity).expect("masked builds")),
        0
    );

    // Both OOTF flags on cancel as well: still the exact identity.
    let both_ootf = fresh_node(&[
        ("gamma", menu("linear")),
        ("tone_mapping_method", menu("none")),
        ("gamut_mapping_method", menu("none")),
        ("apply_forward_ootf", float(1.0)),
        ("apply_inverse_ootf", float(1.0)),
    ]);
    assert!(node_grade(&both_ootf).is_identity());
    assert_eq!(gamut_op_count(&build(&both_ootf).expect("both builds")), 0);

    // A non-identity gamma-only selection emits an op even when every other
    // stage is None (decode/encode are symmetric but active).
    let srgb_only = fresh_node(&[
        ("gamma", menu("srgb")),
        ("tone_mapping_method", menu("none")),
        ("gamut_mapping_method", menu("none")),
    ]);
    assert!(!node_grade(&srgb_only).is_identity());
    assert_eq!(
        gamut_op_count(&build(&srgb_only).expect("srgb-only builds")),
        1
    );
}

// ---------------------------------------------------------------------------
// Authored graph: direct oracle, animation, placement and serialization
// ---------------------------------------------------------------------------

#[test]
fn gamut_mapping_requires_the_full_gamma_menu_across_animated_round_trips() {
    let mut fresh = active_node();
    for (frame, value) in [(0, 100.), (10, 800.)] {
        fresh
            .properties
            .set_keyframe(
                &path("max_input_luminance"),
                Keyframe::linear(tt(frame), float(value)),
            )
            .unwrap();
    }
    let restored: EffectNode =
        serde_json::from_slice(&serde_json::to_vec(&fresh).unwrap()).unwrap();
    assert_eq!(fresh, restored);
    validate_prepared(&restored).unwrap();
    for time in [tt(0), tt(5), tt(10)] {
        let compile = |effect: &EffectNode| {
            compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, WS).unwrap()
        };
        assert_eq!(
            compile(&fresh).signature_hash(),
            compile(&restored).signature_hash()
        );
        assert_eq!(
            run_frame(&fresh, &test_frame(5, 3), 5, 3, time),
            run_frame(&restored, &test_frame(5, 3), 5, 3, time)
        );
    }
    let mut gamma = fresh.properties.property(&path("gamma")).unwrap().clone();
    gamma.descriptor.schema.enum_options.truncate(7);
    let mut old = fresh.clone();
    old.properties.upsert(gamma.clone());
    let old: EffectNode = serde_json::from_slice(&serde_json::to_vec(&old).unwrap()).unwrap();
    assert!(validate_prepared(&old).is_err());
    assert!(gamut_mapping_grade_from_node(&old, tt(0), WS).is_err());
    assert!(build(&old).is_err());
    let invalid = replace(&old, "gamma", serde_json::json!({"Enum":"st2084"}));
    assert!(validate_prepared(&invalid).is_err());
    assert!(gamut_mapping_grade_from_node(&invalid, tt(0), WS).is_err());
    for mutation in [0, 1, 2] {
        let mut changed = gamma.clone();
        let options = &mut changed.descriptor.schema.enum_options;
        match mutation {
            0 => options.truncate(6),
            1 => options.swap(1, 2),
            _ => options[0].message_id.push_str(".forged"),
        }
        let mut bad = old.clone();
        bad.properties.upsert(changed);
        assert!(validate_prepared(&bad).is_err());
    }
}

#[test]
fn gamut_mapping_extended_curves_are_distinct_fused_point_programs() {
    let samples = [
        [0.5, 0.25, 0.8, 1.],
        [0.25, 0.75, 0., 0.0001],
        [-0.1, 1.5, 0.8, 0.],
    ];
    let mut signatures = std::collections::HashSet::new();
    for (key, code) in [
        ("gamma_2_5", 7.),
        ("acescct", 8.),
        ("st2084", 10.),
        ("rec2100_hlg", 11.),
        ("davinci_intermediate", 9.),
        ("arri_logc3", 12.),
        ("arri_logc4", 13.),
    ] {
        let node = fresh_node(&[
            ("gamma", menu(key)),
            ("tone_mapping_method", menu("clip")),
            ("max_input_luminance", float(200.)),
            ("max_output_luminance", float(100.)),
        ]);
        let compiled =
            compile_clip_effect_graph(std::slice::from_ref(&node), &[], tt(0), WS).unwrap();
        assert!(signatures.insert(compiled.signature_hash()));
        let plan = lower_effect_graph_to_gpu_plan(&compiled).unwrap();
        let [crate::EffectGpuPointOp::GamutMapping { grade }] = plan.operations() else {
            panic!("expected one point op")
        };
        assert_eq!(grade.gpu_controls()[0][0], code);
        let output = run_frame(&node, &samples, 3, 1, tt(0));
        assert_eq!(output[2], samples[2]);
        assert_eq!(output[1][3], samples[1][3]);
        assert_ne!(output[0], samples[0]);
        let transfer = grade.resolved_gamma();
        let reference = transfer.encode_rgb(
            transfer.decode_rgb([0.5, 0.25, 0.8]).map(|v| ((v * 200.) / 100.).clamp(0., 1.)),
        );
        assert_eq!(output[0][..3], reference);
    }
}

#[test]
fn authored_graph_matches_grade_and_frame_oracle_and_animated_controls_change_pixels() {
    let node = active_node();
    let grader = node_grade(&node);
    assert!(!grader.is_identity());
    let graph = build(&node).expect("active build");
    assert_eq!(gamut_op(&graph), Some(grader));
    assert_eq!(gamut_op_count(&graph), 1);
    validate_prepared(&node).expect("active node validates");

    let width = 9usize;
    let height = 7usize;
    let pixels = test_frame(width, height);
    let actual = run_frame(&node, &pixels, width as u32, height as u32, tt(0));
    let mut expected = pixels.clone();
    assert!(gamut_mapping_frame_f32(
        &mut expected,
        width,
        height,
        &grader
    ));
    assert_eq!(
        actual, expected,
        "graph CPU path equals the frame reference bitwise"
    );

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

    // Active static-node serialization round-trips and keeps the same grade.
    let reopened: EffectNode =
        serde_json::from_value(serde_json::to_value(&node).expect("serialize active"))
            .expect("reopen active");
    assert_eq!(reopened, node);
    validate_prepared(&reopened).expect("reopened active validates");
    assert_eq!(node_grade(&reopened), grader);

    // Two keyframed numeric controls reach pixels at two distinct times; each
    // evaluated frame matches the direct oracle at that exact time.
    let mut animated = fresh_node(&[]);
    for (parameter, begin, finish) in [
        ("max_input_luminance", 100.0_f32, 1000.0_f32),
        ("average_input_luminance", 9.0, 18.0),
        ("saturation_knee", 0.9, 0.5),
        ("saturation_max", 1.0, 0.5),
    ] {
        animated
            .properties
            .set_keyframe(&path(parameter), Keyframe::linear(tt(0), float(begin)))
            .expect("start keyframe");
        animated
            .properties
            .set_keyframe(&path(parameter), Keyframe::linear(tt(10), float(finish)))
            .expect("end keyframe");
    }
    // The default gamut mapping is none, so the animated saturation controls
    // stay inert at both ends; animate the gamut menu by switching it to
    // saturation_compression with a second static node instead.
    let sat_animated = {
        let mut node = fresh_node(&[("gamut_mapping_method", menu("saturation_compression"))]);
        for (parameter, begin, finish) in [
            ("max_input_luminance", 100.0_f32, 1000.0_f32),
            ("average_input_luminance", 9.0, 18.0),
            ("saturation_knee", 0.9, 0.5),
            ("saturation_max", 1.0, 0.5),
        ] {
            node.properties
                .set_keyframe(&path(parameter), Keyframe::linear(tt(0), float(begin)))
                .expect("start keyframe");
            node.properties
                .set_keyframe(&path(parameter), Keyframe::linear(tt(10), float(finish)))
                .expect("end keyframe");
        }
        node
    };
    let static_sat = fresh_node(&[("gamut_mapping_method", menu("saturation_compression"))]);
    let start_grade = node_grade_at(&sat_animated, tt(0));
    assert_eq!(
        start_grade,
        node_grade(&static_sat),
        "animated start equals the static saturation-compression grade"
    );
    let end_grade = node_grade_at(&sat_animated, tt(10));
    assert_ne!(end_grade, start_grade, "animated end changes the grade");
    assert_ne!(
        signature_in(&sat_animated, tt(0), WS),
        signature_in(&sat_animated, tt(5), WS)
    );
    assert_ne!(
        signature_in(&sat_animated, tt(5), WS),
        signature_in(&sat_animated, tt(10), WS)
    );
    let mut frame_outputs = Vec::new();
    for (time, expected_grade) in [
        (tt(0), start_grade),
        (tt(5), node_grade_at(&sat_animated, tt(5))),
        (tt(10), end_grade),
    ] {
        let frame = run_frame(&sat_animated, &pixels, width as u32, height as u32, time);
        let mut oracle = pixels.clone();
        assert!(gamut_mapping_frame_f32(
            &mut oracle,
            width,
            height,
            &expected_grade
        ));
        assert_eq!(frame, oracle, "animated frame matches oracle at {time:?}");
        assert_eq!(
            gamut_op(&build_at(&sat_animated, time).expect("animated build")),
            Some(expected_grade)
        );
        frame_outputs.push(frame);
    }
    assert_ne!(
        frame_outputs[0], frame_outputs[2],
        "animated controls reach pixels"
    );
    assert_eq!(
        frame_outputs[0],
        node_oracle(&static_sat, &pixels, width, height)
    );

    // The plain animated node without a gamut method also builds; the four
    // menus remain non-animatable so only numeric controls are keyframed.
    assert!(build_at(&animated, tt(5)).is_ok());
}

#[test]
fn placement_namespacing_keeps_parameter_ids_evaluation_and_signature() {
    let unplaced = active_node();
    let mut placed = unplaced.clone();
    placed.instantiate_for_clip("色域映射".to_owned());
    assert!(
        placed.properties.iter().all(|(stored_path, _)| *stored_path != path("gamma")
            && stored_path.contains("gamut_mapping")),
        "clip placement must namespace authoring paths"
    );
    for parameter in GAMUT_MAPPING_PARAMETER_IDS {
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
        .set_static_value_by_parameter(&id("max_input_luminance"), float(500.0))
        .expect("edit placed max_input_luminance");
    assert_eq!(node_grade(&edited).parameters().max_input_luminance, 500.0);
    assert_ne!(signature(&edited), signature(&placed));
    assert_eq!(
        gamut_op(&build(&edited).expect("edited placed build")),
        Some(node_grade(&edited))
    );
}

#[test]
fn working_space_state_changes_coefficients_hash_pixels_and_matches_the_oracle() {
    let node = fresh_node(&[
        ("tone_mapping_method", menu("adaptive_chroma")),
        ("max_input_luminance", float(1000.0)),
        ("max_output_luminance", float(100.0)),
        ("apply_forward_ootf", float(1.0)),
    ]);
    let base_grade = node_grade(&node);
    let base_op = EffectRenderOp::GamutMapping { grade: base_grade };
    let base_bytes = op_hash_bytes(&base_op);
    let pixels = test_frame(6, 4);
    let base_frame = run_frame(&node, &pixels, 6, 4, tt(0));
    let base_signature = signature(&node);
    assert_eq!(base_frame, node_oracle(&node, &pixels, 6, 4));

    let mut saw_working_difference = false;
    for working in [
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg,
    ] {
        let grade = node_grade_in(&node, working);
        assert_eq!(grade.resolved_gamma(), base_grade.resolved_gamma());
        assert_eq!(grade.effective_ootf(), base_grade.effective_ootf());
        assert_eq!(
            grade.luminance_coefficients(),
            working.luminance_coefficients()
        );
        assert_ne!(
            grade.luminance_coefficients(),
            base_grade.luminance_coefficients()
        );
        assert_ne!(
            grade, base_grade,
            "{working:?} compiles different coefficients"
        );
        assert_ne!(
            op_hash_bytes(&EffectRenderOp::GamutMapping { grade }),
            base_bytes
        );
        assert_ne!(signature_in(&node, tt(0), working), base_signature);

        let frame = run_frame_in(&node, &pixels, 6, 4, tt(0), working);
        let mut oracle = pixels.clone();
        assert!(gamut_mapping_frame_f32(&mut oracle, 6, 4, &grade));
        assert_eq!(
            frame, oracle,
            "graph output in {working:?} matches its direct oracle"
        );
        if frame != base_frame {
            saw_working_difference = true;
        }
    }
    assert!(
        saw_working_difference,
        "working-space coefficients reach the pixels"
    );
}

// ---------------------------------------------------------------------------
// Fail-closed authoring, validation, requirements and CPU execution
// ---------------------------------------------------------------------------

#[test]
fn malformed_bags_fail_closed_at_grade_build_and_prepared_with_parameter_names() {
    let base = active_node();
    validate_prepared(&base).expect("base validates");
    assert!(gamut_op(&build(&base).expect("base build")).is_some());
    assert_eq!(
        node_grade(&base),
        gamut_mapping_grade_from_node(&base, tt(0), WS).unwrap()
    );

    // Missing keys name themselves in the grade reader, the prepared schema
    // gate and graph build; nothing is defaulted, substituted or backfilled.
    for parameter in GAMUT_MAPPING_PARAMETER_IDS {
        let partial = remove(&base, parameter);
        assert_eq!(
            gamut_mapping_grade_from_node(&partial, tt(0), WS),
            Err(GamutMappingEffectError::MissingParameter { parameter })
        );
        let error = validate_prepared(&partial).expect_err("partial must fail prepared");
        invalid(&error, parameter);
        let error = build(&partial).expect_err("partial must fail graph build");
        invalid(&error, parameter);
    }

    // Extra keys are rejected by the exact-bound gate. The generic count
    // diagnostics name the unexpected parameter id.
    let extra = with_unknown_key(&base);
    let error = validate_prepared(&extra).expect_err("extra key must fail prepared");
    invalid(&error, "bogus");
    let error = build(&extra).expect_err("extra key must fail graph build");
    invalid(&error, "bogus");

    // Duplicate parameter identities fail the author-state gate and name the
    // duplicated parameter.
    let duplicate = with_duplicate_identity(&base, "gamma");
    let error = validate_prepared(&duplicate).expect_err("duplicate must fail prepared");
    invalid(&error, "gamma");
    let error = build(&duplicate).expect_err("duplicate must fail graph build");
    invalid(&error, "gamma");

    // Wrong value types per parameter: menus expect Enum, numeric rows expect Float.
    for parameter in [
        "gamma",
        "tone_mapping_method",
        "dynamic_range",
        "gamut_mapping_method",
    ] {
        for value in [
            serde_json::json!({"Float": 1.0}),
            serde_json::json!({"Bool": true}),
        ] {
            let wrong_type = replace(&base, parameter, value);
            assert_eq!(
                gamut_mapping_grade_from_node(&wrong_type, tt(0), WS),
                Err(GamutMappingEffectError::WrongType { parameter })
            );
            let error = validate_prepared(&wrong_type).expect_err("enum wrong type prepared");
            invalid(&error, parameter);
            let error = build(&wrong_type).expect_err("enum wrong type build");
            invalid(&error, parameter);
        }
        // Unknown menu keys are rejected after reading the stored enum value.
        let unknown = replace(
            &base,
            parameter,
            serde_json::json!({"Enum": "bogus_option"}),
        );
        assert_eq!(
            gamut_mapping_grade_from_node(&unknown, tt(0), WS),
            Err(GamutMappingEffectError::UnknownOption {
                parameter,
                key: "bogus_option".to_owned()
            })
        );
        let error = validate_prepared(&unknown).expect_err("unknown option prepared");
        invalid(&error, parameter);
        assert!(
            error.to_string().contains("bogus_option")
                || format!("{error:?}").contains("bogus_option")
        );
        let error = build(&unknown).expect_err("unknown option build");
        invalid(&error, parameter);
    }

    let numeric: [&str; 10] = [
        "max_input_luminance",
        "max_output_luminance",
        "average_input_luminance",
        "saturation_rolloff_start",
        "saturation_rolloff_limit",
        "saturation_knee",
        "saturation_max",
        "advanced",
        "apply_forward_ootf",
        "apply_inverse_ootf",
    ];
    for parameter in numeric {
        for value in [
            serde_json::json!({"Enum": "x"}),
            serde_json::json!({"Bool": true}),
        ] {
            let wrong_type = replace(&base, parameter, value);
            assert_eq!(
                gamut_mapping_grade_from_node(&wrong_type, tt(0), WS),
                Err(GamutMappingEffectError::WrongType { parameter })
            );
            let error = validate_prepared(&wrong_type).expect_err("float wrong type prepared");
            invalid(&error, parameter);
            let error = build(&wrong_type).expect_err("float wrong type build");
            invalid(&error, parameter);
        }
        for raw in [1.0e39_f64, -1.0e39_f64] {
            let nonfinite = replace(&base, parameter, serde_json::json!({"Float": raw}));
            assert_eq!(
                gamut_mapping_grade_from_node(&nonfinite, tt(0), WS),
                Err(GamutMappingEffectError::NonFinite { parameter })
            );
            let error = validate_prepared(&nonfinite).expect_err("non-finite prepared");
            invalid(&error, parameter);
            let error = build(&nonfinite).expect_err("non-finite build");
            invalid(&error, parameter);
        }
    }
    // Out-of-range values for each numeric row, checked against its own bounds.
    let invalid_ranges: [(&str, [f64; 4]); 10] = [
        ("max_input_luminance", [0.0, 10_001.0, -1.0, 100_000.0]),
        ("max_output_luminance", [0.0, 10_001.0, -1.0, 100_000.0]),
        (
            "average_input_luminance",
            [-0.000_1, 100.000_1, -1.0, 1000.0],
        ),
        ("saturation_rolloff_start", [0.0, 10_001.0, -1.0, 100_000.0]),
        ("saturation_rolloff_limit", [0.0, 10_001.0, -1.0, 100_000.0]),
        ("saturation_knee", [-0.000_1, 1.000_1, -1.0, 2.0]),
        ("saturation_max", [-0.000_1, 1.000_1, -1.0, 2.0]),
        ("advanced", [-0.000_1, 1.000_1, -1.0, 2.0]),
        ("apply_forward_ootf", [-0.000_1, 1.000_1, -1.0, 2.0]),
        ("apply_inverse_ootf", [-0.000_1, 1.000_1, -1.0, 2.0]),
    ];
    for (parameter, values) in invalid_ranges {
        for raw in values {
            let out_of_range = replace(&base, parameter, serde_json::json!({"Float": raw}));
            assert_eq!(
                gamut_mapping_grade_from_node(&out_of_range, tt(0), WS),
                Err(GamutMappingEffectError::OutOfRange { parameter })
            );
            let error = validate_prepared(&out_of_range).expect_err("out-of-range prepared");
            invalid(&error, parameter);
            let error = build(&out_of_range).expect_err("out-of-range build");
            invalid(&error, parameter);
        }
    }

    // Multiple bad values report the first failing parameter in schema order
    // (max_input_luminance precedes max_output_luminance).
    let mut multi_bad = serde_json::to_value(&base).expect("serialize base");
    {
        let bag = multi_bad["properties"]["properties"].as_object_mut().expect("property map");
        bag.get_mut(&path("max_input_luminance"))
            .expect("max_input path")
            .as_object_mut()
            .expect("property object")
            .insert("static_value".into(), serde_json::json!({"Float": 1.0e39}));
        bag.get_mut(&path("max_output_luminance"))
            .expect("max_output path")
            .as_object_mut()
            .expect("property object")
            .insert("static_value".into(), serde_json::json!({"Float": 0.0}));
    }
    let multi_bad: EffectNode = serde_json::from_value(multi_bad).expect("deserialize multi bad");
    assert_eq!(
        gamut_mapping_grade_from_node(&multi_bad, tt(0), WS),
        Err(GamutMappingEffectError::NonFinite { parameter: "max_input_luminance" })
    );
    let error = build(&multi_bad).expect_err("multi-bad build");
    invalid(&error, "max_input_luminance");

    // All fourteen controls validate even for the exact identity: nothing is
    // skipped because it would otherwise be inert.
    let identity = fresh_node(&[
        ("gamma", menu("linear")),
        ("tone_mapping_method", menu("none")),
        ("gamut_mapping_method", menu("none")),
    ]);
    validate_prepared(&identity).expect("identity validates");
    assert!(node_grade(&identity).is_identity());
    let identity_bad_float = replace(
        &identity,
        "saturation_knee",
        serde_json::json!({"Float": 2.0}),
    );
    let error = build(&identity_bad_float).expect_err("invalid inert numeric identity must fail");
    invalid(&error, "saturation_knee");
    assert_eq!(
        gamut_mapping_grade_from_node(&identity_bad_float, tt(0), WS),
        Err(GamutMappingEffectError::OutOfRange { parameter: "saturation_knee" })
    );
    let identity_bad_enum = replace(&identity, "gamma", serde_json::json!({"Enum": "pq"}));
    let error = build(&identity_bad_enum).expect_err("invalid inert menu identity must fail");
    invalid(&error, "gamma");
    assert_eq!(
        gamut_mapping_grade_from_node(&identity_bad_enum, tt(0), WS),
        Err(GamutMappingEffectError::UnknownOption { parameter: "gamma", key: "pq".to_owned() })
    );

    // Another effect type is rejected before any property is read.
    let other = EffectNode::with_defaults(EffectType::BasicCorrection);
    assert_eq!(
        gamut_mapping_grade_from_node(&other, tt(0), WS),
        Err(GamutMappingEffectError::WrongEffectType)
    );
}

#[test]
fn invalid_animated_frames_fail_closed_at_the_exact_time() {
    let mut node = active_node();
    node.properties
        .set_keyframe(
            &path("max_input_luminance"),
            Keyframe::linear(tt(0), float(100.0)),
        )
        .expect("valid start keyframe");
    node.properties
        .set_keyframe(
            &path("max_input_luminance"),
            Keyframe::linear(tt(10), float(1000.0)),
        )
        .expect("valid end keyframe");
    // Build a malformed persisted state directly: a Number(20000.0) keyframe
    // outside the hard range. The exact-time reader fails closed at t=10 while
    // t=0 still evaluates the authored 100.0.
    let mut serialized = serde_json::to_value(&node).expect("serialize animated node");
    let keyframes = serialized["properties"]["properties"][path("max_input_luminance")]["channels"]
        [0]["keyframes"]
        .as_array_mut()
        .expect("max_input_luminance keyframe array");
    keyframes
        .last_mut()
        .expect("max_input_luminance end keyframe")
        .as_object_mut()
        .expect("keyframe object")
        .insert(
            "value".to_owned(),
            serde_json::json!({"kind": "number", "value": 20000.0}),
        );
    let node: EffectNode =
        serde_json::from_value(serialized).expect("deserialize out-of-range animated node");

    assert!(gamut_mapping_grade_from_node(&node, tt(0), WS).is_ok());
    assert_eq!(
        gamut_mapping_grade_from_node(&node, tt(10), WS),
        Err(GamutMappingEffectError::OutOfRange { parameter: "max_input_luminance" })
    );
    for time in [tt(0), tt(10)] {
        let error = build_at(&node, time).expect_err("prepared gate must reject the bad keyframe");
        invalid(&error, "max_input_luminance");
    }
    let error = validate_prepared(&node).expect_err("prepared schema gate rejects bad keyframe");
    invalid(&error, "max_input_luminance");
}

#[test]
fn gamut_mapping_lowers_to_one_fused_point_and_refuses_u8() {
    let fresh = active_node();
    let grade = node_grade(&fresh);
    let op = EffectRenderOp::GamutMapping { grade };
    assert_eq!(op.estimated_cost(), 4);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        0
    );
    assert!(crate::gpu_pipeline::spatial_pass_for(&op).is_none());

    // Operation names for diagnostics and the execution/temporal registries.
    assert_eq!(
        crate::execution::effect_render_op_name(&op),
        "gamut_mapping"
    );
    assert_eq!(crate::gpu_plan::operation_name(&op), "gamut_mapping");
    assert_eq!(
        crate::temporal_execution::render_op_name(&op),
        "gamut_mapping"
    );

    let expected = crate::EffectGpuPointOp::GamutMapping { grade };
    assert_eq!(
        crate::gpu_plan::lower_point_op(EffectGraphNodeId(0), &op).expect("point lowering"),
        expected
    );
    let compiled = compile_clip_effect_graph(std::slice::from_ref(&fresh), &[], tt(0), WS)
        .expect("compile active Gamut Mapping");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32,
        )
        .expect("GPU admission");
    let plan = lower_effect_graph_to_gpu_plan(&compiled).expect("compiled point lowering");
    assert_eq!(plan.operations(), &[expected]);
    assert!(
        apply_compiled_effect_graph(&[0u8; 4], 1, 1, &compiled, 0).is_err(),
        "compiled U8 route refuses the Float32 op"
    );

    // Raw RGBA8 op arm refuses explicitly with the op name and
    // `requires_float32`, without touching the buffer.
    let mut u8_buffer = vec![37u8; 4];
    let u8_error = crate::adjustment::apply_render_op(&mut u8_buffer, 1, 1, &op, 0)
        .expect_err("Gamut Mapping must refuse RGBA8");
    match u8_error {
        crate::EffectExecutionError::InvalidRenderParameter { op, parameter } => {
            assert_eq!(op, "gamut_mapping");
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
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::GamutMapping { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::GamutMapping { .. },
                        ..
                    }
            )
        })
        .expect("Gamut Mapping graph node");
    assert_eq!(
        crate::heterogeneous_execution::cpu_node_scratch_frames(node).expect("scratch accounting"),
        0
    );
}

#[test]
fn cpu_graph_kernel_parity_honours_alpha_cancellation_and_nonfinite_edges() {
    let node = active_node();
    let grader = node_grade(&node);
    let op = EffectRenderOp::GamutMapping { grade: grader };

    // A valid frame with zero, tiny, fractional and full coverage: the graph
    // CPU path must equal the frame helper pixel for pixel, including exact
    // alpha preservation and untouched transparent pixels.
    let width = 9usize;
    let height = 7usize;
    let original = test_frame(width, height);
    let graph_output = run_frame(&node, &original, width as u32, height as u32, tt(0));
    let mut reference = original.clone();
    assert!(gamut_mapping_frame_f32(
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
    // deterministic.
    let mut controlled = large.clone();
    let mut never_cancel = || Ok::<(), &'static str>(());
    assert!(crate::adjustment::apply_render_op_f32_controlled(
        &mut controlled,
        100,
        50,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut never_cancel,
    )
    .expect("controlled full run"));
    let mut frame = large.clone();
    assert!(gamut_mapping_frame_f32(&mut frame, 100, 50, &grader));
    assert_eq!(
        controlled, frame,
        "controlled op equals the frame helper bitwise"
    );

    // Extended HDR/negative and non-finite samples through the raw controlled
    // point helper: non-finite RGB is skipped bit-identically by `apply`, and
    // the shared point-grade gate skips non-positive alpha; alpha is preserved.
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
    let extended = grader.apply([1.25, -0.1, 0.5]);
    assert_eq!(
        [raw[0][0], raw[0][1], raw[0][2]],
        extended,
        "finite HDR/negative RGB is graded"
    );
    assert_eq!(raw[0][3], 1.0, "alpha preserved");
    assert_eq!(
        raw[7][..3],
        grader.apply([0.8, 0.2, 0.1]),
        "tiny positive coverage is processed"
    );
    assert_eq!(raw[7][3], 0.000_001);
}

// ---------------------------------------------------------------------------
// CMT-08 / COL-23 / CMT-02 remain separate and untouched
// ---------------------------------------------------------------------------

#[test]
fn gamut_limiter_color_compressor_and_color_transform_remain_distinct() {
    let gamut = EffectNode::with_defaults(EffectType::GamutCompression);
    let names = gamut
        .properties
        .iter()
        .map(|(_, property)| property.descriptor.schema.parameter_id.as_str().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(names.len(), 3);
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        [
            "mondrian.effect.builtin.gamut_compression.current_gamma",
            "mondrian.effect.builtin.gamut_compression.current_gamut",
            "mondrian.effect.builtin.gamut_compression.limiting_gamut",
        ]
    );
    let gamut_graph = build_effect_render_graph(std::slice::from_ref(&gamut), tt(0), WS)
        .expect("fresh CMT-08 builds");
    assert_eq!(
        gamut_op_count(&gamut_graph),
        0,
        "CMT-08 never emits Gamut Mapping"
    );
    assert!(
        gamut_graph.nodes.iter().any(|node| matches!(
            &node.kind,
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::GamutLimiter { .. }, .. }
                | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::GamutLimiter { .. }, .. }
        )),
        "fresh CMT-08 emits a GamutLimiter op"
    );
    assert_eq!(
        effect_definition(&EffectType::GamutCompression)
            .expect("Gamut Compression definition")
            .key(),
        "builtin.gamut_compression"
    );
    assert_eq!(
        gamut_mapping_grade_from_node(&gamut, tt(0), WS),
        Err(GamutMappingEffectError::WrongEffectType),
        "the new key does not accept a CMT-08 bag"
    );

    // COL-23 Color Compressor is untouched: six rows, tag 199/199, no mapping op.
    let compressor = EffectNode::with_defaults(EffectType::ColorCompressor);
    assert_eq!(compressor.properties.iter().count(), 6);
    let mut active_compressor = compressor.clone();
    active_compressor
        .set_static_value_by_parameter(
            &EffectType::ColorCompressor.parameter_id("saturation_compression").expect("id"),
            PropertyValue::Float(0.5),
        )
        .expect("active Color Compressor");
    let compressor_graph =
        build_effect_render_graph(std::slice::from_ref(&active_compressor), tt(0), WS)
            .expect("fresh COL-23 builds");
    assert_eq!(gamut_op_count(&compressor_graph), 0);
    let compressor_op = compressor_graph
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect { op, .. }
            | EffectGraphNodeKind::DomainEffect { op, .. }
                if matches!(op, EffectRenderOp::ColorCompressor { .. }) =>
            {
                Some(op)
            }
            _ => None,
        })
        .expect("fresh COL-23 emits ColorCompressor");
    assert_eq!(hash_tag(compressor_op), 199, "COL-23 hash tag stays 199");
    assert_eq!(shape_tag(compressor_op), 199, "COL-23 shape tag stays 199");
    assert_eq!(
        gamut_mapping_grade_from_node(&compressor, tt(0), WS),
        Err(GamutMappingEffectError::WrongEffectType)
    );

    // The eleven custom profile controls are independent of gamut mapping.
    let cst = EffectNode::with_defaults(EffectType::ColorSpaceTransform);
    assert_eq!(
        cst.properties.iter().count(),
        36,
        "CMT-02 includes custom primaries, white point and transfer controls"
    );
    for (parameter, expected_keys) in [
        (
            "tone_mapping_method",
            ["none", "reinhard", "hable", "aces"].as_slice(),
        ),
        (
            "gamut_mapping_method",
            ["none", "clip", "desaturate"].as_slice(),
        ),
    ] {
        let row = cst
            .properties
            .property(&EffectType::ColorSpaceTransform.property_path(parameter))
            .expect("CMT-02 menu row");
        assert_eq!(
            row.descriptor
                .schema
                .enum_options
                .iter()
                .map(|option| option.key.as_str())
                .collect::<Vec<_>>(),
            expected_keys,
            "CMT-02 {parameter} option table untouched"
        );
        assert!(
            !row.descriptor.schema.enum_options.iter().any(|option| matches!(
                option.key.as_str(),
                "adaptive_chroma" | "saturation_preserving" | "saturation_compression"
            )),
            "CMT-02 must not gain CMT-07 options"
        );
    }
    assert_eq!(
        effect_definition(&EffectType::ColorSpaceTransform)
            .expect("CMT-02 definition")
            .key(),
        "builtin.color_space_transform"
    );
    assert_eq!(
        gamut_mapping_grade_from_node(&cst, tt(0), WS),
        Err(GamutMappingEffectError::WrongEffectType)
    );

    // No `builtin.gamut_mapping` property identity leaks into any other
    // builtin effect, and the new effect exposes none of their keys.
    let fresh = EffectNode::with_defaults(EffectType::GamutMapping);
    for effect_type in effect_library_types() {
        if effect_type == EffectType::GamutMapping {
            continue;
        }
        let Ok(effect) = instantiate_effect_node(effect_type.clone()) else {
            continue;
        };
        assert!(
            effect.properties.iter().all(|(_, property)| {
                !property
                    .descriptor
                    .schema
                    .parameter_id
                    .as_str()
                    .starts_with("mondrian.effect.builtin.gamut_mapping.")
            }),
            "{effect_type:?} must not carry CMT-07 property identities"
        );
    }
    for foreign in [
        EffectType::GamutCompression,
        EffectType::ColorCompressor,
        EffectType::ColorSpaceTransform,
    ] {
        for parameter in GAMUT_MAPPING_PARAMETER_IDS {
            assert!(
                instantiate_effect_node(foreign.clone())
                    .expect("foreign definition")
                    .properties
                    .property(&EffectType::GamutMapping.property_path(parameter))
                    .is_none(),
                "{foreign:?} must not expose CMT-07 {parameter}"
            );
            assert!(
                fresh.properties.property(&foreign.property_path(parameter)).is_none(),
                "CMT-07 must not expose {foreign:?} {parameter}"
            );
        }
    }
    assert_ne!(
        EffectType::GamutMapping.key(),
        EffectType::GamutCompression.key(),
        "CMT-07 is a separate builtin, not a CMT-08 dialect"
    );
}
