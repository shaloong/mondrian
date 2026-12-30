//! CMT-08 Gamut Limiter v2 additive dialect: schema, frozen legacy, structural
//! dialect selection, validation, numeric reference, CPU graph execution,
//! placement, hashing and routing.
//!
//! This is the disclosed Mondrian clean-room contract: decode the chosen
//! transfer function, rotate current primaries -> working linear -> limiting
//! primaries, hard clip the target, rotate back and re-encode. The Stage A
//! and B1 menus retain their stored prefixes. Device admission covers the
//! same validated options, with a dedicated pass for the ordered matrices.

use std::hash::Hasher;

use crate::color_space_transform::matrix3_mul;
use crate::{
    apply_compiled_effect_graph, apply_compiled_effect_graph_rgba_f32, build_effect_render_graph,
    compile_clip_effect_graph, compile_reference_effect_graph,
    compiled_effect_graph_supports_rgba_f32, effect_definition,
    gamut_compression_uses_limiter_dialect, gamut_limiter_dialect, gamut_limiter_frame_f32,
    gamut_limiter_grade_from_node, instantiate_effect_node, lower_effect_graph_to_gpu_plan,
    EffectColorDomain, EffectDeterminism, EffectExecutionModes, EffectFloatFrameView,
    EffectFrameExtent, EffectGraphBuildError, EffectGraphNodeId, EffectGraphNodeKind, EffectNode,
    EffectNodeExt, EffectProcessingBackend, EffectRenderGraph, EffectRenderOp, EffectRenderPlan,
    EffectRoiPropagation, EffectTemporalInputExtent, EffectType, EffectValueFormat,
    EffectWorkingPrecision, GamutCompressionGrade, GamutLimiterDialect, GamutLimiterError,
    GamutLimiterGamma, GamutLimiterGamut, GamutLimiterGrade, GamutLimiterParameters,
    GamutLimiterResolvedGamma, GamutLimiterResolvedGamut,
    GAMUT_COMPRESSION_LEGACY_AMOUNT_PARAMETER, GAMUT_LIMITER_V2_PARAMETER_IDS,
};
use mondrian_core::{
    ColorFrameAlpha, ImageSampling, ParameterUnit, PropertyValue, PropertyValueType, TimelineTime,
    WorkingColorSpace,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("time")
}

fn path(p: &str) -> String {
    EffectType::GamutCompression.property_path(p)
}

fn id(p: &str) -> mondrian_core::ParameterId {
    EffectType::GamutCompression.parameter_id(p).expect("param id")
}

fn float(value: f32) -> PropertyValue {
    PropertyValue::Float(value)
}

fn menu(key: &str) -> PropertyValue {
    PropertyValue::Enum(key.to_owned())
}

fn fresh_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::GamutCompression);
    for (parameter, value) in params {
        effect
            .set_static_value_by_parameter(&id(parameter), value.clone())
            .expect("set fresh v2 param");
    }
    effect
}

fn fresh_limiter(current_gamut: &str, current_gamma: &str, limiting_gamut: &str) -> EffectNode {
    fresh_node(&[
        ("current_gamut", menu(current_gamut)),
        ("current_gamma", menu(current_gamma)),
        ("limiting_gamut", menu(limiting_gamut)),
    ])
}

fn legacy_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::GamutCompression);
    effect.properties = crate::effect::legacy_gamut_compression_properties();
    for (parameter, value) in params {
        effect
            .set_static_value_by_parameter(&id(parameter), value.clone())
            .expect("set legacy param");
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

/// Adds an unexpected stored property under a bogus canonical-looking path. The
/// descriptor itself is left unchanged so only the bag-key set is non-canonical.
fn with_extra_key(effect: &EffectNode) -> EffectNode {
    let mut value = serde_json::to_value(effect).expect("serialize effect");
    let amount = value["properties"]["properties"][path("amount")].clone();
    value["properties"]["properties"]
        .as_object_mut()
        .expect("property object")
        .insert(path("bogus"), amount);
    serde_json::from_value(value).expect("deserialize extra-key effect")
}

fn build(effect: &EffectNode) -> Result<EffectRenderGraph, EffectGraphBuildError> {
    build_effect_render_graph(std::slice::from_ref(effect), tt(0), WS)
}

fn build_in(
    effect: &EffectNode,
    working_color_space: WorkingColorSpace,
) -> Result<EffectRenderGraph, EffectGraphBuildError> {
    build_effect_render_graph(std::slice::from_ref(effect), tt(0), working_color_space)
}

fn limiter_op(graph: &EffectRenderGraph) -> Option<GamutLimiterGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::GamutLimiter { grade }, .. }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::GamutLimiter { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn limiter_op_count(graph: &EffectRenderGraph) -> usize {
    graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::GamutLimiter { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::GamutLimiter { .. },
                        ..
                    }
            )
        })
        .count()
}

fn legacy_op(graph: &EffectRenderGraph) -> Option<GamutCompressionGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::GamutCompression { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::GamutCompression { grade },
            ..
        } => Some(*grade),
        _ => None,
    })
}

fn node_grade(effect: &EffectNode) -> GamutLimiterGrade {
    limiter_op(&build(effect).expect("fresh v2 node compiles")).expect("Gamut Limiter op")
}

fn node_grade_in(effect: &EffectNode, working: WorkingColorSpace) -> GamutLimiterGrade {
    limiter_op(&build_in(effect, working).expect("fresh v2 node compiles"))
        .expect("Gamut Limiter op")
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

fn signature(effect: &EffectNode) -> u64 {
    compile_clip_effect_graph(std::slice::from_ref(effect), &[], tt(0), WS)
        .expect("compile")
        .signature_hash()
}

fn signature_in(effect: &EffectNode, working: WorkingColorSpace) -> u64 {
    compile_clip_effect_graph(std::slice::from_ref(effect), &[], tt(0), working)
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

fn assert_rgb_close(actual: [f32; 3], expected: [f32; 3], tolerance: f32, label: &str) {
    for channel in 0..3 {
        assert!(
            (actual[channel] - expected[channel]).abs() <= tolerance,
            "{label}: channel {channel}: expected {expected:?}, got {actual:?}"
        );
    }
}

fn matrix_vec(matrix: [[f32; 3]; 3], rgb: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|row| {
        matrix[row][0] * rgb[0] + matrix[row][1] * rgb[1] + matrix[row][2] * rgb[2]
    })
}

/// Rewrites one fresh Stage B1 node's three menu schemas to the requested enum
/// option counts. `[8, 7, 8]` is the frozen v2.0 fingerprint, `[9, 12, 9]` the
/// frozen Stage A fingerprint; any other mix models a mixed-generation bag.
fn truncate_menu_options(effect: &EffectNode, option_counts: [usize; 3]) -> EffectNode {
    let mut value = serde_json::to_value(effect).expect("serialize fresh v2 node");
    for ((parameter, full_count), retained) in [
        ("current_gamut", 11_usize),
        ("current_gamma", 14),
        ("limiting_gamut", 11),
    ]
    .into_iter()
    .zip(option_counts)
    {
        let options = value["properties"]["properties"][path(parameter)]["descriptor"]["schema"]
            ["enum_options"]
            .as_array_mut()
            .expect("menu enum options");
        assert_eq!(options.len(), full_count, "{parameter} fresh option count");
        options.truncate(retained);
    }
    serde_json::from_value(value).expect("deserialize truncated v2 menu schemas")
}

/// The frozen v2.0 schema generation: the fresh 9/12/9 menus truncated to
/// their old 8/7/8 option prefixes.
fn frozen_v20_menus(effect: &EffectNode) -> EffectNode {
    truncate_menu_options(effect, [8, 7, 8])
}

/// The frozen Stage A schema generation: the fresh 11/14/11 menus truncated to
/// their old 9/12/9 option prefixes.
fn frozen_stage_a_menus(effect: &EffectNode) -> EffectNode {
    truncate_menu_options(effect, [9, 12, 9])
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
    let fresh = EffectNode::with_defaults(EffectType::GamutCompression);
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

fn option_pairs(parameter: &str) -> Vec<(String, String, String)> {
    let fresh = EffectNode::with_defaults(EffectType::GamutCompression);
    fresh
        .properties
        .property(&path(parameter))
        .expect("menu row")
        .descriptor
        .schema
        .enum_options
        .iter()
        .map(|option| {
            (
                option.key.clone(),
                option.display_name.clone(),
                option.message_id.clone(),
            )
        })
        .collect()
}

#[test]
fn fresh_gamut_limiter_schema_has_amount_plus_three_non_animatable_menus_and_frozen_legacy() {
    let fresh = EffectNode::with_defaults(EffectType::GamutCompression);
    assert_eq!(
        fresh.properties.iter().count(),
        4,
        "one legacy amount + three v2 menus"
    );
    assert_eq!(
        default_grouped_schema(),
        vec![
            (
                "amount".to_owned(),
                "强度".to_owned(),
                "色域压缩".to_owned()
            ),
            (
                "current_gamut".to_owned(),
                "当前色域".to_owned(),
                "色域限制器".to_owned()
            ),
            (
                "current_gamma".to_owned(),
                "当前伽马".to_owned(),
                "色域限制器".to_owned()
            ),
            (
                "limiting_gamut".to_owned(),
                "限制色域到".to_owned(),
                "色域限制器".to_owned()
            ),
        ]
    );

    // Only the three workbook controls beyond the inert legacy amount exist.
    for absent in [
        "mode",
        "enabled",
        "strength",
        "warning_color",
        "max_clamp",
        "tone_mapping",
        "target_gamut",
        "gamma",
    ] {
        assert!(
            fresh.properties.property(&path(absent)).is_none(),
            "unexpected invented property {absent}"
        );
    }

    let property = |name: &str| {
        fresh
            .properties
            .property(&path(name))
            .expect("fresh property")
            .descriptor
            .clone()
    };
    assert_eq!(
        property("amount").schema.value_type,
        PropertyValueType::Float
    );
    assert_eq!(property("amount").schema.default_value, float(1.0));
    for name in ["current_gamut", "current_gamma", "limiting_gamut"] {
        let schema = &property(name).schema;
        assert_eq!(schema.value_type, PropertyValueType::Enum, "{name}");
        assert_eq!(schema.default_value, menu("timeline"), "{name} default");
        assert!(
            !schema.is_animatable,
            "{name} must be a non-animatable menu"
        );
        assert!(schema.numeric.is_none(), "{name} has no numeric contract");
        assert_eq!(schema.unit, ParameterUnit::Unitless, "{name} unit");
        assert_eq!(
            schema.message_id,
            format!("mondrian.effect.builtin.gamut_compression.{name}.label"),
            "{name} label address"
        );
    }
    assert!(property("amount").schema.is_animatable);
    let amount_contract = property("amount").schema.numeric.as_ref().expect("amount contract")[0];
    assert_eq!(amount_contract.hard_range.min, 0.0);
    assert_eq!(amount_contract.hard_range.max, 1.0);
    assert_eq!(amount_contract.step, Some(0.01));

    // The bounded Stage A/B1 menu vocabulary: timeline + 7 gamuts + DWG +
    // ARRI Wide Gamut 3/4, timeline + 6 SDR gammas + five Stage A transfer
    // functions + ARRI LogC3/LogC4.
    let gamut_menu = [
        ("timeline", "Use timeline"),
        ("rec709", "Rec.709"),
        ("srgb", "sRGB"),
        ("p3d65", "P3 D65"),
        ("p3dci", "P3 DCI"),
        ("rec2020", "Rec.2020"),
        ("aces_ap1", "ACES AP1"),
        ("aces_ap0", "ACES AP0"),
        ("davinci_wide_gamut", "DaVinci Wide Gamut"),
        ("arri_wide_gamut3", "ARRI Wide Gamut 3"),
        ("arri_wide_gamut4", "ARRI Wide Gamut 4"),
    ];
    let gamma_menu = [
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
    ];
    for (parameter, expected) in [
        ("current_gamut", &gamut_menu[..]),
        ("limiting_gamut", &gamut_menu[..]),
        ("current_gamma", &gamma_menu[..]),
    ] {
        let actual = option_pairs(parameter);
        assert_eq!(actual.len(), expected.len(), "{parameter} option count");
        for ((key, caption, message_id), (expected_key, expected_caption)) in
            actual.iter().zip(expected)
        {
            assert_eq!(key, expected_key, "{parameter} option order/key");
            assert_eq!(caption, expected_caption, "{parameter} fallback caption");
            assert_eq!(
                message_id,
                &format!("builtin.gamut_compression.{parameter}.{expected_key}")
            );
        }
    }
    assert_eq!(
        option_pairs("current_gamut").len()
            + option_pairs("current_gamma").len()
            + option_pairs("limiting_gamut").len(),
        36
    );
    assert_eq!(GamutLimiterGamut::ALL.len(), 11);
    assert_eq!(GamutLimiterGamma::ALL.len(), 14);
    for (key, gamut) in [
        ("arri_wide_gamut3", GamutLimiterGamut::ArriWideGamut3),
        ("arri_wide_gamut4", GamutLimiterGamut::ArriWideGamut4),
    ] {
        assert_eq!(GamutLimiterGamut::from_key(key), Some(gamut));
        assert_eq!(gamut.as_key(), key);
    }
    for (key, gamma) in [
        ("arri_logc3", GamutLimiterGamma::ArriLogc3),
        ("arri_logc4", GamutLimiterGamma::ArriLogc4),
    ] {
        assert_eq!(GamutLimiterGamma::from_key(key), Some(gamma));
        assert_eq!(gamma.as_key(), key);
    }

    // Frozen legacy schema: exactly the old amount descriptor, identical to the
    // amount row kept in the fresh bag; no v2 key is ever backfilled.
    let legacy = crate::effect::legacy_gamut_compression_properties();
    assert_eq!(legacy.iter().count(), 1);
    let legacy_amount = legacy.property(&path("amount")).expect("legacy amount");
    assert_eq!(legacy_amount.descriptor, property("amount"));
    assert_eq!(legacy_amount.descriptor.display_name, "强度");
    assert_eq!(
        legacy_amount.descriptor.ui_metadata.group_name.as_deref(),
        Some("色域压缩")
    );
    for parameter in GAMUT_LIMITER_V2_PARAMETER_IDS {
        assert!(
            legacy.property(&path(parameter)).is_none(),
            "legacy must not carry {parameter}"
        );
    }

    // The definition identity, title and categories are unchanged.
    let definition_effect =
        instantiate_effect_node(EffectType::GamutCompression).expect("instantiate");
    assert_eq!(definition_effect.properties.iter().count(), 4);
    assert_eq!(EffectType::GamutCompression.display_name(), "色域压缩");
    assert_eq!(
        EffectType::GamutCompression.key(),
        "builtin.gamut_compression"
    );
    let definition = effect_definition(&EffectType::GamutCompression).expect("definition");
    assert_eq!(
        definition.execution_contract().execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "the shared definition contract keeps legacy GPU admission"
    );
}

#[test]
fn legacy_amount_only_bag_is_frozen_across_schema_serialization_op_hash_route_and_pixels() {
    let legacy = legacy_node(&[("amount", float(0.25))]);
    assert_eq!(legacy.properties.iter().count(), 1);
    assert!(!gamut_compression_uses_limiter_dialect(&legacy));
    assert_eq!(
        gamut_limiter_dialect(&legacy),
        Ok(GamutLimiterDialect::Legacy)
    );
    assert_eq!(gamut_limiter_grade_from_node(&legacy, tt(0), WS), Ok(None));

    let graph = build(&legacy).expect("frozen legacy bag compiles");
    let legacy_grade = legacy_op(&graph).expect("legacy GamutCompression op");
    assert_eq!(legacy_grade.amount(), 0.25);
    assert_eq!(legacy_grade.working_color_space(), WS);
    assert_eq!(limiter_op(&graph), None);
    assert_eq!(limiter_op_count(&graph), 0);

    // Frozen tags/cost/scratch/requirements are untouched by the additive op.
    let op = EffectRenderOp::GamutCompression { grade: legacy_grade };
    assert_eq!(hash_tag(&op), 16, "legacy hash tag stays 16");
    assert_eq!(shape_tag(&op), 17, "legacy shape tag stays 17");
    assert_eq!(op.estimated_cost(), 1);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        0
    );
    let requirements = crate::graph::render_op_requirements(&op);
    assert_eq!(
        requirements.execution_modes,
        EffectExecutionModes::CPU_U8
            .union(EffectExecutionModes::CPU_F32)
            .union(EffectExecutionModes::GPU_F32),
        "legacy Gamut Compression keeps its raw CPU U8 path plus CPU/GPU Float32"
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
    assert!(crate::gpu_pipeline::spatial_pass_for(&op).is_none());

    // Legacy CPU Float pixels are exactly the frozen reference op, and the raw
    // RGBA8 op arm still transforms pixels.
    let width = 13u32;
    let height = 11u32;
    let pixels = test_frame(width as usize, height as usize);
    let actual = run_frame(&legacy, &pixels, width, height, tt(0));
    let reference = run_ops(vec![op.clone()], &pixels, width, height);
    assert_close(&actual, &reference, 1.0e-6, "legacy float pixels");
    assert_eq!(actual[0][0].to_bits(), reference[0][0].to_bits());
    let mut u8_input = Vec::with_capacity(5 * 5 * 4);
    for index in 0..25u8 {
        u8_input.extend_from_slice(&[index * 10, 255 - index * 8, index * 3, 255]);
    }
    // The untouched RGBA8 arm still calls the old ACES gamut compressor. Pure
    // red/blue at full amount move by a few UNORM codes (the stream gradient
    // above is already close to in-gamut and may round identically).
    let strong_grade = GamutCompressionGrade::new(1.0, WS).expect("strong legacy grade");
    let strong_op = EffectRenderOp::GamutCompression { grade: strong_grade };
    let strong_input = vec![
        255u8, 0, 0, 255, 0, 0, 255, 255, 0, 255, 0, 255, 255, 255, 255, 255,
    ];
    let mut raw_u8 = strong_input.clone();
    crate::adjustment::apply_render_op(&mut raw_u8, 2, 2, &strong_op, 0).expect("legacy raw u8");
    assert_ne!(
        raw_u8, strong_input,
        "legacy raw RGBA8 path still transforms pixels"
    );

    // The old amount-only graph still lowers to the fused GPU GamutCompression
    // point; the compiled legacy envelope keeps CPU+GPU admission. The raw
    // RGBA8 compiled route is refused at HEAD because the definition is
    // Float32 only.
    let compiled = compile_clip_effect_graph(std::slice::from_ref(&legacy), &[], tt(0), WS)
        .expect("legacy compile");
    assert!(compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        )
        .is_ok());
    let plan = lower_effect_graph_to_gpu_plan(&compiled).expect("legacy GPU plan");
    assert!(matches!(
        plan.operations(),
        [crate::EffectGpuPointOp::GamutCompression { .. }]
    ));
    assert!(apply_compiled_effect_graph(&u8_input, 5, 5, &compiled, 0).is_err());

    // The legacy bag serializes only its one amount property and is never
    // backfilled with v2 keys; reopening keeps the same old op and signature.
    let json = serde_json::to_value(&legacy).expect("serialize legacy");
    let bag = json["properties"]["properties"].as_object().expect("property map");
    assert_eq!(bag.len(), 1);
    assert!(bag.contains_key(&path("amount")));
    for parameter in GAMUT_LIMITER_V2_PARAMETER_IDS {
        assert!(
            !bag.contains_key(&path(parameter)),
            "legacy JSON grew {parameter}"
        );
    }
    let reopened: EffectNode = serde_json::from_value(json).expect("deserialize legacy");
    assert_eq!(reopened.properties.iter().count(), 1);
    for parameter in GAMUT_LIMITER_V2_PARAMETER_IDS {
        assert!(reopened.properties.property(&path(parameter)).is_none());
    }
    let reopened_graph = build(&reopened).expect("reopened legacy compiles");
    assert_eq!(
        legacy_op(&reopened_graph).map(GamutCompressionGrade::amount),
        Some(0.25)
    );
    assert_eq!(limiter_op(&reopened_graph), None);
    assert_eq!(signature(&legacy), signature(&reopened));

    // Old bounds still use the old op, and zero amount emits nothing.
    assert!(legacy_op(&build(&legacy_node(&[("amount", float(0.0))])).expect("zero")).is_none());
    assert_eq!(
        legacy_op(&build(&legacy_node(&[("amount", float(1.0))])).expect("one"))
            .map(GamutCompressionGrade::amount),
        Some(1.0)
    );

    // The frozen schema validates legacy and fresh bags; a tampered legacy
    // descriptor fails against the frozen contract, not the fresh v2 schema.
    let definition = effect_definition(&EffectType::GamutCompression).expect("definition");
    crate::prepared::validate_effect_schema_in_project(&legacy, &definition, None)
        .expect("frozen legacy validates");
    crate::prepared::validate_effect_schema_in_project(&fresh_node(&[]), &definition, None)
        .expect("fresh v2 validates");
    let mut tampered_legacy = serde_json::to_value(&legacy).expect("serialize legacy");
    tampered_legacy["properties"]["properties"][path("amount")]["descriptor"]["schema"]
        ["default_value"] = serde_json::json!({"Float": 0.5});
    let tampered_legacy: EffectNode =
        serde_json::from_value(tampered_legacy).expect("deserialize tampered legacy");
    let error =
        crate::prepared::validate_effect_schema_in_project(&tampered_legacy, &definition, None)
            .expect_err("tampered legacy schema must fail");
    invalid(&error, "frozen contract");
    invalid(&error, "amount");
}

#[test]
fn fresh_default_node_emits_one_gamut_limiter_op_and_cpu_pixels_match_frame_kernel() {
    let fresh = fresh_node(&[]);
    assert!(gamut_compression_uses_limiter_dialect(&fresh));
    assert_eq!(
        gamut_limiter_dialect(&fresh),
        Ok(GamutLimiterDialect::Limiter)
    );
    let default_grade = GamutLimiterGrade::new(GamutLimiterParameters::default(), WS);
    assert_eq!(node_grade(&fresh), default_grade);
    assert_eq!(
        gamut_limiter_grade_from_node(&fresh, tt(0), WS),
        Ok(Some(default_grade))
    );

    let graph = build(&fresh).expect("default fresh node compiles");
    assert_eq!(limiter_op(&graph), Some(default_grade));
    assert_eq!(limiter_op_count(&graph), 1);
    assert_eq!(
        legacy_op(&graph),
        None,
        "fresh default must not emit the legacy op"
    );

    // Default timeline clamp: out-of-range channels land on 0/1, in-range
    // channels and alpha are bit-preserved; zero coverage keeps hidden RGB.
    let width = 19u32;
    let height = 13u32;
    let pixels = test_frame(width as usize, height as usize);
    let actual = run_frame(&fresh, &pixels, width, height, tt(0));
    let mut expected = pixels.clone();
    assert!(gamut_limiter_frame_f32(
        &mut expected,
        width,
        height,
        &default_grade
    ));
    assert_close(
        &actual,
        &expected,
        1.0e-6,
        "default graph vs CPU frame kernel",
    );
    for (index, (input, output)) in pixels.iter().zip(&actual).enumerate() {
        assert_eq!(
            output[3], input[3],
            "pixel {index} alpha is straight passthrough"
        );
        if input[3].clamp(0.0, 1.0) <= 0.0 {
            assert_eq!(
                output[..3],
                input[..3],
                "pixel {index} zero-coverage RGB untouched"
            );
        } else {
            for channel in 0..3 {
                assert_eq!(
                    output[channel],
                    input[channel].clamp(0.0, 1.0),
                    "pixel {index} channel {channel}"
                );
            }
        }
    }
    assert_ne!(
        actual, pixels,
        "the default limiter clamps out-of-range test pixels"
    );

    // The raw op reference path and the compiled graph agree bit for bit.
    let reference = run_ops(
        vec![EffectRenderOp::GamutLimiter { grade: default_grade }],
        &pixels,
        width,
        height,
    );
    assert_eq!(actual, reference);

    // It is not silently the old amount op, and default fresh differs from the
    // frozen legacy default (amount 1 is active there).
    let legacy_default = legacy_node(&[]);
    assert!(legacy_op(&build(&legacy_default).expect("legacy default compiles")).is_some());
    assert_eq!(
        limiter_op(&build(&legacy_default).expect("legacy default compiles")),
        None
    );
    assert_ne!(signature(&fresh), signature(&legacy_default));

    // A fresh v2 bag serializes all four properties, reopens with the same
    // menus and keeps the exact same op, signature and pixels. The legacy
    // amount is carried but remains inert after the round trip.
    let mut serialized = serde_json::to_value(&fresh).expect("serialize fresh");
    let bag = serialized["properties"]["properties"].as_object_mut().expect("property map");
    assert_eq!(bag.len(), 4, "fresh JSON carries amount + three menus");
    for parameter in std::iter::once("amount").chain(GAMUT_LIMITER_V2_PARAMETER_IDS) {
        assert!(
            bag.contains_key(&path(parameter)),
            "fresh JSON missing {parameter}"
        );
    }
    let reopened: EffectNode =
        serde_json::from_value(serialized).expect("deserialize fresh v2 node");
    assert_eq!(reopened.properties.iter().count(), 4);
    for (parameter, key) in [
        ("current_gamut", "timeline"),
        ("current_gamma", "timeline"),
        ("limiting_gamut", "timeline"),
    ] {
        assert_eq!(
            reopened
                .properties
                .property(&path(parameter))
                .expect("reopened menu")
                .static_value(),
            &menu(key),
            "reopened {parameter}"
        );
    }
    assert_eq!(node_grade(&reopened), default_grade);
    assert_eq!(signature(&reopened), signature(&fresh));
    assert_eq!(run_frame(&reopened, &pixels, width, height, tt(0)), actual);
}

#[test]
fn dialect_selection_is_structural_and_requires_complete_fresh_bag() {
    let fresh = fresh_node(&[]);
    let legacy = legacy_node(&[]);

    // Legacy with any amount stays legacy; any v2 key selects v2.
    for amount in [0.0, 0.9, 1.0] {
        let legacy_strong = legacy_node(&[("amount", float(amount))]);
        assert!(!gamut_compression_uses_limiter_dialect(&legacy_strong));
        assert_eq!(
            gamut_limiter_dialect(&legacy_strong),
            Ok(GamutLimiterDialect::Legacy)
        );
        assert_eq!(
            gamut_limiter_grade_from_node(&legacy_strong, tt(0), WS),
            Ok(None)
        );
        let graph = build(&legacy_strong).expect("legacy compiles");
        assert_eq!(limiter_op(&graph), None);
    }

    // All three v2 keys are present in the fresh bag; the legacy amount is
    // inert even at 0 or 1 and never suppresses the limiter op.
    for amount in [0.0, 1.0] {
        let with_amount = fresh_node(&[("amount", float(amount))]);
        assert!(gamut_compression_uses_limiter_dialect(&with_amount));
        assert_eq!(
            gamut_limiter_dialect(&with_amount),
            Ok(GamutLimiterDialect::Limiter)
        );
        assert_eq!(node_grade(&with_amount), node_grade(&fresh));
        assert_eq!(limiter_op_count(&build(&with_amount).expect("compiles")), 1);
    }

    // Partial fresh bag: each missing v2 key is a structural error.
    for parameter in GAMUT_LIMITER_V2_PARAMETER_IDS {
        let partial = remove(&fresh, parameter);
        assert!(gamut_compression_uses_limiter_dialect(&partial));
        assert_eq!(
            gamut_limiter_dialect(&partial),
            Err(GamutLimiterError::MissingParameter { parameter })
        );
        assert_eq!(
            gamut_limiter_grade_from_node(&partial, tt(0), WS),
            Err(GamutLimiterError::MissingParameter { parameter })
        );
        let error = build(&partial).expect_err("partial bag must fail");
        invalid(&error, "missing parameter");
        invalid(&error, parameter);
    }

    // The legacy amount is still required in the fresh bag.
    let missing_amount = remove(&fresh, "amount");
    assert!(gamut_compression_uses_limiter_dialect(&missing_amount));
    assert_eq!(
        gamut_limiter_dialect(&missing_amount),
        Err(GamutLimiterError::MissingParameter {
            parameter: GAMUT_COMPRESSION_LEGACY_AMOUNT_PARAMETER
        })
    );
    invalid(
        &build(&missing_amount).expect_err("missing amount fails"),
        "amount",
    );

    // Extra keys fail closed on both dialects; a legacy bag with no amount is
    // incomplete rather than implicitly zero.
    for (effect, label) in [
        (with_extra_key(&fresh), "fresh extra"),
        (with_extra_key(&legacy), "legacy extra"),
    ] {
        assert_eq!(
            gamut_limiter_dialect(&effect),
            Err(GamutLimiterError::MixedDialect),
            "{label}"
        );
        let error = build(&effect).expect_err("extra key must fail");
        invalid(&error, "legacy amount-only");
        invalid(&error, "complete fresh v2");
    }
    let empty_legacy = remove(&legacy, "amount");
    assert_eq!(
        gamut_limiter_dialect(&empty_legacy),
        Err(GamutLimiterError::MissingParameter {
            parameter: GAMUT_COMPRESSION_LEGACY_AMOUNT_PARAMETER
        })
    );

    // Legacy + a single v2 key is still a mixed/partial v2 bag, never an
    // editable legacy row and never auto-upgraded.
    let mixed = fresh_node(&[("amount", float(0.5))]);
    let mixed_partial = remove(&mixed, "current_gamma");
    assert_eq!(
        gamut_limiter_dialect(&mixed_partial),
        Err(GamutLimiterError::MissingParameter { parameter: "current_gamma" })
    );

    // Wrong effect type is rejected explicitly.
    // (Use another builtin node; its parameter ids cannot satisfy this dialect.)
    let other = EffectNode::with_defaults(EffectType::HighlightRecovery);
    assert!(!gamut_compression_uses_limiter_dialect(&other));
    assert_eq!(
        gamut_limiter_dialect(&other),
        Err(GamutLimiterError::WrongEffectType)
    );
    assert_eq!(
        gamut_limiter_grade_from_node(&other, tt(0), WS),
        Err(GamutLimiterError::WrongEffectType)
    );
}

#[test]
fn v2_validation_names_failed_parameter_and_fails_closed() {
    let fresh = fresh_node(&[]);
    let definition = effect_definition(&EffectType::GamutCompression).expect("definition");

    let cases: &[(&str, serde_json::Value, &str)] = &[
        (
            "current_gamut",
            serde_json::json!({"Float": 0.5}),
            "unsupported value type",
        ),
        (
            "current_gamut",
            serde_json::json!({"Bool": true}),
            "unsupported value type",
        ),
        (
            "current_gamma",
            serde_json::json!({"Float": 1.0}),
            "unsupported value type",
        ),
        (
            "limiting_gamut",
            serde_json::json!({"Bool": false}),
            "unsupported value type",
        ),
        (
            "current_gamut",
            serde_json::json!({"Enum": "aces_cc"}),
            "unknown menu option",
        ),
        (
            "current_gamut",
            serde_json::json!({"Enum": "pq"}),
            "unknown menu option",
        ),
        (
            "current_gamut",
            serde_json::json!({"Enum": ""}),
            "unknown menu option",
        ),
        (
            "current_gamma",
            serde_json::json!({"Enum": "aces_ap1"}),
            "unknown menu option",
        ),
        (
            "current_gamma",
            serde_json::json!({"Enum": "gamma_2_3"}),
            "unknown menu option",
        ),
        (
            "limiting_gamut",
            serde_json::json!({"Enum": "dwg"}),
            "unknown menu option",
        ),
        (
            "limiting_gamut",
            serde_json::json!({"Enum": "timeline "}),
            "unknown menu option",
        ),
    ];
    for (parameter, value, needle) in cases {
        let tampered = replace(&fresh, parameter, value.clone());
        let error =
            gamut_limiter_grade_from_node(&tampered, tt(0), WS).expect_err("malformed menu");
        assert!(
            error.to_string().contains(parameter),
            "{error} should name {parameter}"
        );
        assert!(
            error.to_string().contains(needle),
            "{error} should mention {needle}"
        );
        let build_error = build(&tampered).expect_err("malformed v2 menu must fail closed");
        invalid(&build_error, parameter);
        invalid(&build_error, needle);
        let prepared_error =
            crate::prepared::validate_effect_schema_in_project(&tampered, &definition, None)
                .expect_err("prepared validation must reject malformed v2 menu");
        invalid(&prepared_error, parameter);
    }

    // A tampered fresh descriptor (schema default changed) is rejected against
    // the bound definition even when its stored static value is still valid.
    let mut tampered_schema = serde_json::to_value(&fresh).expect("serialize fresh");
    tampered_schema["properties"]["properties"][path("current_gamut")]["descriptor"]["schema"]
        ["default_value"] = serde_json::json!({"Enum": "rec709"});
    let tampered_schema: EffectNode = serde_json::from_value(tampered_schema).expect("deserialize");
    let error =
        crate::prepared::validate_effect_schema_in_project(&tampered_schema, &definition, None)
            .expect_err("tampered fresh schema must fail");
    invalid(&error, "current_gamut");
    invalid(&error, "differs from the bound definition");

    // Validation follows the definition-stable parameter identity, not the
    // canonical path: a placed fresh node with a namespaced path still works.
    let mut placed = fresh_node(&[]);
    placed.instantiate_for_clip("色域限制器".to_owned());
    crate::prepared::validate_effect_schema_in_project(&placed, &definition, None)
        .expect("placed fresh node validates");
}

#[test]
fn gamut_limiter_cpu_graph_matches_numeric_reference_vectors() {
    // Rec.2020 pure green clamped to P3-D65 and returned to Rec.2020: the
    // clean-room reference vector from the design contract.
    let rec2020_to_p3d65 = fresh_limiter("timeline", "timeline", "p3d65");
    let grade = node_grade_in(&rec2020_to_p3d65, WorkingColorSpace::LinearRec2020);
    assert_eq!(
        grade.resolved_current_gamut(),
        GamutLimiterResolvedGamut::Cmt02(crate::ColorSpaceTransformSpace::Rec2020)
    );
    assert_eq!(
        grade.resolved_limiting_gamut(),
        GamutLimiterResolvedGamut::Cmt02(crate::ColorSpaceTransformSpace::P3D65)
    );
    let pixels = [[0.0, 1.0, 0.0, 1.0], [0.0, 1.0, 0.0, 0.5]];
    let output = run_frame_in(
        &rec2020_to_p3d65,
        &pixels,
        2,
        1,
        tt(0),
        WorkingColorSpace::LinearRec2020,
    );
    let expected_reference = [0.198_597, 0.941_777, 0.017_602];
    assert_rgb_close(
        output[0][..3].try_into().expect("rgb"),
        expected_reference,
        1.0e-4,
        "Rec.2020 -> P3-D65",
    );
    assert_rgb_close(
        output[1][..3].try_into().expect("rgb"),
        expected_reference,
        1.0e-4,
        "alpha-independent",
    );
    assert_eq!(output[0][3], 1.0);
    assert_eq!(output[1][3], 0.5);

    // Same pair with a Rec.709 working space and explicit current gamut.
    let explicit = fresh_limiter("rec2020", "linear", "p3d65");
    let explicit_grade = node_grade_in(&explicit, WS);
    let explicit_output = run_frame(&explicit, &[[0.0, 1.0, 0.0, 1.0]], 1, 1, tt(0));
    assert_rgb_close(
        explicit_output[0][..3].try_into().expect("rgb"),
        expected_reference,
        1.0e-4,
        "explicit Rec.2020 -> P3-D65",
    );
    let kernel_output = {
        let mut frame = vec![[0.0, 1.0, 0.0, 1.0]];
        assert!(gamut_limiter_frame_f32(&mut frame, 1, 1, &explicit_grade));
        frame[0][..3].try_into().expect("rgb")
    };
    assert_rgb_close(
        kernel_output,
        expected_reference,
        1.0e-4,
        "frame kernel reference",
    );

    // Always-on CAT02 white-point adaptation keeps neutrals neutral for DCI
    // and ACES targets. Compare against both the direct grade and graph.
    for (limiting, gamma) in [
        ("p3dci", "linear"),
        ("aces_ap1", "linear"),
        ("aces_ap0", "srgb"),
    ] {
        let neutral = fresh_limiter("rec709", gamma, limiting);
        let pixels = [[0.5, 0.5, 0.5, 1.0], [0.18, 0.18, 0.18, 1.0]];
        let output = run_frame(&neutral, &pixels, 2, 1, tt(0));
        for (actual, input) in output.iter().zip(&pixels) {
            assert_rgb_close(
                actual[..3].try_into().expect("rgb"),
                [input[0]; 3],
                1.0e-4,
                limiting,
            );
        }
    }

    // P3-D65 in-cube colours round-trip through the larger Rec.2020 boundary
    // without clipping; current gamut is honoured on both sides.
    let p3d65_to_rec2020 = fresh_limiter("p3d65", "linear", "rec2020");
    let pixels = [
        [0.8, 0.2, 0.1, 1.0],
        [0.1, 0.8, 0.3, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [0.5, 0.5, 0.5, 1.0],
    ];
    let output = run_frame(&p3d65_to_rec2020, &pixels, 4, 1, tt(0));
    for (actual, input) in output.iter().zip(&pixels) {
        assert_rgb_close(
            actual[..3].try_into().expect("rgb"),
            [input[0], input[1], input[2]],
            2.0e-5,
            "P3-D65 -> Rec.2020 round trip",
        );
    }

    // Every transfer function decodes and re-encodes in-range values within
    // f32 round-trip tolerance, and all clamp out-of-range encoded values.
    for gamma in GamutLimiterGamma::ALL {
        let node = fresh_limiter("rec709", gamma.as_key(), "rec709");
        let grade = node_grade(&node);
        for value in [0.0, 0.02, 0.18, 0.5, 0.8, 1.0] {
            let output = grade.apply([value; 3]);
            for channel in output {
                assert!(
                    (channel - value).abs() <= 1.0e-6,
                    "{gamma:?} round trip of {value}: {channel}"
                );
            }
            let graph_pixel = run_frame(&node, &[[value, value, value, 1.0]], 1, 1, tt(0))[0];
            assert_rgb_close(
                graph_pixel[..3].try_into().expect("rgb"),
                [value; 3],
                1.0e-6,
                "graph transfer round trip",
            );
        }
        let clamped = run_frame(&node, &[[-0.2, 2.0, 0.5, 1.0]], 1, 1, tt(0))[0];
        assert_rgb_close(
            [clamped[0], clamped[1], clamped[2]],
            [0.0, 1.0, 0.5],
            1.0e-6,
            "transfer clamp",
        );
    }

    // timeline gamma resolves to Linear and therefore matches an explicit
    // linear choice on pixels (the hash stays distinct).
    for (timeline_node, linear_node) in [
        (
            fresh_limiter("rec709", "timeline", "p3d65"),
            fresh_limiter("rec709", "linear", "p3d65"),
        ),
        (
            fresh_limiter("timeline", "timeline", "p3d65"),
            fresh_limiter("timeline", "linear", "p3d65"),
        ),
    ] {
        let pixels = [[1.25, -0.1, 0.5, 1.0], [0.5, 0.25, 0.1, 0.5]];
        assert_eq!(
            run_frame(&timeline_node, &pixels, 2, 1, tt(0)),
            run_frame(&linear_node, &pixels, 2, 1, tt(0)),
            "timeline gamma output equals explicit linear"
        );
        assert_ne!(
            signature(&timeline_node),
            signature(&linear_node),
            "timeline and linear menu keys hash apart"
        );
    }

    // timeline gamut resolves to the working primaries and matches the
    // explicit same-named working gamut on pixels for every working space.
    for (working, explicit_key) in [
        (WorkingColorSpace::LinearRec709, "rec709"),
        (WorkingColorSpace::LinearRec2020, "rec2020"),
        (WorkingColorSpace::LinearP3D65, "p3d65"),
        (WorkingColorSpace::AcesCg, "aces_ap1"),
    ] {
        let timeline_node = fresh_limiter("timeline", "linear", "p3d65");
        let explicit_node = fresh_limiter(explicit_key, "linear", "p3d65");
        let pixels = [[1.2, 0.4, -0.2, 1.0], [0.3, 0.7, 0.2, 0.75]];
        assert_eq!(
            run_frame_in(&timeline_node, &pixels, 2, 1, tt(0), working),
            run_frame_in(&explicit_node, &pixels, 2, 1, tt(0), working),
            "{working:?}: timeline gamut equals explicit working gamut"
        );
        assert_ne!(
            signature_in(&timeline_node, working),
            signature_in(&explicit_node, working)
        );
    }

    // Default timeline clamps in every working space, and default in-range
    // pixels are bit-identical.
    for working in [
        WorkingColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg,
    ] {
        let default_node = fresh_node(&[]);
        let output = run_frame_in(
            &default_node,
            &[[1.25, -0.1, 0.5, 1.0], [0.5, 0.25, 0.1, 1.0]],
            2,
            1,
            tt(0),
            working,
        );
        assert_eq!(
            [output[0][0], output[0][1], output[0][2]],
            [1.0, 0.0, 0.5],
            "{working:?}"
        );
        assert_eq!(
            output[1],
            [0.5, 0.25, 0.1, 1.0],
            "{working:?} in-range bit identity"
        );
    }
}

#[test]
fn gamut_limiter_tags_cost_scratch_requirements_names_and_device_admission() {
    let default_grade = GamutLimiterGrade::new(GamutLimiterParameters::default(), WS);
    let op = EffectRenderOp::GamutLimiter { grade: default_grade };
    assert_eq!(
        hash_tag(&op),
        196,
        "CMT-08 hash tag is the first free tag after STY-17"
    );
    assert_eq!(shape_tag(&op), 196, "CMT-08 shape tag is 196");
    assert_eq!(op.estimated_cost(), 2);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        0
    );

    // The legacy pair keeps its old tags/cost/scratch; the new pair is distinct.
    let legacy_grade = GamutCompressionGrade::new(0.25, WS).expect("legacy grade");
    let legacy_op = EffectRenderOp::GamutCompression { grade: legacy_grade };
    assert_eq!(hash_tag(&legacy_op), 16);
    assert_eq!(shape_tag(&legacy_op), 17);
    assert_eq!(legacy_op.estimated_cost(), 1);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&legacy_op),
        0
    );
    assert_ne!(hash_tag(&op), hash_tag(&legacy_op));
    assert_ne!(shape_tag(&op), shape_tag(&legacy_op));
    for consumed in [16u8, 17, 194, 195] {
        assert_ne!(hash_tag(&op), consumed);
        assert_ne!(shape_tag(&op), consumed);
    }

    // The dedicated pass preserves the per-pixel CPU contract.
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
        crate::EffectResourceLifetime::Frame
    );
    let pass = crate::gpu_pipeline::spatial_pass_for(&op).expect("dedicated pass");
    assert_eq!(pass.name(), "gamut_limiter");
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (0, 0));

    // Operation names for diagnostics and the temporal/heterogeneous registries.
    assert_eq!(
        crate::execution::effect_render_op_name(&op),
        "gamut_limiter"
    );
    assert_eq!(crate::gpu_plan::operation_name(&op), "gamut_limiter");
    assert_eq!(
        crate::temporal_execution::render_op_name(&op),
        "gamut_limiter"
    );
    assert_eq!(
        crate::execution::effect_render_op_name(&legacy_op),
        "gamut_compression"
    );

    // A single fused point cannot hold all four row-major transforms.
    let lowered = crate::gpu_plan::lower_point_op(EffectGraphNodeId(0), &op)
        .expect_err("Gamut Limiter must not lower to a GPU point op");
    assert!(matches!(
        lowered,
        crate::EffectGpuPlanBlocker::UnsupportedOperation { op: "gamut_limiter", .. }
    ));

    // A fresh graph works on either Float32 backend, including the default clamp.
    let fresh = fresh_node(&[]);
    let compiled = compile_clip_effect_graph(std::slice::from_ref(&fresh), &[], tt(0), WS)
        .expect("compile default Gamut Limiter");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32,
        )
        .expect("Float32 device admission");
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
    assert!(matches!(
        pipeline.stages(),
        [crate::EffectGpuStage::Spatial { pass: actual, .. }] if actual == &pass
    ));
    assert!(
        lower_effect_graph_to_gpu_plan(&compiled).is_err(),
        "the point-only API must refuse to drop dedicated stages"
    );
    let u8_route = apply_compiled_effect_graph(&[0u8; 4], 1, 1, &compiled, 0);
    assert!(
        u8_route.is_err(),
        "compiled U8 route refuses the Float32 op"
    );

    // The raw RGBA8 op arm refuses explicitly with op name/requires_float32 and
    // leaves the buffer untouched.
    let mut u8_buffer = vec![37u8; 4];
    let u8_error = crate::adjustment::apply_render_op(&mut u8_buffer, 1, 1, &op, 0)
        .expect_err("Gamut Limiter must refuse RGBA8");
    match u8_error {
        crate::EffectExecutionError::InvalidRenderParameter { op, parameter } => {
            assert_eq!(op, "gamut_limiter");
            assert_eq!(parameter, "requires_float32");
        }
        other => panic!("unexpected u8 error: {other:?}"),
    }
    assert_eq!(u8_buffer, vec![37u8; 4]);

    // Heterogeneous CPU scratch accounting sees no frame-owned planes.
    let graph = build(&fresh).expect("default graph");
    let node = graph
        .nodes
        .iter()
        .find(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::GamutLimiter { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::GamutLimiter { .. },
                        ..
                    }
            )
        })
        .expect("Gamut Limiter graph node");
    assert_eq!(
        crate::heterogeneous_execution::cpu_node_scratch_frames(node).expect("scratch accounting"),
        0
    );
}

#[test]
fn gamut_limiter_authored_pipeline_retains_transfer_and_working_space() {
    for space in [
        WorkingColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg,
    ] {
        for gamma in GamutLimiterGamma::ALL {
            let limiter = fresh_limiter("aces_ap0", gamma.as_key(), "rec709");
            let nodes = [
                EffectNode::with_defaults(EffectType::Invert),
                limiter,
                EffectNode::with_defaults(EffectType::Invert),
            ];
            let compiled = compile_clip_effect_graph(&nodes, &[], tt(0), space).unwrap();
            let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
            let [crate::EffectGpuStage::PointOps { .. }, crate::EffectGpuStage::Spatial {
                pass: crate::EffectGpuSpatialPass::GamutLimiter { grade },
                ..
            }, crate::EffectGpuStage::PointOps { .. }] = pipeline.stages()
            else {
                panic!("limiter lost its stage boundary: {:?}", pipeline.stages());
            };
            assert_eq!(**grade, node_grade_in(&nodes[1], space));
            assert_eq!(grade.working_color_space(), space);
            assert_eq!(grade.resolved_current_gamma(), gamma.resolve());
        }
    }
}

#[test]
fn hash_includes_three_menus_and_working_space_and_ignores_legacy_amount() {
    let default = fresh_node(&[]);
    let default_grade = node_grade(&default);
    let default_signature = signature(&default);
    let default_op = EffectRenderOp::GamutLimiter { grade: default_grade };
    let default_bytes = op_hash_bytes(&default_op);

    // Changing any of the three effective menus or the working space changes
    // the grade, the op hash and the compiled clip signature.
    for (parameter, key) in [
        ("current_gamut", "p3d65"),
        ("current_gamut", "aces_ap0"),
        ("current_gamut", "davinci_wide_gamut"),
        ("current_gamut", "arri_wide_gamut3"),
        ("current_gamut", "arri_wide_gamut4"),
        ("current_gamma", "srgb"),
        ("current_gamma", "gamma_2_4"),
        ("current_gamma", "gamma_2_5"),
        ("current_gamma", "acescct"),
        ("current_gamma", "davinci_intermediate"),
        ("current_gamma", "st2084"),
        ("current_gamma", "rec2100_hlg"),
        ("current_gamma", "arri_logc3"),
        ("current_gamma", "arri_logc4"),
        ("limiting_gamut", "p3d65"),
        ("limiting_gamut", "rec2020"),
        ("limiting_gamut", "davinci_wide_gamut"),
        ("limiting_gamut", "arri_wide_gamut3"),
        ("limiting_gamut", "arri_wide_gamut4"),
    ] {
        let changed = fresh_node(&[(parameter, menu(key))]);
        assert_ne!(node_grade(&changed), default_grade, "{parameter}={key}");
        assert_ne!(signature(&changed), default_signature, "{parameter}={key}");
        assert_eq!(
            hash_tag(&EffectRenderOp::GamutLimiter { grade: node_grade(&changed) }),
            196
        );
    }
    for working in [
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg,
    ] {
        let changed = node_grade_in(&default, working);
        assert_ne!(changed, default_grade);
        assert_ne!(signature_in(&default, working), default_signature);
        assert_ne!(
            op_hash_bytes(&EffectRenderOp::GamutLimiter { grade: changed }),
            default_bytes
        );
    }

    // The op hash bytes begin with tag 196 followed by the three menu tags.
    assert_eq!(&default_bytes[..4], &[196, 0, 0, 0]);
    let menu_changed = fresh_node(&[
        ("current_gamut", menu("rec709")),
        ("current_gamma", menu("srgb")),
        ("limiting_gamut", menu("p3d65")),
    ]);
    let changed_bytes =
        op_hash_bytes(&EffectRenderOp::GamutLimiter { grade: node_grade(&menu_changed) });
    assert_eq!(&changed_bytes[..4], &[196, 1, 2, 3]);
    assert_ne!(changed_bytes, default_bytes);

    // Stage A appends tags 8 and 8..11 inside the existing menu state only:
    // the op tag stays 196 and the legacy tag bytes above are unchanged.
    let new_tags = fresh_node(&[
        ("current_gamut", menu("davinci_wide_gamut")),
        ("current_gamma", menu("rec2100_hlg")),
        ("limiting_gamut", menu("davinci_wide_gamut")),
    ]);
    let new_tag_bytes =
        op_hash_bytes(&EffectRenderOp::GamutLimiter { grade: node_grade(&new_tags) });
    assert_eq!(&new_tag_bytes[..4], &[196, 8, 11, 8]);
    for (gamma, tag) in [
        ("gamma_2_5", 7_u8),
        ("acescct", 8),
        ("davinci_intermediate", 9),
        ("st2084", 10),
        ("rec2100_hlg", 11),
        ("arri_logc3", 12),
        ("arri_logc4", 13),
    ] {
        let node = fresh_node(&[("current_gamma", menu(gamma))]);
        let bytes = op_hash_bytes(&EffectRenderOp::GamutLimiter { grade: node_grade(&node) });
        assert_eq!(bytes[2], tag, "current_gamma tag for {gamma}");
    }

    // Stage B1 appends gamut tags 9/10 and gamma tags 12/13 inside the same
    // menu hash state; the op tag stays 196 and the old tag bytes above are
    // unchanged.
    let b1_tags = fresh_node(&[
        ("current_gamut", menu("arri_wide_gamut3")),
        ("current_gamma", menu("arri_logc4")),
        ("limiting_gamut", menu("arri_wide_gamut4")),
    ]);
    assert_eq!(
        &op_hash_bytes(&EffectRenderOp::GamutLimiter { grade: node_grade(&b1_tags) })[..4],
        &[196, 9, 13, 10]
    );
    for (key, tag) in [("arri_wide_gamut3", 9_u8), ("arri_wide_gamut4", 10)] {
        for parameter in ["current_gamut", "limiting_gamut"] {
            let node = fresh_node(&[(parameter, menu(key))]);
            let bytes = op_hash_bytes(&EffectRenderOp::GamutLimiter { grade: node_grade(&node) });
            let tag_index = if parameter == "current_gamut" { 1 } else { 3 };
            assert_eq!(bytes[tag_index], tag, "{parameter} tag for {key}");
        }
    }

    // Legacy tag bytes stay pinned exactly as before Stage A.
    let legacy_tags = fresh_node(&[
        ("current_gamut", menu("aces_ap0")),
        ("current_gamma", menu("gamma_2_6")),
        ("limiting_gamut", menu("aces_ap1")),
    ]);
    assert_eq!(
        &op_hash_bytes(&EffectRenderOp::GamutLimiter { grade: node_grade(&legacy_tags) })[..4],
        &[196, 7, 6, 6]
    );

    // The legacy amount is inert in v2: editing it changes neither pixels nor
    // the grade, op hash or cache signature.
    let amount_zero = fresh_node(&[("amount", float(0.0))]);
    let amount_one = fresh_node(&[("amount", float(1.0))]);
    for effect in [&amount_zero, &amount_one] {
        assert_eq!(
            limiter_op(&build(effect).expect("compiles")),
            Some(default_grade)
        );
        assert_eq!(signature(effect), default_signature);
    }
    let pixels = test_frame(19, 13);
    assert_eq!(
        run_frame(&default, &pixels, 19, 13, tt(0)),
        run_frame(&amount_one, &pixels, 19, 13, tt(0))
    );
}

#[test]
fn placement_namespacing_keeps_dialect_selection_and_inert_amount_handling() {
    let mut fresh = fresh_node(&[]);
    fresh.instantiate_for_clip("色域限制器".to_owned());
    assert!(
        fresh
            .properties
            .iter()
            .all(|(stored_path, _)| stored_path != path("current_gamut")
                && !stored_path.starts_with("effect.gamut_compression.")),
        "clip placement must namespace authoring paths"
    );
    assert!(gamut_compression_uses_limiter_dialect(&fresh));
    assert_eq!(
        gamut_limiter_dialect(&fresh),
        Ok(GamutLimiterDialect::Limiter)
    );
    assert_eq!(
        gamut_limiter_grade_from_node(&fresh, tt(0), WS),
        Ok(Some(GamutLimiterGrade::new(
            GamutLimiterParameters::default(),
            WS
        )))
    );
    let graph = build(&fresh).expect("placed fresh node compiles");
    assert_eq!(
        limiter_op(&graph),
        Some(GamutLimiterGrade::new(
            GamutLimiterParameters::default(),
            WS
        ))
    );
    assert_eq!(limiter_op_count(&graph), 1);
    assert_eq!(legacy_op(&graph), None);

    let width = 19usize;
    let height = 13usize;
    let pixels = test_frame(width, height);
    let mut expected = pixels.clone();
    let grade = GamutLimiterGrade::new(GamutLimiterParameters::default(), WS);
    assert!(gamut_limiter_frame_f32(
        &mut expected,
        width as u32,
        height as u32,
        &grade
    ));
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
        limiter_op(&build(&edited).expect("edited compiles")),
        Some(grade)
    );
    assert_eq!(signature(&edited), signature(&fresh));
    assert_eq!(
        run_frame(&edited, &pixels, width as u32, height as u32, tt(0)),
        run_frame(&fresh, &pixels, width as u32, height as u32, tt(0))
    );

    // A placed legacy amount-only bag stays legacy and emits the old op.
    let mut legacy = legacy_node(&[("amount", float(0.25))]);
    legacy.instantiate_for_clip("色域压缩".to_owned());
    assert!(!gamut_compression_uses_limiter_dialect(&legacy));
    assert_eq!(
        gamut_limiter_dialect(&legacy),
        Ok(GamutLimiterDialect::Legacy)
    );
    assert_eq!(gamut_limiter_grade_from_node(&legacy, tt(0), WS), Ok(None));
    let graph = build(&legacy).expect("placed legacy compiles");
    assert_eq!(
        legacy_op(&graph).map(GamutCompressionGrade::amount),
        Some(0.25)
    );
    assert_eq!(limiter_op(&graph), None);
    assert!(legacy
        .properties
        .iter()
        .all(|(_, property)| property.descriptor.parameter_id() == &id("amount")));
}

#[test]
fn cancellation_chunking_alpha_and_non_finite_edges_hold_at_graph_and_kernel_level() {
    // Chunked controlled execution honours a cancellation checkpoint; a full
    // run still matches the independent frame kernel and is deterministic.
    let grade = node_grade(&fresh_node(&[]));
    let op = EffectRenderOp::GamutLimiter { grade };
    let original = vec![[1.25, -0.1, 0.5, 1.0]; 5_000];
    let mut chunked = original.clone();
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
        "5000 pixels split into two 4096-chunk checkpoints"
    );

    let mut unchunked = original.clone();
    let mut never_cancel = || Ok::<(), &'static str>(());
    let applied = crate::adjustment::apply_render_op_f32_controlled(
        &mut unchunked,
        100,
        50,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut never_cancel,
    )
    .expect("controlled full run");
    assert!(applied);
    let reference = run_ops(vec![op], &original, 100, 50);
    assert_close(&unchunked, &reference, 1.0e-6, "chunked vs reference graph");
    let mut frame = original;
    assert!(gamut_limiter_frame_f32(&mut frame, 100, 50, &grade));
    assert_close(&unchunked, &frame, 1.0e-6, "chunked vs frame kernel");

    // Direct frame-kernel + raw controlled-op checks: non-finite RGB passes
    // through unchanged; alpha and non-positive coverage follow the shared
    // point-grade gate. NaN alpha is not positive coverage. (The public Float32
    // frame contract rejects non-finite samples before graph admission, so the
    // graph-level positive-gate probe below uses a valid finite frame.)
    let pixels = [
        [f32::NAN, 0.2, 0.3, 1.0],
        [0.2, f32::INFINITY, 0.3, 1.0],
        [0.2, 0.3, f32::NEG_INFINITY, 1.0],
        [1.25, -0.1, 0.5, 0.0],
        [1.25, -0.1, 0.5, -0.25],
        [1.25, -0.1, 0.5, f32::NAN],
        [1.25, -0.1, 0.5, 0.000_001],
        [1.25, -0.1, 0.5, 1.5],
    ];
    let mut kernel_output = pixels;
    assert!(gamut_limiter_frame_f32(&mut kernel_output, 8, 1, &grade));
    for index in 0..3 {
        for channel in 0..4 {
            assert_eq!(
                kernel_output[index][channel].to_bits(),
                pixels[index][channel].to_bits(),
                "non-finite pixel {index} channel {channel}"
            );
        }
    }
    assert_eq!(
        kernel_output[3], pixels[3],
        "zero coverage hidden RGB untouched"
    );
    assert_eq!(
        kernel_output[4], pixels[4],
        "negative coverage hidden RGB untouched"
    );
    for channel in 0..4 {
        assert_eq!(
            kernel_output[5][channel].to_bits(),
            pixels[5][channel].to_bits(),
            "NaN coverage hidden RGB and alpha untouched (channel {channel})"
        );
    }
    assert_eq!(
        kernel_output[6][..3],
        [1.0, 0.0, 0.5],
        "tiny positive coverage is processed"
    );
    assert_eq!(kernel_output[6][3], pixels[6][3]);
    assert_eq!(
        kernel_output[7][..3],
        [1.0, 0.0, 0.5],
        "alpha above one still processes straight RGB"
    );
    assert_eq!(
        kernel_output[7][3], 1.5,
        "alpha is not clamped by the point grade"
    );

    let raw_op = EffectRenderOp::GamutLimiter { grade };
    let mut raw = pixels.to_vec();
    let mut never_cancel = || Ok::<(), &'static str>(());
    assert!(crate::adjustment::apply_render_op_f32_controlled(
        &mut raw,
        8,
        1,
        ImageSampling::UNIT_SQUARE,
        &raw_op,
        0,
        &mut never_cancel,
    )
    .expect("raw controlled op"));
    for (index, (actual, expected)) in raw.iter().zip(&kernel_output).enumerate() {
        for channel in 0..4 {
            assert_eq!(
                actual[channel].to_bits(),
                expected[channel].to_bits(),
                "raw controlled op vs frame kernel: pixel {index} channel {channel}"
            );
        }
    }

    // Graph-level positive-coverage gate on a contract-valid finite frame.
    let graph_pixels = [
        [1.25, -0.1, 0.5, 0.0],
        [1.25, -0.1, 0.5, 0.000_001],
        [0.5, 0.25, 0.1, 1.0],
        [1.25, -0.1, 0.5, 0.5],
    ];
    let mut graph_expected = graph_pixels;
    assert!(gamut_limiter_frame_f32(&mut graph_expected, 4, 1, &grade));
    assert_eq!(
        run_frame(&fresh_node(&[]), &graph_pixels, 4, 1, tt(0)),
        graph_expected,
        "graph applies the same positive-coverage gate as the frame kernel"
    );
}

#[test]
#[allow(clippy::excessive_precision)] // design reference constants are quoted at full precision
fn stage_a_davinci_wide_gamut_matches_whitepaper_matrices_and_reference_vectors() {
    let dwg = GamutLimiterResolvedGamut::DavinciWideGamut;
    let p3d65 = GamutLimiterResolvedGamut::Cmt02(crate::ColorSpaceTransformSpace::P3D65);

    assert_eq!(dwg.white(), (0.3127, 0.3290));
    let rgb_to_xyz = dwg.rgb_to_xyz();
    assert_eq!(
        rgb_to_xyz,
        [
            [0.700_622_4, 0.148_774_82, 0.101_058_72],
            [0.274_118_5, 0.873_631_9, -0.147_750_41],
            [-0.098_962_91, -0.137_895_33, 1.325_915_9],
        ]
    );
    for (row, expected) in rgb_to_xyz.iter().zip([0.950_455_93_f32, 1.0, 1.089_057_75]) {
        let sum: f32 = row.iter().sum();
        assert!(
            (sum - expected).abs() <= 1.0e-6,
            "DWG row sum {sum} must equal D65 XYZ {expected}"
        );
    }
    let identity = matrix3_mul(dwg.xyz_to_rgb(), rgb_to_xyz);
    for (row, expected_row) in
        identity.iter().zip([[1.0_f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])
    {
        for (actual, expected) in row.iter().zip(expected_row) {
            assert!(
                (actual - expected).abs() <= 1.0e-5,
                "DWG RGB<->XYZ inverse identity: {actual} vs {expected}"
            );
        }
    }

    let dwg_to_p3d65 = matrix3_mul(p3d65.xyz_to_rgb(), rgb_to_xyz);
    let expected_dwg_to_p3d65 = [
        [1.531_543_951, -0.387_185_044, -0.144_358_812],
        [-0.100_317_833, 1.413_254_841, -0.312_937_034],
        [-0.090_461_936, -0.193_163_602, 1.283_625_492],
    ];
    for (row, expected_row) in dwg_to_p3d65.iter().zip(expected_dwg_to_p3d65) {
        for (actual, expected) in row.iter().zip(expected_row) {
            assert!(
                (actual - expected).abs() <= 1.0e-4,
                "DWG -> P3-D65 matrix: {actual} vs {expected}"
            );
        }
    }
    let p3d65_to_dwg = matrix3_mul(dwg.xyz_to_rgb(), p3d65.rgb_to_xyz());
    let expected_p3d65_to_dwg = [
        [0.673_517_159, 0.201_591_537, 0.124_891_252],
        [0.060_329_126, 0.750_034_187, 0.189_636_710],
        [0.056_543_796, 0.127_074_187, 0.816_382_053],
    ];
    for (row, expected_row) in p3d65_to_dwg.iter().zip(expected_p3d65_to_dwg) {
        for (actual, expected) in row.iter().zip(expected_row) {
            assert!(
                (actual - expected).abs() <= 1.0e-4,
                "P3-D65 -> DWG matrix: {actual} vs {expected}"
            );
        }
    }

    let node = fresh_limiter("davinci_wide_gamut", "linear", "p3d65");
    let grade = node_grade(&node);
    assert_eq!(grade.resolved_current_gamut(), dwg);
    assert_eq!(grade.resolved_limiting_gamut(), p3d65);
    assert_rgb_close(
        grade.apply([0.0, 1.0, 0.0]),
        [0.201_592, 0.750_034, 0.127_074],
        1.0e-4,
        "DWG -> P3-D65 green",
    );
    assert_rgb_close(
        grade.apply([1.0, 0.0, 0.0]),
        [0.673_517, 0.060_329, 0.056_544],
        1.0e-4,
        "DWG -> P3-D65 red",
    );
    assert_rgb_close(
        grade.apply([0.5, 0.5, 0.5]),
        [0.5, 0.5, 0.5],
        2.0e-5,
        "DWG neutral",
    );

    let pixels = [
        [0.0, 1.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [0.5, 0.5, 0.5, 0.75],
    ];
    let frame = run_frame(&node, &pixels, 3, 1, tt(0));
    assert_rgb_close(
        frame[0][..3].try_into().expect("rgb"),
        [0.201_592, 0.750_034, 0.127_074],
        1.0e-4,
        "DWG green graph",
    );
    assert_rgb_close(
        frame[1][..3].try_into().expect("rgb"),
        [0.673_517, 0.060_329, 0.056_544],
        1.0e-4,
        "DWG red graph",
    );
    assert_rgb_close(
        frame[2][..3].try_into().expect("rgb"),
        [0.5, 0.5, 0.5],
        2.0e-5,
        "DWG neutral graph",
    );

    // The explicit pair compiles to the same pixels for every working space.
    let samples = [
        [0.0, 1.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [0.5, 0.5, 0.5, 1.0],
        [0.2, 0.8, 0.4, 1.0],
        [0.8, 0.2, 0.1, 1.0],
    ];
    let baseline = run_frame_in(
        &node,
        &samples,
        5,
        1,
        tt(0),
        WorkingColorSpace::LinearRec709,
    );
    for working in [
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg,
    ] {
        let output = run_frame_in(&node, &samples, 5, 1, tt(0), working);
        assert_close(
            &output,
            &baseline,
            1.0e-5,
            &format!("DWG explicit pair independent of {working:?}"),
        );
    }

    // Same-gamut DWG skips the matrices and is an exact channel clamp.
    let same = node_grade(&fresh_limiter(
        "davinci_wide_gamut",
        "linear",
        "davinci_wide_gamut",
    ));
    assert_eq!(same.resolved_current_gamut(), dwg);
    assert_eq!(same.resolved_limiting_gamut(), dwg);
    assert_eq!(same.apply([1.25, -0.1, 0.5]), [1.0, 0.0, 0.5]);
    assert_eq!(same.apply([0.5, 0.25, 0.1]), [0.5, 0.25, 0.1]);
}

#[test]
#[allow(clippy::excessive_precision)] // design reference constants are quoted at full precision
fn stage_a_acescct_curve_bounds_and_reference_vectors_match_the_contract() {
    let gamma = GamutLimiterGamma::Acescct.resolve();
    assert_eq!(gamma, GamutLimiterResolvedGamma::Acescct);
    let bounds = gamma.clip_bounds();
    assert!(
        (bounds.0 + 0.006_916_877_6).abs() <= 1.0e-6,
        "ACEScct lower bound {bounds:?}"
    );
    assert!(
        (bounds.1 - 222.860_944_2).abs() <= 1.0e-4,
        "ACEScct upper bound {bounds:?}"
    );
    assert!((gamma.encode_rgb([0.18; 3])[0] - 0.413_588_402_5).abs() <= 1.0e-7);
    assert!((gamma.encode_rgb([0.0; 3])[0] - 0.072_905_534_2).abs() <= 1.0e-7);
    assert!((gamma.decode_rgb([0.0; 3])[0] + 0.006_916_877_6).abs() <= 1.0e-7);
    assert!((gamma.decode_rgb([1.0; 3])[0] - 222.860_944_2).abs() <= 1.0e-4);
    assert!((gamma.decode_rgb([0.155_251_141_552_511; 3])[0] - 0.007_812_5).abs() <= 1.0e-6);

    let same = node_grade(&fresh_limiter("rec709", "acescct", "rec709"));
    assert!(!same.encoded_clamp());
    assert_eq!(same.clip_bounds(), bounds);
    for value in [0.0_f32, 0.02, 0.18, 0.5, 0.8, 1.0] {
        let output = same.apply([value; 3]);
        for channel in output {
            assert!(
                (channel - value).abs() <= 1.0e-6,
                "ACEScct round trip of {value}: {channel}"
            );
        }
    }
    // Code 0.8 decodes to linear 19.65, so the old linear [0,1] clamp would
    // collapse it to code 1.0; the code-domain contract keeps it at 0.8.
    assert!(
        (same.apply([0.8; 3])[0] - 0.8).abs() <= 1.0e-6,
        "ACEScct code 0.8 must survive outside the linear [0,1] cube"
    );
    assert_rgb_close(
        same.apply([-0.2, 2.0, 0.5]),
        [0.0, 1.0, 0.5],
        1.0e-6,
        "ACEScct code clamp",
    );

    let node = fresh_limiter("rec2020", "acescct", "p3d65");
    let cross = node_grade(&node);
    let expected = [0.866_880, 0.995_060, 0.667_201];
    assert_rgb_close(
        cross.apply([0.0, 1.0, 0.0]),
        expected,
        2.0e-4,
        "ACEScct Rec.2020 -> P3-D65",
    );
    let frame = run_frame(&node, &[[0.0, 1.0, 0.0, 1.0]], 1, 1, tt(0));
    assert_rgb_close(
        [frame[0][0], frame[0][1], frame[0][2]],
        expected,
        2.0e-4,
        "ACEScct graph",
    );
}

#[test]
#[allow(clippy::excessive_precision)] // design reference constants are quoted at full precision
fn stage_a_davinci_intermediate_curve_bounds_and_reference_vectors_match_the_contract() {
    let gamma = GamutLimiterGamma::DavinciIntermediate.resolve();
    assert_eq!(gamma, GamutLimiterResolvedGamma::DavinciIntermediate);
    let bounds = gamma.clip_bounds();
    assert_eq!(bounds.0, 0.0);
    assert!(
        (bounds.1 - 100.000_012_3).abs() <= 1.0e-3,
        "DaVinci Intermediate upper bound {bounds:?}"
    );
    for (linear, expected) in [
        (0.18_f32, 0.336_043_272_4_f32),
        (1.0, 0.513_837_441_1),
        (10.0, 0.756_598_982_8),
        (100.0, 1.0),
    ] {
        let encoded = gamma.encode_rgb([linear; 3])[0];
        assert!(
            (encoded - expected).abs() <= 1.0e-6,
            "DaVinci Intermediate encode({linear}) = {encoded}, expected {expected}"
        );
    }
    assert!((gamma.decode_rgb([1.0; 3])[0] - 100.000_012_3).abs() <= 1.0e-3);
    assert!((gamma.encode_rgb([0.0; 3])[0] - 0.0).abs() <= 1.0e-7);

    let same = node_grade(&fresh_limiter("rec709", "davinci_intermediate", "rec709"));
    assert!(!same.encoded_clamp());
    assert_eq!(same.clip_bounds(), bounds);
    for value in [0.0_f32, 0.02, 0.18, 0.5, 0.8, 1.0] {
        let output = same.apply([value; 3]);
        for channel in output {
            assert!(
                (channel - value).abs() <= 1.0e-6,
                "DaVinci Intermediate round trip of {value}: {channel}"
            );
        }
    }
    // Code 0.8 and code 1.0 are both dark-on-linear values above 1.0; a linear
    // [0,1] clamp would turn code 0.8 into encode(1.0) = 0.5138, not 0.8.
    assert!(
        (same.apply([0.8; 3])[0] - 0.8).abs() <= 1.0e-6,
        "DaVinci Intermediate code 0.8 must survive"
    );
    assert!(
        (same.apply([1.0; 3])[0] - 1.0).abs() <= 1.0e-6,
        "DaVinci Intermediate code 1.0 must survive"
    );
    assert_rgb_close(
        same.apply([-0.2, 2.0, 0.5]),
        [0.0, 1.0, 0.5],
        1.0e-6,
        "DaVinci Intermediate code clamp",
    );

    let node = fresh_limiter("rec2020", "davinci_intermediate", "p3d65");
    let cross = node_grade(&node);
    let expected = [0.829_108, 0.993_658, 0.573_283];
    assert_rgb_close(
        cross.apply([0.0, 1.0, 0.0]),
        expected,
        2.0e-4,
        "DaVinci Intermediate Rec.2020 -> P3-D65",
    );
    let frame = run_frame(&node, &[[0.0, 1.0, 0.0, 1.0]], 1, 1, tt(0));
    assert_rgb_close(
        [frame[0][0], frame[0][1], frame[0][2]],
        expected,
        2.0e-4,
        "DaVinci Intermediate graph",
    );
}

#[test]
#[allow(clippy::excessive_precision)] // design reference constants are quoted at full precision
fn stage_a_st2084_curve_bounds_and_reference_vectors_match_the_contract() {
    let gamma = GamutLimiterGamma::St2084.resolve();
    assert_eq!(gamma, GamutLimiterResolvedGamma::St2084);
    let bounds = gamma.clip_bounds();
    assert_eq!(bounds.0, 0.0);
    assert!((bounds.1 - 1.0).abs() <= 1.0e-7);
    for (nits, expected) in [
        (100.0_f32, 0.508_078_4_f32),
        (1000.0, 0.751_827_1),
        (10_000.0, 1.0),
    ] {
        let encoded = gamma.encode_rgb([nits / 10_000.0; 3])[0];
        assert!(
            (encoded - expected).abs() <= 1.0e-6,
            "ST2084 {nits} nit code {encoded}, expected {expected}"
        );
    }
    assert!((gamma.decode_rgb([0.508_078_4; 3])[0] - 0.01).abs() <= 1.0e-6);
    assert_eq!(gamma.decode_rgb([-0.2; 3]), [0.0; 3]);
    assert_eq!(gamma.decode_rgb([2.0; 3]), [1.0; 3]);
    assert_eq!(gamma.decode_rgb([0.0; 3]), [0.0; 3]);
    assert_eq!(gamma.decode_rgb([1.0; 3]), [1.0; 3]);
    assert!((gamma.encode_rgb([-1.0; 3])[0] - 0.000_000_73).abs() <= 1.0e-6);
    assert_eq!(gamma.encode_rgb([2.0; 3]), [1.0; 3]);

    let same = node_grade(&fresh_limiter("rec709", "st2084", "rec709"));
    assert!(!same.encoded_clamp());
    assert_eq!(same.clip_bounds(), bounds);
    for value in [0.0_f32, 0.02, 0.18, 0.5, 0.8, 1.0] {
        let output = same.apply([value; 3]);
        for channel in output {
            assert!(
                (channel - value).abs() <= 1.0e-6,
                "ST2084 round trip of {value}: {channel}"
            );
        }
    }
    assert_rgb_close(
        same.apply([-0.2, 2.0, 0.5]),
        [0.0, 1.0, 0.5],
        1.0e-6,
        "ST2084 code clamp",
    );
    assert_eq!(same.apply([10.0; 3]), [1.0; 3]);

    let node = fresh_limiter("rec2020", "st2084", "p3d65");
    let cross = node_grade(&node);
    let expected = [0.826_658, 0.993_714, 0.565_833];
    assert_rgb_close(
        cross.apply([0.0, 1.0, 0.0]),
        expected,
        2.0e-4,
        "ST2084 Rec.2020 -> P3-D65",
    );
    let frame = run_frame(&node, &[[0.0, 1.0, 0.0, 1.0]], 1, 1, tt(0));
    assert_rgb_close(
        [frame[0][0], frame[0][1], frame[0][2]],
        expected,
        2.0e-4,
        "ST2084 graph",
    );
}

#[test]
fn stage_a_rec2100_hlg_ootf_bounds_and_reference_vectors_match_the_contract() {
    let gamma = GamutLimiterGamma::Rec2100Hlg.resolve();
    assert_eq!(gamma, GamutLimiterResolvedGamma::Rec2100Hlg);
    assert_rgb_close(
        gamma.encode_rgb([0.5, 0.2, 0.1]),
        [0.912_078, 0.737_227, 0.593_308],
        1.0e-5,
        "HLG OETF reference",
    );
    let red_code = gamma.encode_rgb([1.0, 0.0, 0.0]);
    assert!(
        red_code[0] > 1.0,
        "pure display red must encode above code 1: {red_code:?}"
    );
    assert_rgb_close(red_code, [1.040_708, 0.0, 0.0], 1.0e-5, "HLG red code");
    assert!(red_code.iter().all(|value| value.is_finite()));
    assert_eq!(gamma.decode_rgb([0.0; 3]), [0.0; 3]);
    assert_eq!(gamma.encode_rgb([0.0; 3]), [0.0; 3]);
    assert_eq!(gamma.encode_rgb([-1.0; 3]), [0.0; 3]);
    assert!(
        gamma.encode_rgb([f32::MAX; 3]).iter().all(|value| value.is_finite()),
        "finite huge HLG target must not leak non-finite codes"
    );

    let same = node_grade(&fresh_limiter("rec709", "rec2100_hlg", "rec709"));
    assert!(same.encoded_clamp());
    assert_eq!(same.clip_bounds(), (0.0, 1.0));
    for code in [0.1_f32, 0.5, 0.75, 1.0] {
        assert_eq!(
            same.apply([code; 3]),
            [code; 3],
            "HLG same-gamut neutral code {code} must be bit-identical"
        );
    }
    assert_eq!(same.apply([-0.2, 2.0, 0.5]), [0.0, 1.0, 0.5]);

    let node = fresh_limiter("rec2020", "rec2100_hlg", "p3d65");
    let cross = node_grade(&node);
    let green = cross.apply([0.0, 1.0, 0.0]);
    assert_rgb_close(
        green,
        [0.691_786, 0.988_390, 0.229_410],
        2.0e-4,
        "HLG Rec.2020 -> P3-D65 green",
    );
    let frame = run_frame(&node, &[[0.0, 1.0, 0.0, 1.0]], 1, 1, tt(0));
    assert_rgb_close(
        [frame[0][0], frame[0][1], frame[0][2]],
        green,
        1.0e-6,
        "HLG graph matches the grade",
    );

    // Show the target code really crosses 1.0 and is clamped in code space:
    // the unclamped target red code is 1.0449, and the limiter output stays
    // inside code [0,1].
    let rec2020 = GamutLimiterResolvedGamut::Cmt02(crate::ColorSpaceTransformSpace::Rec2020);
    let p3d65 = GamutLimiterResolvedGamut::Cmt02(crate::ColorSpaceTransformSpace::P3D65);
    let rec2020_to_p3d65 = matrix3_mul(p3d65.xyz_to_rgb(), rec2020.rgb_to_xyz());
    let target_red = gamma.encode_rgb(matrix_vec(
        rec2020_to_p3d65,
        gamma.decode_rgb([1.0, 0.0, 0.0]),
    ));
    assert!(
        target_red[0] > 1.0,
        "unclamped HLG target red code {target_red:?} must exceed 1"
    );
    let target_green = gamma.encode_rgb(matrix_vec(
        rec2020_to_p3d65,
        gamma.decode_rgb([0.0, 1.0, 0.0]),
    ));
    assert!(
        target_green[1] > 1.0,
        "unclamped HLG target green code {target_green:?} must exceed 1"
    );
    let red = cross.apply([1.0, 0.0, 0.0]);
    assert!(
        red.iter().all(|channel| channel.is_finite() && *channel <= 1.0),
        "HLG target-code clamp must keep the final output in [0,1]: {red:?}"
    );
    assert_rgb_close(
        red,
        [0.952_288, 0.374_841, 0.066_289],
        2.0e-4,
        "HLG Rec.2020 -> P3-D65 saturated red",
    );
}

#[test]
fn stage_a_gamma_2_5_is_signed_power_with_the_frozen_endpoints() {
    let gamma = GamutLimiterGamma::Gamma25.resolve();
    assert_eq!(gamma, GamutLimiterResolvedGamma::Gamma25);
    assert_eq!(gamma.clip_bounds(), (0.0, 1.0));
    let grade = node_grade(&fresh_limiter("rec709", "gamma_2_5", "rec709"));
    assert!(!grade.encoded_clamp());
    for value in [0.0_f32, 0.02, 0.18, 0.5, 0.8, 1.0] {
        let output = grade.apply([value; 3]);
        for channel in output {
            assert!(
                (channel - value).abs() <= 1.0e-6,
                "Gamma 2.5 round trip of {value}: {channel}"
            );
        }
    }
    assert_rgb_close(
        grade.apply([-0.2, 2.0, 0.5]),
        [0.0, 1.0, 0.5],
        1.0e-6,
        "Gamma 2.5 clamp",
    );
    assert!((gamma.decode_rgb([-0.2; 3])[0] + 0.2_f32.powf(2.5)).abs() <= 1.0e-7);
    assert!((gamma.encode_rgb([-0.2; 3])[0] + 0.2_f32.powf(0.4)).abs() <= 1.0e-7);
}

#[test]
#[allow(clippy::excessive_precision)] // design reference constants are quoted at full precision
fn stage_b1_arri_wide_gamut_matrices_neutrals_and_interconversion_match_the_contract() {
    let awg3 = GamutLimiterResolvedGamut::ArriWideGamut3;
    let awg4 = GamutLimiterResolvedGamut::ArriWideGamut4;
    let p3d65 = GamutLimiterResolvedGamut::Cmt02(crate::ColorSpaceTransformSpace::P3D65);

    for gamut in [awg3, awg4] {
        assert_eq!(gamut.white(), (0.3127, 0.3290));
    }
    let awg3_rgb_to_xyz = awg3.rgb_to_xyz();
    assert_eq!(
        awg3_rgb_to_xyz,
        [
            [0.638_008, 0.214_704, 0.097_744],
            [0.291_954, 0.823_841, -0.115_795],
            [0.002_798, -0.067_034, 1.153_294],
        ]
    );
    let awg4_rgb_to_xyz = awg4.rgb_to_xyz();
    assert_eq!(
        awg4_rgb_to_xyz,
        [
            [0.704_858_3, 0.129_760_3, 0.115_837_31],
            [0.254_524_18, 0.781_477_73, -0.036_001_91],
            [0.0, 0.0, 1.089_057_8],
        ]
    );
    for (name, rgb_to_xyz, xyz_to_rgb) in [
        ("AWG3", awg3_rgb_to_xyz, awg3.xyz_to_rgb()),
        ("AWG4", awg4_rgb_to_xyz, awg4.xyz_to_rgb()),
    ] {
        for (row, expected) in rgb_to_xyz.iter().zip([0.950_455_93_f32, 1.0, 1.089_057_75]) {
            let sum: f32 = row.iter().sum();
            assert!(
                (sum - expected).abs() <= 1.0e-6,
                "{name} row sum {sum} must equal D65 XYZ {expected}"
            );
        }
        let identity = matrix3_mul(xyz_to_rgb, rgb_to_xyz);
        for (row, expected_row) in
            identity.iter().zip([[1.0_f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])
        {
            for (actual, expected) in row.iter().zip(expected_row) {
                assert!(
                    (actual - expected).abs() <= 1.0e-5,
                    "{name} RGB<->XYZ inverse identity: {actual} vs {expected}"
                );
            }
        }
    }

    // f64 references for the ARRI matrices relative to D65 P3 and each other.
    let assert_matrix_near = |actual: [[f32; 3]; 3], expected: [[f32; 3]; 3], label: &str| {
        for (row, expected_row) in actual.iter().zip(expected) {
            for (value, expected_value) in row.iter().zip(expected_row) {
                assert!(
                    (value - expected_value).abs() <= 1.0e-4,
                    "{label}: {value} vs {expected_value}"
                );
            }
        }
    };
    assert_matrix_near(
        matrix3_mul(awg4.xyz_to_rgb(), awg3.rgb_to_xyz()),
        [
            [0.889_256, 0.128_898, -0.018_155],
            [0.084_083, 1.009_392, -0.093_475],
            [0.002_569, -0.061_552, 1.058_983],
        ],
        "AWG3 -> AWG4",
    );
    assert_matrix_near(
        matrix3_mul(awg3.xyz_to_rgb(), awg4.rgb_to_xyz()),
        [
            [1.138_221, -0.144_940, 0.006_719],
            [-0.095_585, 1.008_229, 0.087_357],
            [-0.008_317, 0.058_954, 0.949_363],
        ],
        "AWG4 -> AWG3",
    );
    assert_matrix_near(
        matrix3_mul(awg3.xyz_to_rgb(), p3d65.rgb_to_xyz()),
        [
            [0.760_019, 0.132_483, 0.107_498],
            [0.008_408, 0.804_728, 0.186_864],
            [-0.001_355, 0.085_570, 0.915_785],
        ],
        "P3-D65 -> AWG3",
    );
    assert_matrix_near(
        matrix3_mul(p3d65.xyz_to_rgb(), awg3.rgb_to_xyz()),
        [
            [1.317_823, -0.204_953, -0.112_870],
            [-0.014_538, 1.272_477, -0.257_939],
            [0.003_308, -0.119_202, 1.115_893],
        ],
        "AWG3 -> P3-D65",
    );
    assert_matrix_near(
        matrix3_mul(awg4.xyz_to_rgb(), p3d65.rgb_to_xyz()),
        [
            [0.676_960, 0.219_986, 0.103_054],
            [0.072_519, 0.815_427, 0.112_054],
            [0.0, 0.041_424, 0.958_576],
        ],
        "P3-D65 -> AWG4",
    );
    assert_matrix_near(
        matrix3_mul(p3d65.xyz_to_rgb(), awg4.rgb_to_xyz()),
        [
            [1.520_503, -0.404_299, -0.116_204],
            [-0.136_032, 1.269_848, -0.133_816],
            [0.005_879, -0.054_876, 1.048_997],
        ],
        "AWG4 -> P3-D65",
    );

    // AWG3 -> AWG4 pixels: neutral stays neutral, in-cube samples round-trip
    // through the inverse conversion, saturated green clips on the AWG4 cube.
    let awg3_to_awg4_node = fresh_limiter("arri_wide_gamut3", "linear", "arri_wide_gamut4");
    let awg3_to_awg4 = node_grade(&awg3_to_awg4_node);
    assert_eq!(awg3_to_awg4.resolved_current_gamut(), awg3);
    assert_eq!(awg3_to_awg4.resolved_limiting_gamut(), awg4);
    assert!(!awg3_to_awg4.encoded_clamp());
    assert_eq!(awg3_to_awg4.clip_bounds(), (0.0, 1.0));
    assert_rgb_close(
        awg3_to_awg4.apply([0.5, 0.5, 0.5]),
        [0.5, 0.5, 0.5],
        2.0e-5,
        "AWG3 -> AWG4 neutral",
    );
    assert_rgb_close(
        awg3_to_awg4.apply([0.0, 1.0, 0.0]),
        [0.001_775, 0.995_908, 0.057_882],
        2.0e-4,
        "AWG3 -> AWG4 clipped green",
    );
    assert_rgb_close(
        awg3_to_awg4.apply([1.0, 0.0, 0.0]),
        [1.0, 0.0, 0.0],
        2.0e-5,
        "AWG3 -> AWG4 in-cube red",
    );

    let awg4_to_awg3_node = fresh_limiter("arri_wide_gamut4", "linear", "arri_wide_gamut3");
    let awg4_to_awg3 = node_grade(&awg4_to_awg3_node);
    assert_eq!(awg4_to_awg3.resolved_current_gamut(), awg4);
    assert_eq!(awg4_to_awg3.resolved_limiting_gamut(), awg3);
    for sample in [[0.2, 0.8, 0.4], [0.5, 0.25, 0.1], [0.1, 0.5, 0.8]] {
        assert_rgb_close(
            awg4_to_awg3.apply(sample),
            sample,
            2.0e-5,
            "AWG4 -> AWG3 in-cube round trip",
        );
        assert_rgb_close(
            awg3_to_awg4.apply(awg4_to_awg3.apply(sample)),
            sample,
            2.0e-5,
            "AWG4 -> AWG3 -> AWG4 interconversion round trip",
        );
    }
    assert_rgb_close(
        awg4_to_awg3.apply([0.0, 1.0, 0.0]),
        [0.127_828, 1.003_881, 0.000_879],
        2.0e-4,
        "AWG4 -> AWG3 clipped green",
    );

    // The explicit pair compiles to the same pixels in every working space.
    let samples = [
        [0.0, 1.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.5, 0.5, 0.5],
        [0.2, 0.8, 0.4],
    ];
    for node in [&awg3_to_awg4_node, &awg4_to_awg3_node] {
        let baseline = node_grade_in(node, WorkingColorSpace::LinearRec709);
        for working in [
            WorkingColorSpace::LinearRec2020,
            WorkingColorSpace::LinearP3D65,
            WorkingColorSpace::AcesCg,
        ] {
            let grade = node_grade_in(node, working);
            for sample in samples {
                assert_rgb_close(
                    grade.apply(sample),
                    baseline.apply(sample),
                    1.0e-5,
                    "ARRI explicit pair independent of working space",
                );
            }
        }
    }

    // Same-gamut ARRI fast path is an exact channel clamp.
    for (name, node) in [
        (
            "AWG3",
            fresh_limiter("arri_wide_gamut3", "linear", "arri_wide_gamut3"),
        ),
        (
            "AWG4",
            fresh_limiter("arri_wide_gamut4", "linear", "arri_wide_gamut4"),
        ),
    ] {
        let same = node_grade(&node);
        assert_eq!(same.apply([1.25, -0.1, 0.5]), [1.0, 0.0, 0.5], "{name}");
        assert_eq!(same.apply([0.5, 0.25, 0.1]), [0.5, 0.25, 0.1], "{name}");
    }
    // Working-space `timeline` still resolves to the CMT-02 working primaries,
    // never to an ARRI gamut.
    assert_eq!(
        GamutLimiterGamut::Timeline.resolve(WorkingColorSpace::LinearRec2020),
        GamutLimiterResolvedGamut::Cmt02(crate::ColorSpaceTransformSpace::Rec2020)
    );
}

#[test]
#[allow(clippy::excessive_precision)] // design reference constants are quoted at full precision
fn stage_b1_arri_logc3_ei800_curve_bounds_and_reference_vectors_match_the_contract() {
    let gamma = GamutLimiterGamma::ArriLogc3.resolve();
    assert_eq!(gamma, GamutLimiterResolvedGamma::ArriLogc3);
    let bounds = gamma.clip_bounds();
    assert_eq!(
        bounds,
        (gamma.decode_rgb([0.0; 3])[0], gamma.decode_rgb([1.0; 3])[0])
    );
    assert!(
        (bounds.0 + 0.017_290_418_3).abs() <= 1.0e-7,
        "ARRI LogC3 lower bound {bounds:?}"
    );
    assert!(
        (bounds.1 - 55.079_576_7).abs() <= 1.0e-4,
        "ARRI LogC3 upper bound {bounds:?}"
    );
    assert!((gamma.encode_rgb([0.18; 3])[0] - 0.391_006_832_0).abs() <= 2.0e-7);
    assert!((gamma.encode_rgb([1.0; 3])[0] - 0.570_631_558_1).abs() <= 2.0e-7);
    assert!((gamma.encode_rgb([0.0; 3])[0] - 0.092_809).abs() <= 1.0e-7);
    let near_gray = gamma.decode_rgb([0.391; 3])[0];
    assert!((near_gray - 0.179_987_946_3).abs() <= 1.0e-6);
    assert!((near_gray - 0.18).abs() <= 2.0e-5);
    assert!((gamma.decode_rgb([0.149_658; 3])[0] - 0.010_591).abs() <= 1.0e-6);
    assert!((gamma.decode_rgb([0.0; 3])[0] + 0.017_290_418_3).abs() <= 1.0e-7);
    assert!((gamma.decode_rgb([1.0; 3])[0] - 55.079_576_7).abs() <= 1.0e-4);
    assert_rgb_close(
        gamma.encode_rgb([bounds.0; 3]),
        [0.0; 3],
        1.0e-6,
        "ARRI LogC3 lower bound encodes to code 0",
    );
    assert_rgb_close(
        gamma.encode_rgb([bounds.1; 3]),
        [1.0; 3],
        1.0e-6,
        "ARRI LogC3 upper bound encodes to code 1",
    );

    let same = node_grade(&fresh_limiter("rec709", "arri_logc3", "rec709"));
    assert!(!same.encoded_clamp());
    assert_eq!(same.clip_bounds(), bounds);
    for code in [0.0_f32, 0.02, 0.18, 0.5, 0.8, 1.0] {
        let output = same.apply([code; 3]);
        for channel in output {
            assert!(
                (channel - code).abs() <= 1.0e-6,
                "ARRI LogC3 round trip of {code}: {channel}"
            );
        }
    }
    // Code 0.8 decodes to several stops above linear 1.0; a linear [0,1] clamp
    // would collapse it to encode(1.0) = 0.5706, not 0.8.
    assert!(
        (same.apply([0.8; 3])[0] - 0.8).abs() <= 1.0e-6,
        "ARRI LogC3 code 0.8 must survive outside the linear [0,1] cube"
    );
    assert_rgb_close(
        same.apply([-0.2, 2.0, 0.5]),
        [0.0, 1.0, 0.5],
        1.0e-6,
        "ARRI LogC3 code clamp",
    );

    // f64 reference for Rec.2020 -> P3-D65 with the LogC3 EI 800 curve.
    let node = fresh_limiter("rec2020", "arri_logc3", "p3d65");
    let cross = node_grade(&node);
    let green = [0.826_404, 0.993_559, 0.565_458];
    assert_rgb_close(
        cross.apply([0.0, 1.0, 0.0]),
        green,
        2.0e-4,
        "ARRI LogC3 Rec.2020 -> P3-D65 green",
    );
    let frame = run_frame(&node, &[[0.0, 1.0, 0.0, 1.0]], 1, 1, tt(0));
    assert_rgb_close(
        [frame[0][0], frame[0][1], frame[0][2]],
        green,
        2.0e-4,
        "ARRI LogC3 graph green",
    );
    assert_rgb_close(
        cross.apply([1.0, 0.0, 0.0]),
        [0.969_678, 0.668_610, 0.296_252],
        2.0e-4,
        "ARRI LogC3 Rec.2020 -> P3-D65 red",
    );
}

#[test]
#[allow(clippy::excessive_precision)] // design reference constants are quoted at full precision
fn stage_b1_arri_logc4_curve_bounds_and_reference_vectors_match_the_contract() {
    let gamma = GamutLimiterGamma::ArriLogc4.resolve();
    assert_eq!(gamma, GamutLimiterResolvedGamma::ArriLogc4);
    let bounds = gamma.clip_bounds();
    assert_eq!(
        bounds,
        (gamma.decode_rgb([0.0; 3])[0], gamma.decode_rgb([1.0; 3])[0])
    );
    assert!(
        (bounds.0 + 0.018_056_996_1).abs() <= 1.0e-7,
        "ARRI LogC4 lower bound {bounds:?}"
    );
    assert!(
        (bounds.1 - 469.8).abs() <= 1.0e-3,
        "ARRI LogC4 upper bound {bounds:?}"
    );
    assert!((gamma.decode_rgb([0.0; 3])[0] + 0.018_056_996_1).abs() <= 1.0e-7);
    assert!((gamma.decode_rgb([1.0; 3])[0] - 469.8).abs() <= 1.0e-3);
    assert!((gamma.encode_rgb([0.0; 3])[0] - 0.092_864_125_1).abs() <= 2.0e-7);
    assert!((gamma.encode_rgb([0.18; 3])[0] - 0.278_395_836_5).abs() <= 2.0e-7);
    assert!((gamma.encode_rgb([1.0; 3])[0] - 0.427_519_364_8).abs() <= 2.0e-7);
    let near_gray = gamma.decode_rgb([0.2784; 3])[0];
    assert!((near_gray - 0.180_009_294_3).abs() <= 1.0e-6);
    assert!((near_gray - 0.18).abs() <= 2.0e-5);
    assert_rgb_close(
        gamma.encode_rgb([bounds.0; 3]),
        [0.0; 3],
        1.0e-6,
        "ARRI LogC4 lower bound encodes to code 0",
    );
    assert_rgb_close(
        gamma.encode_rgb([bounds.1; 3]),
        [1.0; 3],
        1.0e-6,
        "ARRI LogC4 upper bound encodes to code 1",
    );
    // Below code 0 the LogC4 decode extends linearly with slope s and passes
    // through the t intercept; the encode is its exact inverse.
    assert!(
        (gamma.decode_rgb([-0.1; 3])[0] + 0.029_416_716_9).abs() <= 1.0e-6,
        "ARRI LogC4 linear negative-code extension"
    );

    let same = node_grade(&fresh_limiter("rec709", "arri_logc4", "rec709"));
    assert!(!same.encoded_clamp());
    assert_eq!(same.clip_bounds(), bounds);
    for code in [0.0_f32, 0.02, 0.18, 0.5, 0.8, 1.0] {
        let output = same.apply([code; 3]);
        for channel in output {
            assert!(
                (channel - code).abs() <= 1.0e-6,
                "ARRI LogC4 round trip of {code}: {channel}"
            );
        }
    }
    // Code 0.8 and code 1.0 are high-light values above linear 1.0; the encoded
    // code domain keeps them at 0.8 and 1.0 instead of clamping to code 0.4275.
    assert!(
        (same.apply([0.8; 3])[0] - 0.8).abs() <= 1.0e-6,
        "ARRI LogC4 code 0.8 must survive outside the linear [0,1] cube"
    );
    assert!(
        (same.apply([1.0; 3])[0] - 1.0).abs() <= 1.0e-6,
        "ARRI LogC4 code 1.0 must survive"
    );
    assert_rgb_close(
        same.apply([-0.2, 2.0, 0.5]),
        [0.0, 1.0, 0.5],
        1.0e-6,
        "ARRI LogC4 code clamp",
    );

    // f64 reference for Rec.2020 -> P3-D65 with the LogC4 curve.
    let node = fresh_limiter("rec2020", "arri_logc4", "p3d65");
    let cross = node_grade(&node);
    let green = [0.848_900, 0.994_393, 0.622_481];
    assert_rgb_close(
        cross.apply([0.0, 1.0, 0.0]),
        green,
        2.0e-4,
        "ARRI LogC4 Rec.2020 -> P3-D65 green",
    );
    let frame = run_frame(&node, &[[0.0, 1.0, 0.0, 1.0]], 1, 1, tt(0));
    assert_rgb_close(
        [frame[0][0], frame[0][1], frame[0][2]],
        green,
        2.0e-4,
        "ARRI LogC4 graph green",
    );
    assert_rgb_close(
        cross.apply([1.0, 0.0, 0.0]),
        [0.973_601, 0.711_758, 0.397_481],
        2.0e-4,
        "ARRI LogC4 Rec.2020 -> P3-D65 red",
    );
}

#[test]
fn frozen_v20_gamut_limiter_schemas_stay_accepted_without_rewriting() {
    let definition = effect_definition(&EffectType::GamutCompression).expect("definition");
    let fresh_default = fresh_node(&[]);
    let default_grade = node_grade(&fresh_default);

    // The default v2.0 node keeps its old 8/7/8 option lists, validates, and
    // produces exactly the fresh Stage B1 default grade, op hash and pixels.
    let old_default = frozen_v20_menus(&fresh_default);
    assert_eq!(old_default.properties.iter().count(), 4);
    assert!(gamut_compression_uses_limiter_dialect(&old_default));
    assert_eq!(
        gamut_limiter_dialect(&old_default),
        Ok(GamutLimiterDialect::Limiter)
    );
    crate::prepared::validate_effect_schema_in_project(&old_default, &definition, None)
        .expect("frozen v2.0 default schema validates");
    assert_eq!(node_grade(&old_default), default_grade);
    assert_eq!(signature(&old_default), signature(&fresh_default));
    let old_default_bytes =
        op_hash_bytes(&EffectRenderOp::GamutLimiter { grade: node_grade(&old_default) });
    assert_eq!(&old_default_bytes[..4], &[196, 0, 0, 0]);
    let pixels = test_frame(9, 7);
    assert_eq!(
        run_frame(&old_default, &pixels, 9, 7, tt(0)),
        run_frame(&fresh_default, &pixels, 9, 7, tt(0))
    );

    // Old nodes with old menu keys still compile and hash exactly like the
    // fresh schema carrying those same old keys.
    let fresh_old_keys = fresh_limiter("rec709", "gamma_2_4", "aces_ap0");
    let old_old_keys = frozen_v20_menus(&fresh_old_keys);
    crate::prepared::validate_effect_schema_in_project(&old_old_keys, &definition, None)
        .expect("frozen v2.0 old-key schema validates");
    assert_eq!(node_grade(&old_old_keys), node_grade(&fresh_old_keys));
    assert_eq!(signature(&old_old_keys), signature(&fresh_old_keys));
    assert_eq!(
        op_hash_bytes(&EffectRenderOp::GamutLimiter { grade: node_grade(&old_old_keys) })[..4],
        [196, 1, 5, 7]
    );
    assert_eq!(
        run_frame(&old_old_keys, &pixels, 9, 7, tt(0)),
        run_frame(&fresh_old_keys, &pixels, 9, 7, tt(0))
    );

    // Validation and graph building never rewrite the stored bag: the three
    // menu schemas stay 8/7/8 and there is no backfill of new options.
    let old_json = serde_json::to_value(&old_old_keys).expect("serialize v2.0 node");
    let _graph = build(&old_old_keys).expect("frozen v2.0 node builds");
    assert_eq!(
        serde_json::to_value(&old_old_keys).expect("serialize v2.0 node after build"),
        old_json
    );
    assert_eq!(
        old_json["properties"]["properties"].as_object().expect("property map").len(),
        4,
        "v2.0 bag keeps amount + three menus"
    );
    for (parameter, old_count) in [
        ("current_gamut", 8_usize),
        ("current_gamma", 7),
        ("limiting_gamut", 8),
    ] {
        assert_eq!(
            old_json["properties"]["properties"][path(parameter)]["descriptor"]["schema"]
                ["enum_options"]
                .as_array()
                .expect("old enum options")
                .len(),
            old_count,
            "v2.0 {parameter} keeps its old option list"
        );
    }

    // Fresh Stage B1 accepts old, Stage A and Stage B1 keys.
    for node in [
        fresh_limiter("rec709", "gamma_2_4", "aces_ap0"),
        fresh_limiter("davinci_wide_gamut", "acescct", "davinci_wide_gamut"),
        fresh_limiter("rec2020", "rec2100_hlg", "p3d65"),
        fresh_limiter("arri_wide_gamut3", "arri_logc3", "arri_wide_gamut4"),
        fresh_limiter("arri_wide_gamut4", "arri_logc4", "p3d65"),
    ] {
        crate::prepared::validate_effect_schema_in_project(&node, &definition, None)
            .expect("fresh Stage B1 schema validates");
        build(&node).expect("fresh Stage B1 node builds");
    }

    // A new key paired with the old schema is rejected by the prepared schema
    // gate even though `from_key` knows it.
    for (parameter, new_key, node) in [
        (
            "current_gamut",
            "davinci_wide_gamut",
            fresh_limiter("davinci_wide_gamut", "linear", "p3d65"),
        ),
        (
            "current_gamma",
            "gamma_2_5",
            fresh_limiter("rec709", "gamma_2_5", "rec709"),
        ),
        (
            "current_gamma",
            "acescct",
            fresh_limiter("rec709", "acescct", "rec709"),
        ),
        (
            "current_gamma",
            "davinci_intermediate",
            fresh_limiter("rec709", "davinci_intermediate", "rec709"),
        ),
        (
            "current_gamma",
            "st2084",
            fresh_limiter("rec709", "st2084", "rec709"),
        ),
        (
            "current_gamma",
            "rec2100_hlg",
            fresh_limiter("rec709", "rec2100_hlg", "rec709"),
        ),
        (
            "limiting_gamut",
            "davinci_wide_gamut",
            fresh_limiter("rec709", "linear", "davinci_wide_gamut"),
        ),
        (
            "current_gamut",
            "arri_wide_gamut3",
            fresh_limiter("arri_wide_gamut3", "linear", "p3d65"),
        ),
        (
            "current_gamut",
            "arri_wide_gamut4",
            fresh_limiter("arri_wide_gamut4", "linear", "p3d65"),
        ),
        (
            "current_gamma",
            "arri_logc3",
            fresh_limiter("rec709", "arri_logc3", "rec709"),
        ),
        (
            "current_gamma",
            "arri_logc4",
            fresh_limiter("rec709", "arri_logc4", "rec709"),
        ),
        (
            "limiting_gamut",
            "arri_wide_gamut3",
            fresh_limiter("rec709", "linear", "arri_wide_gamut3"),
        ),
        (
            "limiting_gamut",
            "arri_wide_gamut4",
            fresh_limiter("rec709", "linear", "arri_wide_gamut4"),
        ),
    ] {
        let old_schema_new_key = frozen_v20_menus(&node);
        let error = crate::prepared::validate_effect_schema_in_project(
            &old_schema_new_key,
            &definition,
            None,
        )
        .expect_err("new key with frozen v2.0 schema must be rejected");
        invalid(&error, parameter);
        invalid(&error, new_key);
        invalid(&error, "frozen v2.0");
        let build_error =
            build(&old_schema_new_key).expect_err("new key with old schema fails graph");
        invalid(&build_error, parameter);
        invalid(&build_error, new_key);
    }

    // Mixed menu-schema generations fail closed as one unit, including mixes
    // between v2.0, Stage A and the fresh Stage B1 11/14/11 schema.
    for counts in [
        [8, 12, 8],
        [9, 7, 9],
        [8, 7, 9],
        [9, 12, 8],
        [9, 14, 9],
        [11, 12, 11],
        [11, 14, 9],
        [9, 14, 11],
        [8, 14, 11],
        [11, 7, 11],
    ] {
        let mixed = truncate_menu_options(&fresh_default, counts);
        let error = crate::prepared::validate_effect_schema_in_project(&mixed, &definition, None)
            .expect_err("mixed menu schema generations must fail");
        invalid(&error, "mixed");
        invalid(&error, "schema generation");
        let build_error = build(&mixed).expect_err("mixed menu schema generations fail graph");
        invalid(&build_error, "mixed");
    }

    // Old-schema bags still fail closed for wrong types, unknown options and
    // missing menu descriptors.
    let old_float = replace(
        &old_default,
        "current_gamma",
        serde_json::json!({"Float": 0.5}),
    );
    let error = crate::prepared::validate_effect_schema_in_project(&old_float, &definition, None)
        .expect_err("wrong type with old schema fails");
    invalid(&error, "current_gamma");
    invalid(&error, "unsupported value type");
    let old_unknown = replace(
        &old_default,
        "current_gamma",
        serde_json::json!({"Enum": "gamma_2_3"}),
    );
    let error = crate::prepared::validate_effect_schema_in_project(&old_unknown, &definition, None)
        .expect_err("unknown option with old schema fails");
    invalid(&error, "current_gamma");
    invalid(&error, "unknown menu option");
    let old_partial = remove(&old_default, "limiting_gamut");
    let error = crate::prepared::validate_effect_schema_in_project(&old_partial, &definition, None)
        .expect_err("partial old-schema bag fails");
    invalid(&error, "missing parameter");
    invalid(&error, "limiting_gamut");
}

#[test]
fn frozen_stage_a_gamut_limiter_schemas_stay_accepted_without_rewriting() {
    let definition = effect_definition(&EffectType::GamutCompression).expect("definition");
    let fresh_default = fresh_node(&[]);
    let default_grade = node_grade(&fresh_default);

    // The default Stage A node keeps its 9/12/9 option lists, validates, and
    // produces exactly the fresh Stage B1 default grade, op hash and pixels.
    let old_default = frozen_stage_a_menus(&fresh_default);
    assert_eq!(old_default.properties.iter().count(), 4);
    assert!(gamut_compression_uses_limiter_dialect(&old_default));
    assert_eq!(
        gamut_limiter_dialect(&old_default),
        Ok(GamutLimiterDialect::Limiter)
    );
    crate::prepared::validate_effect_schema_in_project(&old_default, &definition, None)
        .expect("frozen Stage A default schema validates");
    assert_eq!(node_grade(&old_default), default_grade);
    assert_eq!(signature(&old_default), signature(&fresh_default));
    assert_eq!(
        &op_hash_bytes(&EffectRenderOp::GamutLimiter { grade: node_grade(&old_default) })[..4],
        &[196, 0, 0, 0]
    );
    let pixels = test_frame(9, 7);
    assert_eq!(
        run_frame(&old_default, &pixels, 9, 7, tt(0)),
        run_frame(&fresh_default, &pixels, 9, 7, tt(0))
    );

    // A Stage A node with Stage A menu keys validates, compiles and hashes /
    // renders exactly like the fresh schema carrying those same keys.
    let fresh_stage_a_keys = fresh_limiter("davinci_wide_gamut", "rec2100_hlg", "aces_ap0");
    let old_stage_a_keys = frozen_stage_a_menus(&fresh_stage_a_keys);
    crate::prepared::validate_effect_schema_in_project(&old_stage_a_keys, &definition, None)
        .expect("frozen Stage A old-key schema validates");
    assert_eq!(
        node_grade(&old_stage_a_keys),
        node_grade(&fresh_stage_a_keys)
    );
    assert_eq!(signature(&old_stage_a_keys), signature(&fresh_stage_a_keys));
    assert_eq!(
        op_hash_bytes(&EffectRenderOp::GamutLimiter { grade: node_grade(&old_stage_a_keys) })[..4],
        [196, 8, 11, 7]
    );
    assert_eq!(
        run_frame(&old_stage_a_keys, &pixels, 9, 7, tt(0)),
        run_frame(&fresh_stage_a_keys, &pixels, 9, 7, tt(0))
    );

    // Validation and graph building never rewrite the stored bag: the three
    // menu schemas stay 9/12/9 and there is no backfill of Stage B1 options.
    let old_json = serde_json::to_value(&old_stage_a_keys).expect("serialize Stage A node");
    let _graph = build(&old_stage_a_keys).expect("frozen Stage A node builds");
    assert_eq!(
        serde_json::to_value(&old_stage_a_keys).expect("serialize Stage A node after build"),
        old_json
    );
    assert_eq!(
        old_json["properties"]["properties"].as_object().expect("property map").len(),
        4,
        "Stage A bag keeps amount + three menus"
    );
    for (parameter, old_count) in [
        ("current_gamut", 9_usize),
        ("current_gamma", 12),
        ("limiting_gamut", 9),
    ] {
        assert_eq!(
            old_json["properties"]["properties"][path(parameter)]["descriptor"]["schema"]
                ["enum_options"]
                .as_array()
                .expect("old enum options")
                .len(),
            old_count,
            "Stage A {parameter} keeps its old option list"
        );
        let schema = &old_stage_a_keys
            .properties
            .property(&path(parameter))
            .expect("stored Stage A menu")
            .descriptor
            .schema;
        assert!(
            schema.enum_options.iter().all(|option| !option.key.starts_with("arri_")),
            "Stage A {parameter} must not backfill ARRI options"
        );
    }

    // Fresh Stage B1 accepts Stage A keys and the new ARRI keys.
    for node in [
        fresh_limiter("davinci_wide_gamut", "acescct", "p3d65"),
        fresh_limiter("arri_wide_gamut3", "arri_logc3", "arri_wide_gamut4"),
        fresh_limiter("arri_wide_gamut4", "arri_logc4", "p3d65"),
    ] {
        crate::prepared::validate_effect_schema_in_project(&node, &definition, None)
            .expect("fresh Stage B1 schema validates");
        build(&node).expect("fresh Stage B1 node builds");
    }

    // A Stage B1 key paired with the Stage A schema is rejected by the prepared
    // schema gate even though `from_key` knows it.
    for (parameter, new_key, node) in [
        (
            "current_gamut",
            "arri_wide_gamut3",
            fresh_limiter("arri_wide_gamut3", "linear", "p3d65"),
        ),
        (
            "current_gamut",
            "arri_wide_gamut4",
            fresh_limiter("arri_wide_gamut4", "linear", "p3d65"),
        ),
        (
            "current_gamma",
            "arri_logc3",
            fresh_limiter("rec709", "arri_logc3", "rec709"),
        ),
        (
            "current_gamma",
            "arri_logc4",
            fresh_limiter("rec709", "arri_logc4", "rec709"),
        ),
        (
            "limiting_gamut",
            "arri_wide_gamut3",
            fresh_limiter("rec709", "linear", "arri_wide_gamut3"),
        ),
        (
            "limiting_gamut",
            "arri_wide_gamut4",
            fresh_limiter("rec709", "linear", "arri_wide_gamut4"),
        ),
    ] {
        let stage_a_schema_new_key = frozen_stage_a_menus(&node);
        let error = crate::prepared::validate_effect_schema_in_project(
            &stage_a_schema_new_key,
            &definition,
            None,
        )
        .expect_err("new key with frozen Stage A schema must be rejected");
        invalid(&error, parameter);
        invalid(&error, new_key);
        invalid(&error, "Stage A");
        invalid(&error, "frozen Stage A");
        let build_error =
            build(&stage_a_schema_new_key).expect_err("new key with Stage A schema fails graph");
        invalid(&build_error, parameter);
        invalid(&build_error, new_key);
    }

    // Stage A bags fail closed for wrong types, unknown options and missing
    // menu descriptors.
    let stage_a_float = replace(
        &old_default,
        "current_gamma",
        serde_json::json!({"Float": 0.5}),
    );
    let error =
        crate::prepared::validate_effect_schema_in_project(&stage_a_float, &definition, None)
            .expect_err("wrong type with Stage A schema fails");
    invalid(&error, "current_gamma");
    invalid(&error, "unsupported value type");
    let stage_a_unknown = replace(
        &old_default,
        "current_gamma",
        serde_json::json!({"Enum": "gamma_2_3"}),
    );
    let error =
        crate::prepared::validate_effect_schema_in_project(&stage_a_unknown, &definition, None)
            .expect_err("unknown option with Stage A schema fails");
    invalid(&error, "current_gamma");
    invalid(&error, "unknown menu option");
    let stage_a_partial = remove(&old_default, "limiting_gamut");
    let error =
        crate::prepared::validate_effect_schema_in_project(&stage_a_partial, &definition, None)
            .expect_err("partial Stage A bag fails");
    invalid(&error, "missing parameter");
    invalid(&error, "limiting_gamut");
}
