//! FLM-01 Film Grain Stage A+B+C+D additive v2 dialect: schema, frozen legacy,
//! structural dialect selection, validation, hashing, CPU graph execution,
//! placement, RGB channel balance, routing and golden vectors.
//!
//! This is the disclosed Mondrian clean-room contract: deterministic
//! hash-lattice grain sampled at frame-absolute pixel centres, five disclosed
//! blend equations, a triangular tone basis, channel strength/size fields,
//! saturation/tint, a compiled animation fade and the Stage-B per-channel RGB
//! tonal-balance block. Stage C matte/mask schema/legacy compatibility and its
//! graph and pixel contracts are exercised in `flm01_film_grain_stage_c_tests`;
//! the Stage D preset menu and viewer-only preview-region contracts live in
//! `flm01_film_grain_stage_d_tests`. This is not an Adobe/Resolve pixel-parity
//! claim: Stage D implements all 46 workbook rows (43 output-affecting rows +
//! 3 viewer-only preview rows), the preset is clean-room and the kernel is
//! CPU-only. FLM-01 remains P1 partial because true Match Grain source matching
//! is still uncovered.

use std::hash::Hasher;

use crate::{
    apply_compiled_effect_graph, apply_compiled_effect_graph_rgba_f32, build_effect_render_graph,
    compile_clip_effect_graph, compile_reference_effect_graph,
    compiled_effect_graph_supports_rgba_f32, effect_definition, film_grain_dialect,
    film_grain_frame_f32, film_grain_grade_from_node, film_grain_stage_c_from_node,
    film_grain_stage_d_from_node, grain_uses_film_grain_dialect, instantiate_effect_node,
    lower_effect_graph_to_gpu_plan, EffectColorDomain, EffectDeterminism, EffectExecutionModes,
    EffectFloatFrameView, EffectFrameContext, EffectFrameExtent, EffectGraphBuildError,
    EffectGraphNodeId, EffectGraphNodeKind, EffectNode, EffectNodeExt, EffectProcessingBackend,
    EffectProjectGeometry, EffectRenderGraph, EffectRenderOp, EffectRenderPlan,
    EffectRoiPropagation, EffectTemporalInputExtent, EffectType, EffectValueFormat,
    EffectWorkingPrecision, FilmGrainBlendMode, FilmGrainDialect, FilmGrainError, FilmGrainGrade,
    FilmGrainMatteChannel, FilmGrainMatteCombination, FilmGrainMatteSize, FilmGrainParameters,
    FilmGrainStageC, FilmGrainStageD, GrainColorMatchMode, LutPreparationCache,
    PreparedEffectProgram, FILM_GRAIN_DEFAULT_ANIMATION_SMOOTHLY,
    FILM_GRAIN_DEFAULT_ANIMATION_SPEED, FILM_GRAIN_DEFAULT_ASPECT_RATIO,
    FILM_GRAIN_DEFAULT_BLEND_AMOUNT, FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
    FILM_GRAIN_DEFAULT_CHANNEL_SIZE, FILM_GRAIN_DEFAULT_CHANNEL_STRENGTH,
    FILM_GRAIN_DEFAULT_GRAIN_SIZE, FILM_GRAIN_DEFAULT_INTENSITY, FILM_GRAIN_DEFAULT_MATCH_COLOR,
    FILM_GRAIN_DEFAULT_MATCH_SOFTNESS, FILM_GRAIN_DEFAULT_MATCH_TOLERANCE,
    FILM_GRAIN_DEFAULT_MATTE_BLUR, FILM_GRAIN_DEFAULT_MIDPOINT, FILM_GRAIN_DEFAULT_PREVIEW_HEIGHT,
    FILM_GRAIN_DEFAULT_PREVIEW_WIDTH, FILM_GRAIN_DEFAULT_RANDOM_SEED,
    FILM_GRAIN_DEFAULT_SATURATION, FILM_GRAIN_DEFAULT_SOFTNESS, FILM_GRAIN_DEFAULT_TINT_AMOUNT,
    FILM_GRAIN_DEFAULT_TINT_COLOR, FILM_GRAIN_DEFAULT_TONE_WEIGHT, FILM_GRAIN_LEGACY_PARAMETER_IDS,
    FILM_GRAIN_MAX_ANIMATION_SMOOTHLY, FILM_GRAIN_MAX_ANIMATION_SPEED, FILM_GRAIN_MAX_ASPECT_RATIO,
    FILM_GRAIN_MAX_BLEND_AMOUNT, FILM_GRAIN_MAX_CHANNEL_BALANCE, FILM_GRAIN_MAX_CHANNEL_SIZE,
    FILM_GRAIN_MAX_CHANNEL_STRENGTH, FILM_GRAIN_MAX_GRAIN_SIZE, FILM_GRAIN_MAX_INTENSITY,
    FILM_GRAIN_MAX_MATCH_COLOR, FILM_GRAIN_MAX_MATCH_NORMALIZED, FILM_GRAIN_MAX_MATTE_BLUR,
    FILM_GRAIN_MAX_MIDPOINT, FILM_GRAIN_MAX_PREVIEW_SIZE, FILM_GRAIN_MAX_RANDOM_SEED,
    FILM_GRAIN_MAX_SATURATION, FILM_GRAIN_MAX_SOFTNESS, FILM_GRAIN_MAX_TINT_AMOUNT,
    FILM_GRAIN_MAX_TINT_COLOR, FILM_GRAIN_MAX_TONE_WEIGHT, FILM_GRAIN_MIN_PREVIEW_SIZE,
    FILM_GRAIN_STAGE_C_PARAMETER_IDS, FILM_GRAIN_STAGE_D_PARAMETER_IDS,
    FILM_GRAIN_V2_PARAMETER_IDS,
};
use mondrian_core::{
    Color, ColorFrameAlpha, ImageSampling, ParameterUnit, PropertyValue, PropertyValueType,
    Rational, SampleAspectRatio, TimelineTime, TimelineTimeRange, VisualSourceReference,
    WorkingColorSpace,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("time")
}

fn one_second() -> TimelineTime {
    TimelineTime::new(1, 1).expect("one second")
}

fn path(parameter: &str) -> String {
    EffectType::Grain.property_path(parameter)
}

fn id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::Grain.parameter_id(parameter).expect("Grain parameter id")
}

fn float(value: f32) -> PropertyValue {
    PropertyValue::Float(value)
}

fn boolean(value: bool) -> PropertyValue {
    PropertyValue::Bool(value)
}

fn color(r: f32, g: f32, b: f32) -> PropertyValue {
    PropertyValue::Color(Color { r, g, b, a: 1.0 })
}

fn menu(key: &str) -> PropertyValue {
    PropertyValue::Enum(key.to_owned())
}

fn fresh_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::Grain);
    for (parameter, value) in params {
        effect
            .set_static_value_by_parameter(&id(parameter), value.clone())
            .expect("set fresh v2 param");
    }
    effect
}

/// Removes the seven Stage D descriptors from a fresh bag, producing the
/// preserved 44-property Stage-C shape.
fn stage_c_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    remove_stage_d(&fresh_node(params))
}

fn remove_stage_d(effect: &EffectNode) -> EffectNode {
    let mut value = serde_json::to_value(effect).expect("serialize Grain");
    let bag = value["properties"]["properties"].as_object_mut().expect("property map");
    for parameter in FILM_GRAIN_STAGE_D_PARAMETER_IDS {
        let expected = id(parameter);
        let stored_path = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.parameter_id() == &expected)
            .map(|(path, _)| path)
            .unwrap_or_else(|| panic!("stored Stage D path for {parameter}"));
        assert!(
            bag.remove(stored_path).is_some(),
            "remove stored Stage D {parameter}"
        );
    }
    serde_json::from_value(value).expect("deserialize Stage-C bag")
}

/// Builds an explicit 33-property Stage-A/B bag: fresh Stage C and Stage D keys
/// are stripped so the bag has no Stage C key and must remain valid without
/// matte nodes.
fn stage_ab_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    stage_ab_with_c_keys(params, &[])
}

/// Builds a 33-property Stage-A/B bag plus only the listed Stage C keys. This is
/// useful for proving that any Stage C key selects the complete 44-property shape.
fn stage_ab_with_c_keys(params: &[(&str, PropertyValue)], keep_stage_c: &[&str]) -> EffectNode {
    let mut effect = stage_c_node(params);
    for parameter in FILM_GRAIN_STAGE_C_PARAMETER_IDS {
        if !keep_stage_c.contains(&parameter) {
            effect = remove(&effect, parameter);
        }
    }
    effect
}

fn legacy_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::Grain);
    effect.properties = crate::effect::legacy_grain_properties();
    for (parameter, value) in params {
        effect
            .set_static_value_by_parameter(&id(parameter), value.clone())
            .expect("set legacy param");
    }
    effect
}

/// Builds an explicit legacy amount/size subset (any saved subset is legal).
fn legacy_subset(params: &[(&str, PropertyValue)], keep: &[&str]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::Grain);
    effect.properties = crate::effect::legacy_grain_properties();
    for parameter in FILM_GRAIN_LEGACY_PARAMETER_IDS {
        if !keep.contains(&parameter) {
            assert!(
                effect.properties.remove_property(&path(parameter)).is_some(),
                "remove legacy {parameter}"
            );
        }
    }
    for (parameter, value) in params {
        effect
            .set_static_value_by_parameter(&id(parameter), value.clone())
            .expect("set legacy subset param");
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
/// copied descriptor keeps its original parameter identity, so the bag is both
/// non-canonical and duplicate-identity.
fn with_extra_key(effect: &EffectNode) -> EffectNode {
    let mut value = serde_json::to_value(effect).expect("serialize effect");
    let amount = value["properties"]["properties"][path("amount")].clone();
    value["properties"]["properties"]
        .as_object_mut()
        .expect("property object")
        .insert(path("bogus"), amount);
    serde_json::from_value(value).expect("deserialize extra-key effect")
}

/// Inserts one fresh Stage C property into another Grain bag by stored path.
fn with_fresh_property(base: &EffectNode, fresh: &EffectNode, parameter: &str) -> EffectNode {
    let mut value = serde_json::to_value(base).expect("serialize base");
    let fresh_value = serde_json::to_value(fresh).expect("serialize fresh");
    value["properties"]["properties"].as_object_mut().expect("property map").insert(
        path(parameter),
        fresh_value["properties"]["properties"][path(parameter)].clone(),
    );
    serde_json::from_value(value).expect("deserialize inserted Stage C property")
}

fn build(effect: &EffectNode) -> Result<EffectRenderGraph, EffectGraphBuildError> {
    build_effect_render_graph(std::slice::from_ref(effect), tt(0), WS)
}

fn film_grain_op(graph: &EffectRenderGraph) -> Option<FilmGrainGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::FilmGrain { grade }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::FilmGrain { grade }, .. } => {
            Some(*grade)
        }
        _ => None,
    })
}

fn film_grain_op_count(graph: &EffectRenderGraph) -> usize {
    graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::FilmGrain { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::FilmGrain { .. },
                        ..
                    }
            )
        })
        .count()
}

fn legacy_op(graph: &EffectRenderGraph) -> Option<f32> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Grain { amount }, .. }
        | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Grain { amount }, .. } => {
            Some(*amount)
        }
        _ => None,
    })
}

fn node_grade(effect: &EffectNode) -> FilmGrainGrade {
    film_grain_op(&build(effect).expect("fresh v2 node compiles")).expect("Film Grain op")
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

fn invalid(error: &EffectGraphBuildError, needle: &str) {
    match error {
        EffectGraphBuildError::InvalidAuthorState { reason, .. } => assert!(
            reason.to_ascii_lowercase().contains(&needle.to_ascii_lowercase()),
            "reason {reason:?} should mention {needle:?}"
        ),
        other => panic!("expected InvalidAuthorState mentioning {needle:?}, got {other:?}"),
    }
}

fn frame_context_with(
    fps: Rational,
    start: TimelineTime,
    duration: TimelineTime,
) -> EffectFrameContext {
    EffectFrameContext::new(
        fps,
        EffectProjectGeometry::new(64, 64, SampleAspectRatio::SQUARE).expect("geometry"),
        TimelineTimeRange::new(start, duration).expect("range"),
    )
    .expect("frame context")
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
    let fresh = EffectNode::with_defaults(EffectType::Grain);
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

fn default_parameters() -> FilmGrainParameters {
    FilmGrainParameters::default()
}

// ---------------------------------------------------------------------------
// Schema and frozen legacy
// ---------------------------------------------------------------------------

#[test]
fn fresh_film_grain_schema_has_legacy_rows_plus_49_stage_abcd_rows_in_order() {
    let fresh = EffectNode::with_defaults(EffectType::Grain);
    let ordered = default_grouped_schema();
    let mut expected_order = vec![
        (
            "amount".to_owned(),
            "颗粒强度".to_owned(),
            "颗粒".to_owned(),
        ),
        ("size".to_owned(), "颗粒尺寸".to_owned(), "颗粒".to_owned()),
    ];
    let labels = [
        ("intensity", "强度"),
        ("grain_size", "大小"),
        ("softness", "柔和度"),
        ("aspect_ratio", "长宽比"),
        ("red_strength", "红色强度"),
        ("green_strength", "绿色强度"),
        ("blue_strength", "蓝色强度"),
        ("red_size", "红色大小"),
        ("green_size", "绿色大小"),
        ("blue_size", "蓝色大小"),
        ("monochrome", "单色"),
        ("saturation", "饱和度"),
        ("tint_amount", "色调量"),
        ("tint_color", "色调颜色"),
        ("blend_mode", "混合模式"),
        ("shadows", "阴影"),
        ("midtones", "中间调"),
        ("highlights", "高光"),
        ("midpoint", "中点"),
        ("red_shadows", "红色阴影"),
        ("red_midtones", "红色中间调"),
        ("red_highlights", "红色高光"),
        ("green_shadows", "绿色阴影"),
        ("green_midtones", "绿色中间调"),
        ("green_highlights", "绿色高光"),
        ("blue_shadows", "蓝色阴影"),
        ("blue_midtones", "蓝色中间调"),
        ("blue_highlights", "蓝色高光"),
        ("animation_speed", "动画速度"),
        ("animation_smoothly", "动画流畅"),
        ("random_seed", "随机植入"),
        ("blend_amount", "数量"),
        ("matte_combination", "结合匹配和蒙版使用"),
        ("matte_blur", "模糊遮罩"),
        ("match_mode", "匹配颜色使用"),
        ("match_color", "匹配颜色"),
        ("match_tolerance", "匹配容差"),
        ("match_softness", "匹配柔和度"),
        ("match_invert", "反转匹配"),
        ("matte_source", "蒙版图层"),
        ("matte_channel", "蒙版模式"),
        ("matte_size", "如果蒙版大小不同"),
    ];
    for (parameter, label) in labels {
        expected_order.push((parameter.to_owned(), label.to_owned(), "颗粒".to_owned()));
    }
    for (parameter, label, group) in [
        ("preset", "预设", "颗粒"),
        ("view", "查看模式", "颗粒预览区域"),
        ("preview_center", "中心", "颗粒预览区域"),
        ("preview_width", "宽度", "颗粒预览区域"),
        ("preview_height", "高度", "颗粒预览区域"),
        ("preview_border", "显示方框", "颗粒预览区域"),
        ("preview_border_color", "方框颜色", "颗粒预览区域"),
    ] {
        expected_order.push((parameter.to_owned(), label.to_owned(), group.to_owned()));
    }
    assert_eq!(
        ordered, expected_order,
        "legacy rows first, then 31 Stage-A/B rows, then 11 Stage C rows, then 7 Stage D rows"
    );
    assert_eq!(ordered.len(), 51);
    assert_eq!(fresh.properties.iter().count(), 51);
    assert_eq!(
        instantiate_effect_node(EffectType::Grain)
            .expect("instantiate")
            .properties
            .iter()
            .count(),
        51
    );

    // No synonym/placeholder keys for the Stage D or Stage C controls: the
    // chosen keys are `preset` and the `preview_*` rows only.
    for absent in [
        "center",
        "width",
        "height",
        "center_x",
        "center_y",
        "custom_preset",
        "show_box",
        "box_color",
        "combine",
        "blur_matte",
        "match_color_using",
        "mask_layer",
        "mask_mode",
        "if_mask_size_differs",
    ] {
        assert!(
            fresh.properties.property(&path(absent)).is_none(),
            "Stage A/B/C/D must not add placeholder or synonym key {absent}"
        );
    }
    // The new Size key is distinct from the legacy `size` ID.
    assert_ne!(id("grain_size"), id("size"));
    assert_eq!(
        id("amount").as_str(),
        "mondrian.effect.builtin.grain.amount"
    );
    assert_eq!(id("size").as_str(), "mondrian.effect.builtin.grain.size");
    assert_eq!(
        id("grain_size").as_str(),
        "mondrian.effect.builtin.grain.grain_size"
    );

    let row = |parameter: &str| {
        fresh
            .properties
            .property(&path(parameter))
            .unwrap_or_else(|| panic!("fresh property {parameter}"))
            .descriptor
            .schema
            .clone()
    };
    // Legacy and Stage A/B rows stay all-unitless; every fresh row reuses the
    // existing 颗粒 group and the builtin label address shape.
    for parameter in FILM_GRAIN_LEGACY_PARAMETER_IDS.into_iter().chain(FILM_GRAIN_V2_PARAMETER_IDS)
    {
        let schema = row(parameter);
        assert_eq!(
            schema.parameter_id.as_str(),
            format!("mondrian.effect.builtin.grain.{parameter}")
        );
        assert_eq!(
            schema.message_id,
            format!("mondrian.effect.builtin.grain.{parameter}.label")
        );
        assert_eq!(schema.unit, ParameterUnit::Unitless, "{parameter} unit");
        if parameter != "blend_mode" {
            assert!(schema.is_animatable, "{parameter} must be animatable");
        }
    }
    for parameter in FILM_GRAIN_STAGE_C_PARAMETER_IDS {
        let schema = row(parameter);
        assert_eq!(
            schema.parameter_id.as_str(),
            format!("mondrian.effect.builtin.grain.{parameter}")
        );
        assert_eq!(
            schema.message_id,
            format!("mondrian.effect.builtin.grain.{parameter}.label")
        );
        assert_eq!(
            fresh
                .properties
                .property(&path(parameter))
                .expect("Stage C row")
                .descriptor
                .ui_metadata
                .group_name
                .as_deref(),
            Some("颗粒"),
            "{parameter} reuses the existing 颗粒 group"
        );
    }

    // Numeric scalar rows: type Float, exact workbook defaults and hard ranges.
    let scalar_rows = [
        (
            "intensity",
            FILM_GRAIN_DEFAULT_INTENSITY,
            0.0,
            FILM_GRAIN_MAX_INTENSITY,
        ),
        (
            "grain_size",
            FILM_GRAIN_DEFAULT_GRAIN_SIZE,
            0.0,
            FILM_GRAIN_MAX_GRAIN_SIZE,
        ),
        (
            "softness",
            FILM_GRAIN_DEFAULT_SOFTNESS,
            0.0,
            FILM_GRAIN_MAX_SOFTNESS,
        ),
        (
            "aspect_ratio",
            FILM_GRAIN_DEFAULT_ASPECT_RATIO,
            0.0,
            FILM_GRAIN_MAX_ASPECT_RATIO,
        ),
        (
            "red_strength",
            FILM_GRAIN_DEFAULT_CHANNEL_STRENGTH,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_STRENGTH,
        ),
        (
            "green_strength",
            FILM_GRAIN_DEFAULT_CHANNEL_STRENGTH,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_STRENGTH,
        ),
        (
            "blue_strength",
            FILM_GRAIN_DEFAULT_CHANNEL_STRENGTH,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_STRENGTH,
        ),
        (
            "red_size",
            FILM_GRAIN_DEFAULT_CHANNEL_SIZE,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_SIZE,
        ),
        (
            "green_size",
            FILM_GRAIN_DEFAULT_CHANNEL_SIZE,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_SIZE,
        ),
        (
            "blue_size",
            FILM_GRAIN_DEFAULT_CHANNEL_SIZE,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_SIZE,
        ),
        (
            "saturation",
            FILM_GRAIN_DEFAULT_SATURATION,
            0.0,
            FILM_GRAIN_MAX_SATURATION,
        ),
        (
            "tint_amount",
            FILM_GRAIN_DEFAULT_TINT_AMOUNT,
            0.0,
            FILM_GRAIN_MAX_TINT_AMOUNT,
        ),
        (
            "shadows",
            FILM_GRAIN_DEFAULT_TONE_WEIGHT,
            0.0,
            FILM_GRAIN_MAX_TONE_WEIGHT,
        ),
        (
            "midtones",
            FILM_GRAIN_DEFAULT_TONE_WEIGHT,
            0.0,
            FILM_GRAIN_MAX_TONE_WEIGHT,
        ),
        (
            "highlights",
            FILM_GRAIN_DEFAULT_TONE_WEIGHT,
            0.0,
            FILM_GRAIN_MAX_TONE_WEIGHT,
        ),
        (
            "midpoint",
            FILM_GRAIN_DEFAULT_MIDPOINT,
            0.0,
            FILM_GRAIN_MAX_MIDPOINT,
        ),
        (
            "red_shadows",
            FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        ),
        (
            "red_midtones",
            FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        ),
        (
            "red_highlights",
            FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        ),
        (
            "green_shadows",
            FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        ),
        (
            "green_midtones",
            FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        ),
        (
            "green_highlights",
            FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        ),
        (
            "blue_shadows",
            FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        ),
        (
            "blue_midtones",
            FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        ),
        (
            "blue_highlights",
            FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        ),
        (
            "animation_speed",
            FILM_GRAIN_DEFAULT_ANIMATION_SPEED,
            0.0,
            FILM_GRAIN_MAX_ANIMATION_SPEED,
        ),
        (
            "animation_smoothly",
            FILM_GRAIN_DEFAULT_ANIMATION_SMOOTHLY,
            0.0,
            FILM_GRAIN_MAX_ANIMATION_SMOOTHLY,
        ),
        (
            "random_seed",
            FILM_GRAIN_DEFAULT_RANDOM_SEED,
            0.0,
            FILM_GRAIN_MAX_RANDOM_SEED,
        ),
        (
            "blend_amount",
            FILM_GRAIN_DEFAULT_BLEND_AMOUNT,
            0.0,
            FILM_GRAIN_MAX_BLEND_AMOUNT,
        ),
        (
            "matte_blur",
            FILM_GRAIN_DEFAULT_MATTE_BLUR,
            0.0,
            FILM_GRAIN_MAX_MATTE_BLUR,
        ),
        (
            "match_tolerance",
            FILM_GRAIN_DEFAULT_MATCH_TOLERANCE,
            0.0,
            FILM_GRAIN_MAX_MATCH_NORMALIZED,
        ),
        (
            "match_softness",
            FILM_GRAIN_DEFAULT_MATCH_SOFTNESS,
            0.0,
            FILM_GRAIN_MAX_MATCH_NORMALIZED,
        ),
        (
            "preview_width",
            FILM_GRAIN_DEFAULT_PREVIEW_WIDTH,
            f64::from(FILM_GRAIN_MIN_PREVIEW_SIZE),
            FILM_GRAIN_MAX_PREVIEW_SIZE,
        ),
        (
            "preview_height",
            FILM_GRAIN_DEFAULT_PREVIEW_HEIGHT,
            f64::from(FILM_GRAIN_MIN_PREVIEW_SIZE),
            FILM_GRAIN_MAX_PREVIEW_SIZE,
        ),
    ];
    assert_eq!(scalar_rows.len(), 34);
    for (parameter, default, minimum, maximum) in scalar_rows {
        let schema = row(parameter);
        assert_eq!(schema.value_type, PropertyValueType::Float, "{parameter}");
        assert_eq!(schema.default_value, float(default), "{parameter} default");
        let numeric = schema.numeric.as_ref().unwrap_or_else(|| panic!("{parameter} numeric"));
        assert_eq!(numeric.len(), 1, "{parameter} channels");
        assert_eq!(numeric[0].hard_range.min, minimum, "{parameter} min");
        assert_eq!(
            numeric[0].hard_range.max,
            f64::from(maximum),
            "{parameter} max"
        );
        assert!(numeric[0].step.is_some(), "{parameter} needs a UI step");
    }
    assert_eq!(row("blend_amount").unit, ParameterUnit::Percent);
    assert_eq!(row("matte_blur").unit, ParameterUnit::Pixels);
    assert_eq!(row("match_tolerance").unit, ParameterUnit::Normalized);
    assert_eq!(row("match_softness").unit, ParameterUnit::Normalized);
    assert_eq!(row("preview_width").unit, ParameterUnit::Pixels);
    assert_eq!(row("preview_height").unit, ParameterUnit::Pixels);

    // monochrome is the Bool checkbox (workbook writes 0-1).
    let monochrome = row("monochrome");
    assert_eq!(monochrome.value_type, PropertyValueType::Bool);
    assert_eq!(monochrome.default_value, boolean(false));
    assert!(monochrome.numeric.is_none());
    assert!(monochrome.enum_options.is_empty());

    // tint_color is a stored RGBA Color; RGB defaults white and each channel is
    // hard-bounded 0..=1. Alpha stays 1 in the default and is validated too.
    let tint = row("tint_color");
    assert_eq!(tint.value_type, PropertyValueType::Color);
    assert_eq!(
        tint.default_value,
        PropertyValue::Color(Color {
            r: FILM_GRAIN_DEFAULT_TINT_COLOR[0],
            g: FILM_GRAIN_DEFAULT_TINT_COLOR[1],
            b: FILM_GRAIN_DEFAULT_TINT_COLOR[2],
            a: 1.0,
        })
    );
    let tint_numeric = tint.numeric.as_ref().expect("tint numeric contract");
    assert_eq!(tint_numeric.len(), 4, "RGBA channels");
    for contract in tint_numeric {
        assert_eq!(contract.hard_range.min, 0.0);
        assert_eq!(
            contract.hard_range.max,
            f64::from(FILM_GRAIN_MAX_TINT_COLOR)
        );
    }

    // blend_mode: five documented AE modes in order, default film, hold-only menu.
    let blend = row("blend_mode");
    assert_eq!(blend.value_type, PropertyValueType::Enum);
    assert_eq!(blend.default_value, menu("film"));
    assert!(!blend.is_animatable);
    assert!(blend.numeric.is_none());
    assert_eq!(
        blend.enum_options.iter().map(|option| option.key.as_str()).collect::<Vec<_>>(),
        ["film", "multiply", "add", "screen", "overlay"]
    );
    assert_eq!(
        blend
            .enum_options
            .iter()
            .map(|option| option.display_name.as_str())
            .collect::<Vec<_>>(),
        ["Film", "Multiply", "Add", "Screen", "Overlay"]
    );
    for option in &blend.enum_options {
        assert_eq!(
            option.message_id,
            format!("builtin.grain.blend_mode.{}", option.key)
        );
    }

    // Stage C stored-colour/default and checkbox rows.
    let match_color = row("match_color");
    assert_eq!(match_color.value_type, PropertyValueType::Color);
    assert_eq!(
        match_color.default_value,
        PropertyValue::Color(Color {
            r: FILM_GRAIN_DEFAULT_MATCH_COLOR[0],
            g: FILM_GRAIN_DEFAULT_MATCH_COLOR[1],
            b: FILM_GRAIN_DEFAULT_MATCH_COLOR[2],
            a: 1.0,
        })
    );
    let match_color_numeric = match_color.numeric.as_ref().expect("match_color numeric contract");
    assert_eq!(match_color_numeric.len(), 4, "RGBA channels");
    for contract in match_color_numeric {
        assert_eq!(contract.hard_range.min, 0.0);
        assert_eq!(
            contract.hard_range.max,
            f64::from(FILM_GRAIN_MAX_MATCH_COLOR)
        );
    }
    assert_eq!(match_color.unit, ParameterUnit::Unitless);
    assert!(match_color.is_animatable);
    let match_invert = row("match_invert");
    assert_eq!(match_invert.value_type, PropertyValueType::Bool);
    assert_eq!(match_invert.default_value, boolean(false));
    assert!(match_invert.numeric.is_none());
    assert!(match_invert.is_animatable);
    let matte_source = row("matte_source");
    assert_eq!(matte_source.value_type, PropertyValueType::VisualSource);
    assert_eq!(
        matte_source.default_value,
        PropertyValue::VisualSource(VisualSourceReference::Unbound)
    );
    assert!(!matte_source.is_animatable);
    assert!(matte_source.numeric.is_none());
    assert!(matte_source.enum_options.is_empty());
    assert_eq!(matte_source.unit, ParameterUnit::Unitless);

    // Stable key-only Stage C menus in host order, default and option captions.
    let matte_combination = row("matte_combination");
    assert_eq!(matte_combination.value_type, PropertyValueType::Enum);
    assert_eq!(matte_combination.default_value, menu("multiply"));
    assert!(!matte_combination.is_animatable);
    assert!(matte_combination.numeric.is_none());
    assert_eq!(
        matte_combination
            .enum_options
            .iter()
            .map(|option| option.key.as_str())
            .collect::<Vec<_>>(),
        ["multiply", "screen"]
    );
    assert_eq!(
        matte_combination
            .enum_options
            .iter()
            .map(|option| option.display_name.as_str())
            .collect::<Vec<_>>(),
        ["正片叠底", "滤色"]
    );
    for option in &matte_combination.enum_options {
        assert_eq!(
            option.message_id,
            format!("builtin.grain.matte_combination.{}", option.key)
        );
    }

    let match_mode = row("match_mode");
    assert_eq!(match_mode.value_type, PropertyValueType::Enum);
    assert_eq!(match_mode.default_value, menu("rgb"));
    assert!(!match_mode.is_animatable);
    assert!(match_mode.numeric.is_none());
    assert_eq!(
        match_mode
            .enum_options
            .iter()
            .map(|option| option.key.as_str())
            .collect::<Vec<_>>(),
        [
            "off",
            "rgb",
            "hue",
            "chroma",
            "luminance",
            "red",
            "green",
            "blue"
        ]
    );
    assert_eq!(
        match_mode
            .enum_options
            .iter()
            .map(|option| option.display_name.as_str())
            .collect::<Vec<_>>(),
        [
            "关闭",
            "RGB",
            "色相",
            "色度",
            "亮度",
            "红色通道",
            "绿色通道",
            "蓝色通道"
        ]
    );
    for option in &match_mode.enum_options {
        assert_eq!(
            option.message_id,
            format!("builtin.grain.match_mode.{}", option.key)
        );
    }

    let matte_channel = row("matte_channel");
    assert_eq!(matte_channel.value_type, PropertyValueType::Enum);
    assert_eq!(matte_channel.default_value, menu("intensity"));
    assert!(!matte_channel.is_animatable);
    assert!(matte_channel.numeric.is_none());
    assert_eq!(
        matte_channel
            .enum_options
            .iter()
            .map(|option| option.key.as_str())
            .collect::<Vec<_>>(),
        ["intensity", "alpha", "inverted_intensity", "inverted_alpha"]
    );
    assert_eq!(
        matte_channel
            .enum_options
            .iter()
            .map(|option| option.display_name.as_str())
            .collect::<Vec<_>>(),
        ["强度", "Alpha", "反转强度", "反转 Alpha"]
    );
    for option in &matte_channel.enum_options {
        assert_eq!(
            option.message_id,
            format!("builtin.grain.matte_channel.{}", option.key)
        );
    }

    let matte_size = row("matte_size");
    assert_eq!(matte_size.value_type, PropertyValueType::Enum);
    assert_eq!(matte_size.default_value, menu("center"));
    assert!(!matte_size.is_animatable);
    assert!(matte_size.numeric.is_none());
    assert_eq!(
        matte_size
            .enum_options
            .iter()
            .map(|option| option.key.as_str())
            .collect::<Vec<_>>(),
        ["center", "stretch"]
    );
    assert_eq!(
        matte_size
            .enum_options
            .iter()
            .map(|option| option.display_name.as_str())
            .collect::<Vec<_>>(),
        ["居中", "拉伸以适合"]
    );
    for option in &matte_size.enum_options {
        assert_eq!(
            option.message_id,
            format!("builtin.grain.matte_size.{}", option.key)
        );
    }

    // Stage D: the 14-option clean-room preset menu (under 颗粒), the final/
    // preview viewing mode and the five viewer-only preview-region rows under
    // the new 颗粒预览区域 group.
    for parameter in FILM_GRAIN_STAGE_D_PARAMETER_IDS {
        assert_eq!(
            row(parameter).message_id,
            format!("mondrian.effect.builtin.grain.{parameter}.label")
        );
        assert_eq!(
            fresh
                .properties
                .property(&path(parameter))
                .expect("Stage D row")
                .descriptor
                .ui_metadata
                .group_name
                .as_deref(),
            Some(if parameter == "preset" {
                "颗粒"
            } else {
                "颗粒预览区域"
            }),
            "{parameter} Stage D group"
        );
    }
    let preset = row("preset");
    assert_eq!(preset.value_type, PropertyValueType::Enum);
    assert_eq!(preset.default_value, menu("none"));
    assert!(!preset.is_animatable);
    assert!(preset.numeric.is_none());
    assert_eq!(preset.unit, ParameterUnit::Unitless);
    assert_eq!(
        preset.enum_options.iter().map(|option| option.key.as_str()).collect::<Vec<_>>(),
        [
            "none",
            "eastman_exr_50d_5245",
            "eastman_color_neg_ii_100t_5247",
            "eastman_exr_100t_5248",
            "eastman_color_neg_100t_5254",
            "kodak_vision_200t_5274",
            "kodak_vision_250d_5246",
            "kodak_vision_320t_5277",
            "eastman_color_high_speed_neg_400t_5294",
            "kodak_vision_500t_5279",
            "kodak_expression_500t_5284",
            "eastman_exr_500t_5296",
            "kodak_vision_800t_5289",
            "kodak_sfx_200t",
        ],
        "none + thirteen clean-room stock keys, no separator/custom option"
    );
    for option in &preset.enum_options {
        assert_eq!(
            option.message_id,
            format!("builtin.grain.preset.{}", option.key)
        );
    }
    let view = row("view");
    assert_eq!(view.value_type, PropertyValueType::Enum);
    assert_eq!(view.default_value, menu("final"));
    assert!(!view.is_animatable);
    assert!(view.numeric.is_none());
    assert_eq!(
        view.enum_options.iter().map(|option| option.key.as_str()).collect::<Vec<_>>(),
        ["final", "preview"]
    );
    for option in &view.enum_options {
        assert_eq!(
            option.message_id,
            format!("builtin.grain.view.{}", option.key)
        );
    }
    let center = row("preview_center");
    assert_eq!(center.value_type, PropertyValueType::Vec2);
    assert_eq!(
        center.default_value,
        PropertyValue::Vec2(glam::Vec2::new(128.0, 128.0))
    );
    assert_eq!(center.unit, ParameterUnit::Pixels);
    assert!(center.is_animatable);
    let preview_border = row("preview_border");
    assert_eq!(preview_border.value_type, PropertyValueType::Bool);
    assert_eq!(preview_border.default_value, boolean(true));
    assert!(preview_border.numeric.is_none());
    assert_eq!(preview_border.unit, ParameterUnit::Unitless);
    let border_color = row("preview_border_color");
    assert_eq!(border_color.value_type, PropertyValueType::Color);
    assert_eq!(
        border_color.default_value,
        PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 })
    );
    let border_numeric = border_color.numeric.as_ref().expect("border colour numeric contract");
    assert_eq!(border_numeric.len(), 4);
    for contract in border_numeric {
        assert_eq!(contract.hard_range.min, 0.0);
        assert_eq!(contract.hard_range.max, 1.0);
    }
    assert!(border_color.is_animatable);
    assert_eq!(row("preview_width").unit, ParameterUnit::Pixels);
    assert_eq!(row("preview_height").unit, ParameterUnit::Pixels);

    // Frozen legacy schema is exactly the original two descriptors; no v2 IDs.
    let legacy = crate::effect::legacy_grain_properties();
    assert_eq!(legacy.iter().count(), 2);
    for parameter in FILM_GRAIN_LEGACY_PARAMETER_IDS {
        assert_eq!(
            legacy.property(&path(parameter)).expect("legacy descriptor").descriptor,
            fresh
                .properties
                .property(&path(parameter))
                .expect("fresh legacy row")
                .descriptor
        );
    }
    for parameter in FILM_GRAIN_V2_PARAMETER_IDS
        .into_iter()
        .chain(FILM_GRAIN_STAGE_C_PARAMETER_IDS)
        .chain(FILM_GRAIN_STAGE_D_PARAMETER_IDS)
    {
        assert!(
            legacy.property(&path(parameter)).is_none(),
            "legacy Grain must not carry {parameter}"
        );
    }
    assert_eq!(
        EffectType::Grain.key(),
        "builtin.grain",
        "the existing builtin key is reused"
    );
    assert_eq!(EffectType::Grain.display_name(), "颗粒");
    let definition = effect_definition(&EffectType::Grain).expect("definition");
    assert_eq!(
        definition.execution_contract().execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
        "definition contract keeps legacy GPU admission; fresh stage is narrowed in prepared.rs"
    );

    // The fresh default is non-identity and compiles to the new op.
    assert!(!node_grade(&fresh).is_identity());
    assert_eq!(node_grade(&fresh), FilmGrainGrade::default());
}

#[test]
fn legacy_amount_and_size_subsets_are_frozen_across_schema_serialization_op_hash_route_and_pixels()
{
    let amount_only = legacy_subset(&[("amount", float(0.25))], &["amount"]);
    let both = legacy_subset(
        &[("amount", float(0.25)), ("size", float(4.0))],
        &["amount", "size"],
    );
    let size_only = legacy_subset(&[("size", float(4.0))], &["size"]);

    // Structural classification and old op emission.
    assert!(!grain_uses_film_grain_dialect(&amount_only));
    assert!(!grain_uses_film_grain_dialect(&both));
    assert!(!grain_uses_film_grain_dialect(&size_only));
    assert_eq!(
        film_grain_dialect(&amount_only),
        Ok(FilmGrainDialect::Legacy)
    );
    assert_eq!(film_grain_dialect(&size_only), Ok(FilmGrainDialect::Legacy));
    assert_eq!(
        film_grain_grade_from_node(&amount_only, tt(0), None),
        Ok(None)
    );
    assert_eq!(film_grain_grade_from_node(&both, tt(0), None), Ok(None));

    let amount_graph = build(&amount_only).expect("legacy amount compiles");
    assert_eq!(legacy_op(&amount_graph), Some(0.25));
    assert_eq!(film_grain_op(&amount_graph), None);
    assert_eq!(film_grain_op_count(&amount_graph), 0);
    // `size` is inert: storing it changes neither op, signature nor pixels.
    let both_graph = build(&both).expect("legacy amount+size compiles");
    assert_eq!(legacy_op(&both_graph), Some(0.25));
    assert_eq!(signature(&amount_only), signature(&both));
    // `size`-only and empty legacy bags emit no op (amount falls back to zero).
    assert!(legacy_op(&build(&size_only).expect("size-only compiles")).is_none());
    assert!(legacy_op(&build(&legacy_node(&[])).expect("empty legacy compiles")).is_none());

    // Frozen tag/cost/scratch/requirements of the old opacity op.
    let legacy_grade_op = EffectRenderOp::Grain { amount: 0.25 };
    assert_eq!(hash_tag(&legacy_grade_op), 5, "legacy hash tag stays 5");
    assert_eq!(shape_tag(&legacy_grade_op), 6, "legacy shape tag stays 6");
    assert_eq!(legacy_grade_op.estimated_cost(), 2);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&legacy_grade_op),
        0
    );
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&legacy_grade_op),
        0
    );
    let requirements = crate::graph::render_op_requirements(&legacy_grade_op);
    assert_eq!(
        requirements.execution_modes,
        EffectExecutionModes::CPU_U8
            .union(EffectExecutionModes::CPU_F32)
            .union(EffectExecutionModes::GPU_F32),
        "legacy Grain keeps its raw CPU U8 path plus CPU/GPU Float32"
    );
    assert_eq!(requirements.determinism, EffectDeterminism::FrameSeeded);
    assert_eq!(
        requirements.roi_from_effect_input,
        EffectRoiPropagation::PixelLocal
    );
    assert_eq!(
        requirements.temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert!(crate::gpu_pipeline::spatial_pass_for(&legacy_grade_op).is_none());

    // Legacy CPU f32 pixels match both the old op reference and the old
    // unsigned-noise formula bit-for-bit (frozen legacy behavior).
    let width = 13u32;
    let height = 11u32;
    let pixels = test_frame(width as usize, height as usize);
    let actual = run_frame(&amount_only, &pixels, width, height, tt(0));
    let reference = run_ops(vec![legacy_grade_op.clone()], &pixels, width, height);
    assert_eq!(actual, reference, "legacy node path stays the old op path");
    let legacy_expected = legacy_expected_pixels(&pixels, width as usize, height as usize, 0.25, 0);
    for (index, (expected, observed)) in legacy_expected.iter().zip(&actual).enumerate() {
        for channel in 0..4 {
            assert_eq!(
                observed[channel].to_bits(),
                expected[channel].to_bits(),
                "legacy pixel {index} channel {channel} is frozen"
            );
        }
    }

    // Legacy raw RGBA8 path still transforms pixels (clamped old path).
    let strong = legacy_subset(&[("amount", float(1.0))], &["amount"]);
    let strong_graph = build(&strong).expect("strong legacy compiles");
    let strong_op = EffectRenderOp::Grain {
        amount: legacy_op(&strong_graph).expect("legacy amount op"),
    };
    let mut raw = vec![0u8, 64, 128, 255, 255, 40, 90, 0, 10, 20, 30, 1];
    let raw_before = raw.clone();
    crate::adjustment::apply_render_op(&mut raw, 3, 1, &strong_op, 0).expect("legacy raw u8");
    assert_ne!(
        raw, raw_before,
        "legacy raw RGBA8 path still transforms pixels"
    );
    assert_eq!(
        raw[7], 0,
        "alpha 0 pixel is untouched by the legacy raw path"
    );

    // Legacy GPU admission and fused point lowering are unchanged.
    let compiled = compile_clip_effect_graph(std::slice::from_ref(&amount_only), &[], tt(0), WS)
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
        [crate::EffectGpuPointOp::Grain { amount }] if *amount == 0.25
    ));

    // Serialization: amount-only keeps exactly one row, both keeps two; reopening
    // never backfills v2 keys and reproduces op, signature and pixels.
    let json = serde_json::to_value(&amount_only).expect("serialize amount-only legacy");
    let bag = json["properties"]["properties"].as_object().expect("property map");
    assert_eq!(bag.len(), 1);
    assert!(bag.contains_key(&path("amount")));
    for parameter in FILM_GRAIN_V2_PARAMETER_IDS.into_iter().chain(FILM_GRAIN_STAGE_C_PARAMETER_IDS)
    {
        assert!(
            !bag.contains_key(&path(parameter)),
            "legacy JSON grew {parameter}"
        );
    }
    let reopened: EffectNode = serde_json::from_value(json).expect("reopen legacy");
    assert_eq!(reopened.properties.iter().count(), 1);
    assert_eq!(signature(&reopened), signature(&amount_only));
    assert_eq!(run_frame(&reopened, &pixels, width, height, tt(0)), actual);
    let both_json = serde_json::to_value(&both).expect("serialize both legacy");
    assert_eq!(
        both_json["properties"]["properties"].as_object().expect("property map").len(),
        2
    );
    let both_reopened: EffectNode = serde_json::from_value(both_json).expect("reopen both");
    assert_eq!(
        legacy_op(&build(&both_reopened).expect("reopened both compiles")),
        Some(0.25)
    );

    // Prepared schema gate: valid legacy subsets and fresh bags pass; a tampered
    // legacy descriptor fails against the frozen contract, not the fresh v2 one.
    let definition = effect_definition(&EffectType::Grain).expect("definition");
    for legal in [
        &amount_only,
        &both,
        &size_only,
        &legacy_node(&[]),
        &fresh_node(&[]),
        &stage_ab_node(&[]),
    ] {
        crate::prepared::validate_effect_schema_in_project(legal, &definition, None)
            .expect("legal Grain bag validates");
    }
    let mut tampered = serde_json::to_value(&amount_only).expect("serialize legacy");
    tampered["properties"]["properties"][path("amount")]["descriptor"]["schema"]["default_value"] =
        serde_json::json!({"Float": 0.5});
    let tampered: EffectNode =
        serde_json::from_value(tampered).expect("deserialize tampered legacy");
    let error = crate::prepared::validate_effect_schema_in_project(&tampered, &definition, None)
        .expect_err("tampered legacy schema must fail");
    invalid(&error, "frozen contract");
    invalid(&error, "amount");
}

/// Re-implementation of the frozen legacy Grain unsigned-noise formula, used as
/// an independent oracle so the legacy pixels stay pinned across refactors.
fn legacy_grain_noise(x: u32, y: u32, frame_seed: i64) -> f32 {
    let mut value = x
        .wrapping_mul(1973)
        .wrapping_add(y.wrapping_mul(9277))
        .wrapping_add((frame_seed as u32).wrapping_mul(26699))
        .wrapping_add(0x68bc_21eb);
    value ^= value << 13;
    value ^= value >> 17;
    value ^= value << 5;
    (value as f32 / u32::MAX as f32) * 2.0 - 1.0
}

fn legacy_expected_pixels(
    pixels: &[[f32; 4]],
    width: usize,
    height: usize,
    amount: f32,
    frame_seed: i64,
) -> Vec<[f32; 4]> {
    let mut out = pixels.to_vec();
    for y in 0..height {
        for x in 0..width {
            let pixel = &mut out[y * width + x];
            if pixel[3].clamp(0.0, 1.0) <= 0.0 {
                continue;
            }
            let noise = legacy_grain_noise(x as u32, y as u32, frame_seed) * amount * 0.18;
            pixel[0] += noise;
            pixel[1] += noise;
            pixel[2] += noise;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Fresh default and graph parity
// ---------------------------------------------------------------------------

#[test]
fn fresh_default_emits_one_film_grain_op_and_cpu_pixels_match_frame_kernel() {
    let fresh = fresh_node(&[]);
    assert!(grain_uses_film_grain_dialect(&fresh));
    assert_eq!(film_grain_dialect(&fresh), Ok(FilmGrainDialect::StageD));
    assert_eq!(
        film_grain_grade_from_node(&fresh, tt(0), None),
        Ok(Some(FilmGrainGrade::default()))
    );
    assert_eq!(
        film_grain_stage_c_from_node(&fresh, tt(0)),
        Ok(Some(FilmGrainStageC::default())),
        "fresh defaults carry the inert all-black matte controls"
    );
    assert_eq!(
        film_grain_stage_d_from_node(&fresh, tt(0)),
        Ok(Some(FilmGrainStageD::default())),
        "fresh defaults carry preset none and view final"
    );
    let graph = build(&fresh).expect("default fresh Grain compiles");
    assert_eq!(film_grain_op(&graph), Some(FilmGrainGrade::default()));
    assert_eq!(film_grain_op_count(&graph), 1);
    assert_eq!(
        graph.nodes.len(),
        2,
        "blend_amount = 0 appends no matte/MatteMix nodes to the Stage-B graph"
    );
    assert_eq!(
        legacy_op(&graph),
        None,
        "fresh default must not emit the legacy op"
    );

    let width = 19u32;
    let height = 13u32;
    let pixels = test_frame(width as usize, height as usize);
    let actual = run_frame(&fresh, &pixels, width, height, tt(0));

    // Kernel parity is exact: the graph region path uses the same scalar kernel
    // with frame-absolute coordinates.
    let mut expected = pixels.clone();
    film_grain_frame_f32(
        &mut expected,
        width as usize,
        height as usize,
        &FilmGrainGrade::default(),
    )
    .expect("full frame kernel");
    assert_eq!(
        actual, expected,
        "CPU graph vs film_grain_frame_f32 bit identity"
    );
    let reference = run_ops(
        vec![EffectRenderOp::FilmGrain { grade: FilmGrainGrade::default() }],
        &pixels,
        width,
        height,
    );
    assert_eq!(
        actual, reference,
        "fresh graph vs reference op bit identity"
    );

    // Alpha is straight passthrough; zero-alpha pixels keep their hidden RGB.
    for (index, (input, output)) in pixels.iter().zip(&actual).enumerate() {
        assert_eq!(output[3], input[3], "pixel {index} alpha untouched");
        if input[3] <= 0.0 {
            assert_eq!(
                output[..3],
                input[..3],
                "pixel {index} zero coverage untouched"
            );
        }
    }
    assert_ne!(actual, pixels, "the fresh default is non-identity");

    // Preserved Stage-C compatibility: stripping only the 7 Stage D keys leaves
    // the 44-property bag, still valid, with the identical graph, signature and
    // pixels as the fresh Stage-D default.
    let stage_c = stage_c_node(&[]);
    assert!(grain_uses_film_grain_dialect(&stage_c));
    assert_eq!(film_grain_dialect(&stage_c), Ok(FilmGrainDialect::StageC));
    assert_eq!(film_grain_stage_d_from_node(&stage_c, tt(0)), Ok(None));
    assert_eq!(
        film_grain_grade_from_node(&stage_c, tt(0), None),
        Ok(Some(FilmGrainGrade::default()))
    );
    assert_eq!(stage_c.properties.iter().count(), 44);
    let stage_c_graph = build(&stage_c).expect("preserved Stage-C bag compiles");
    assert_eq!(stage_c_graph.nodes.len(), 2);
    assert_eq!(signature(&stage_c), signature(&fresh));
    assert_eq!(run_frame(&stage_c, &pixels, width, height, tt(0)), actual);
    let definition = effect_definition(&EffectType::Grain).expect("definition");
    crate::prepared::validate_effect_schema_in_project(&stage_c, &definition, None)
        .expect("44-property Stage-C bag remains valid");

    // Preserved Stage-A/B compatibility: stripping the 11 Stage C keys (and the
    // 7 Stage D keys) leaves exactly the old 33-property bag, still valid, with
    // the identical graph, signature and pixels as the fresh Stage-D default.
    let stage_ab = stage_ab_node(&[]);
    assert!(grain_uses_film_grain_dialect(&stage_ab));
    assert_eq!(film_grain_dialect(&stage_ab), Ok(FilmGrainDialect::StageAb));
    assert_eq!(film_grain_stage_c_from_node(&stage_ab, tt(0)), Ok(None));
    assert_eq!(
        film_grain_grade_from_node(&stage_ab, tt(0), None),
        Ok(Some(FilmGrainGrade::default()))
    );
    assert_eq!(stage_ab.properties.iter().count(), 33);
    let stage_ab_graph = build(&stage_ab).expect("preserved Stage-A/B bag compiles");
    assert_eq!(stage_ab_graph.nodes.len(), 2);
    assert_eq!(signature(&stage_ab), signature(&fresh));
    assert_eq!(run_frame(&stage_ab, &pixels, width, height, tt(0)), actual);
    crate::prepared::validate_effect_schema_in_project(&stage_ab, &definition, None)
        .expect("33-property Stage-A/B bag remains valid");

    // The fresh bag serializes all 51 rows; reopening reproduces op, signature
    // and pixels. The legacy amount/size are carried but inert in v2.
    let serialized = serde_json::to_value(&fresh).expect("serialize fresh");
    let bag = serialized["properties"]["properties"].as_object().expect("property map");
    assert_eq!(bag.len(), 51);
    for parameter in FILM_GRAIN_LEGACY_PARAMETER_IDS
        .into_iter()
        .chain(FILM_GRAIN_V2_PARAMETER_IDS)
        .chain(FILM_GRAIN_STAGE_C_PARAMETER_IDS)
        .chain(FILM_GRAIN_STAGE_D_PARAMETER_IDS)
    {
        assert!(
            bag.contains_key(&path(parameter)),
            "fresh JSON missing {parameter}"
        );
    }
    let reopened: EffectNode =
        serde_json::from_value(serialized).expect("deserialize fresh v2 node");
    assert_eq!(reopened.properties.iter().count(), 51);
    assert_eq!(film_grain_dialect(&reopened), Ok(FilmGrainDialect::StageD));
    assert_eq!(node_grade(&reopened), FilmGrainGrade::default());
    assert_eq!(signature(&reopened), signature(&fresh));
    assert_eq!(run_frame(&reopened, &pixels, width, height, tt(0)), actual);

    // Inert legacy amount/size: editing them changes neither grade, hash,
    // signature nor pixels.
    let inert = fresh_node(&[("amount", float(1.0)), ("size", float(4.0))]);
    assert_eq!(node_grade(&inert), FilmGrainGrade::default());
    assert_eq!(signature(&inert), signature(&fresh));
    assert_eq!(run_frame(&inert, &pixels, width, height, tt(0)), actual);

    // Fresh default differs from the frozen legacy default (which emits nothing)
    // and from legacy amount=0.25.
    let legacy_default = legacy_node(&[]);
    assert!(legacy_op(&build(&legacy_default).expect("legacy default compiles")).is_none());
    assert_ne!(signature(&fresh), signature(&legacy_default));
    assert_ne!(actual, pixels);
    let legacy_quarter = legacy_node(&[("amount", float(0.25))]);
    assert_ne!(signature(&fresh), signature(&legacy_quarter));

    // A fresh v2 node with zero intensity is the exact identity: no op is
    // emitted, and setting the inert legacy amount cannot resurrect legacy.
    let identity = fresh_node(&[("intensity", float(0.0))]);
    assert_eq!(
        film_grain_grade_from_node(&identity, tt(0), None).expect("identity grade"),
        Some(
            FilmGrainGrade::new(
                FilmGrainParameters { intensity: 0.0, ..Default::default() },
                0.0
            )
            .expect("identity grade")
        )
    );
    let identity_graph = build(&identity).expect("identity compiles");
    assert_eq!(film_grain_op(&identity_graph), None);
    assert_eq!(legacy_op(&identity_graph), None);
    let identity_with_amount = fresh_node(&[("intensity", float(0.0)), ("amount", float(1.0))]);
    let identity_amount_graph = build(&identity_with_amount).expect("identity+amount compiles");
    assert_eq!(film_grain_op(&identity_amount_graph), None);
    assert_eq!(legacy_op(&identity_amount_graph), None);
    // An identity grade skips the whole matte block even with a positive
    // Amount, a matching colour and a bound layer would otherwise be active.
    let identity_with_stage_c = fresh_node(&[
        ("intensity", float(0.0)),
        ("blend_amount", float(100.0)),
        ("match_invert", boolean(true)),
    ]);
    assert_eq!(
        film_grain_stage_c_from_node(&identity_with_stage_c, tt(0))
            .expect("valid inert Stage C metadata")
            .expect("Stage-C bag")
            .blend_amount,
        100.0
    );
    let identity_stage_c_graph =
        build(&identity_with_stage_c).expect("identity + Stage C controls compiles");
    assert!(identity_stage_c_graph.is_identity());
    assert_eq!(identity_stage_c_graph.nodes.len(), 1);
}

// ---------------------------------------------------------------------------
// Structural dialect selection and fail-closed malformed bags
// ---------------------------------------------------------------------------

#[test]
fn dialect_selection_is_structural_and_requires_the_complete_fresh_bag() {
    let fresh = fresh_node(&[]);
    let legacy = legacy_node(&[("amount", float(0.25))]);
    let empty_legacy = legacy_subset(&[], &[]);

    // Any single missing fresh key fails closed; removing a v2 key keeps the
    // bag structurally v2 (predicate true) even though it no longer validates.
    for parameter in FILM_GRAIN_V2_PARAMETER_IDS {
        let partial = remove(&fresh, parameter);
        assert!(
            grain_uses_film_grain_dialect(&partial),
            "missing {parameter} stays v2 for the Inspector"
        );
        assert_eq!(
            film_grain_dialect(&partial),
            Err(FilmGrainError::MissingParameter { parameter }),
            "missing {parameter}"
        );
        let error = build(&partial).expect_err("partial v2 bag must fail");
        invalid(&error, "film grain");
        invalid(&error, parameter);
        assert!(
            film_grain_grade_from_node(&partial, tt(0), None).is_err(),
            "grade for missing {parameter} must fail"
        );
    }
    for parameter in FILM_GRAIN_STAGE_C_PARAMETER_IDS {
        let partial = remove(&fresh, parameter);
        assert!(
            grain_uses_film_grain_dialect(&partial),
            "missing Stage C {parameter} stays v2 for the Inspector"
        );
        assert_eq!(
            film_grain_dialect(&partial),
            Err(FilmGrainError::MissingParameter { parameter }),
            "missing Stage C {parameter}"
        );
        let error = build(&partial).expect_err("partial Stage C bag must fail");
        invalid(&error, "film grain");
        invalid(&error, parameter);
        assert!(
            film_grain_grade_from_node(&partial, tt(0), None).is_err(),
            "grade for missing Stage C {parameter} must fail"
        );
        assert_eq!(
            film_grain_stage_c_from_node(&partial, tt(0)),
            Err(FilmGrainError::MissingParameter { parameter })
        );
    }
    for parameter in FILM_GRAIN_STAGE_D_PARAMETER_IDS {
        let partial = remove(&fresh, parameter);
        assert!(
            grain_uses_film_grain_dialect(&partial),
            "missing Stage D {parameter} stays v2 for the Inspector"
        );
        assert_eq!(
            film_grain_dialect(&partial),
            Err(FilmGrainError::MissingParameter { parameter }),
            "missing Stage D {parameter}"
        );
        let error = build(&partial).expect_err("partial Stage D bag must fail");
        invalid(&error, "film grain");
        invalid(&error, parameter);
        assert!(
            film_grain_grade_from_node(&partial, tt(0), None).is_err(),
            "grade for missing Stage D {parameter} must fail"
        );
        assert_eq!(
            film_grain_stage_d_from_node(&partial, tt(0)),
            Err(FilmGrainError::MissingParameter { parameter })
        );
    }
    // Both legacy rows are mandatory in the fresh v2 bag (inert but stored).
    for parameter in FILM_GRAIN_LEGACY_PARAMETER_IDS {
        let partial = remove(&fresh, parameter);
        assert_eq!(
            film_grain_dialect(&partial),
            Err(FilmGrainError::MissingParameter { parameter })
        );
        let error = build(&partial).expect_err("missing legacy row in v2 must fail");
        invalid(&error, parameter);
    }

    // Extra / duplicate keys fail closed on both dialects; any v2 key keeps a
    // bag v2, and a non-canonical legacy bag is not accepted as legacy.
    for (effect, label) in [
        (with_extra_key(&fresh), "fresh extra"),
        (with_extra_key(&legacy), "legacy extra"),
    ] {
        assert_eq!(
            film_grain_dialect(&effect),
            Err(FilmGrainError::MixedDialect),
            "{label}"
        );
        let error = build(&effect).expect_err("extra key must fail");
        invalid(&error, "legacy amount/size subset");
        invalid(&error, "fresh 51-property v2 bag");
    }

    // Preserved Stage-A/B bags (exactly legacy + 31, no Stage C key) remain
    // valid and compile with the unchanged FilmGrain op and no matte nodes.
    let stage_ab = stage_ab_node(&[]);
    assert_eq!(film_grain_dialect(&stage_ab), Ok(FilmGrainDialect::StageAb));
    assert_eq!(film_grain_stage_c_from_node(&stage_ab, tt(0)), Ok(None));
    let definition = effect_definition(&EffectType::Grain).expect("definition");
    crate::prepared::validate_effect_schema_in_project(&stage_ab, &definition, None)
        .expect("Stage-A/B bag validates against 33-property shape");
    let stage_ab_changed = stage_ab_node(&[("intensity", float(2.0))]);
    assert_eq!(
        film_grain_dialect(&stage_ab_changed),
        Ok(FilmGrainDialect::StageAb)
    );
    let changed_graph = build(&stage_ab_changed).expect("non-default Stage-A/B compiles");
    assert_eq!(film_grain_op_count(&changed_graph), 1);
    assert!(film_grain_stage_c_from_node(&stage_ab_changed, tt(0)).is_ok());
    assert_eq!(
        film_grain_stage_c_from_node(&stage_ab_changed, tt(0)),
        Ok(None)
    );

    // A 33-property bag plus only a subset of Stage C keys selects Stage C and
    // fails closed naming the first missing Stage C parameter.
    let stage_ab_with_subset =
        stage_ab_with_c_keys(&[("blend_amount", float(50.0))], &["blend_amount"]);
    assert!(grain_uses_film_grain_dialect(&stage_ab_with_subset));
    assert_eq!(
        film_grain_dialect(&stage_ab_with_subset),
        Err(FilmGrainError::MissingParameter { parameter: "matte_combination" })
    );
    let error = build(&stage_ab_with_subset).expect_err("33 + subset Stage C must fail");
    invalid(&error, "matte_combination");

    // Adding any Stage C key to a legacy bag selects Stage C and fails as
    // incomplete rather than silently keeping the legacy dialect.
    let legacy_for_mix = legacy_node(&[("amount", float(0.25))]);
    let legacy_with_stage_c = with_fresh_property(&legacy_for_mix, &fresh, "blend_amount");
    assert!(grain_uses_film_grain_dialect(&legacy_with_stage_c));
    assert_eq!(
        film_grain_dialect(&legacy_with_stage_c),
        Err(FilmGrainError::MissingParameter { parameter: "intensity" })
    );
    let error = build(&legacy_with_stage_c).expect_err("legacy + Stage C key must fail closed");
    invalid(&error, "intensity");

    // Any Stage D key selects the fresh 51-property shape, even when the
    // preserved 44-property Stage-C, 33-property Stage-A/B or legacy bag only
    // carries `preset`; the first missing canonical descriptor is named.
    let stage_c = stage_c_node(&[]);
    let stage_c_with_preset = with_fresh_property(&stage_c, &fresh, "preset");
    assert!(grain_uses_film_grain_dialect(&stage_c_with_preset));
    assert_eq!(
        film_grain_dialect(&stage_c_with_preset),
        Err(FilmGrainError::MissingParameter { parameter: "view" })
    );
    invalid(
        &build(&stage_c_with_preset).expect_err("44 + Stage D subset must fail"),
        "view",
    );
    let stage_ab_with_preset = with_fresh_property(&stage_ab, &fresh, "preset");
    assert!(grain_uses_film_grain_dialect(&stage_ab_with_preset));
    assert_eq!(
        film_grain_dialect(&stage_ab_with_preset),
        Err(FilmGrainError::MissingParameter { parameter: "blend_amount" })
    );
    invalid(
        &build(&stage_ab_with_preset).expect_err("33 + Stage D subset must fail"),
        "blend_amount",
    );
    let legacy_with_preset = with_fresh_property(&legacy_for_mix, &fresh, "preset");
    assert!(grain_uses_film_grain_dialect(&legacy_with_preset));
    assert_eq!(
        film_grain_dialect(&legacy_with_preset),
        Err(FilmGrainError::MissingParameter { parameter: "intensity" })
    );
    invalid(
        &build(&legacy_with_preset).expect_err("legacy + Stage D key must fail"),
        "intensity",
    );

    // Legacy subsets (amount-only, size-only, both, empty) stay legacy; adding
    // any v2 key to such a bag selects v2 and then fails as incomplete.
    for (subset, label) in [
        (legacy_subset(&[], &["amount"]), "amount-only"),
        (legacy_subset(&[], &["size"]), "size-only"),
        (legacy_subset(&[], &["amount", "size"]), "both"),
        (empty_legacy.clone(), "empty"),
    ] {
        assert_eq!(
            film_grain_dialect(&subset),
            Ok(FilmGrainDialect::Legacy),
            "{label}"
        );
    }
    // Add the single v2 key `intensity` by round-tripping one fresh property.
    let legacy_with_one_v2 = with_fresh_property(&legacy_for_mix, &fresh, "intensity");
    assert!(grain_uses_film_grain_dialect(&legacy_with_one_v2));
    assert_eq!(
        film_grain_dialect(&legacy_with_one_v2),
        Err(FilmGrainError::MissingParameter { parameter: "grain_size" })
    );
    let error = build(&legacy_with_one_v2).expect_err("legacy + v2 key must fail closed");
    invalid(&error, "film grain");

    // Wrong effect type is rejected by the Grain-specific helpers.
    let other = EffectNode::with_defaults(EffectType::GaussianBlur);
    assert!(!grain_uses_film_grain_dialect(&other));
    assert_eq!(
        film_grain_dialect(&other),
        Err(FilmGrainError::WrongEffectType)
    );
    assert_eq!(
        film_grain_grade_from_node(&other, tt(0), None),
        Err(FilmGrainError::WrongEffectType)
    );
    // Other effect types' bags are never interpreted as Grain.
    assert!(build(&other).is_ok());
}

// ---------------------------------------------------------------------------
// Value validation: wrong type, non-finite, out-of-range, unknown option
// ---------------------------------------------------------------------------

#[test]
fn v2_validation_fails_closed_with_parameter_names_for_every_control() {
    let base = fresh_node(&[]);
    let invalid_cases: &[(&str, serde_json::Value, &str)] = &[
        // Wrong stored value types.
        ("intensity", serde_json::json!({"Bool": true}), "intensity"),
        ("grain_size", serde_json::json!({"Enum": "x"}), "grain_size"),
        ("softness", serde_json::json!({"Int": 3}), "softness"),
        (
            "aspect_ratio",
            serde_json::json!({"Bool": false}),
            "aspect_ratio",
        ),
        (
            "red_strength",
            serde_json::json!({"Enum": "x"}),
            "red_strength",
        ),
        (
            "green_strength",
            serde_json::json!({"Bool": true}),
            "green_strength",
        ),
        (
            "blue_strength",
            serde_json::json!({"Bool": true}),
            "blue_strength",
        ),
        ("red_size", serde_json::json!({"Enum": "x"}), "red_size"),
        (
            "green_size",
            serde_json::json!({"Bool": true}),
            "green_size",
        ),
        ("blue_size", serde_json::json!({"Enum": "x"}), "blue_size"),
        (
            "monochrome",
            serde_json::json!({"Float": 0.0}),
            "monochrome",
        ),
        (
            "saturation",
            serde_json::json!({"Bool": true}),
            "saturation",
        ),
        (
            "tint_amount",
            serde_json::json!({"Enum": "x"}),
            "tint_amount",
        ),
        (
            "tint_color",
            serde_json::json!({"Float": 1.0}),
            "tint_color",
        ),
        (
            "tint_color",
            serde_json::json!({"Bool": true}),
            "tint_color",
        ),
        (
            "blend_mode",
            serde_json::json!({"Bool": true}),
            "blend_mode",
        ),
        (
            "blend_mode",
            serde_json::json!({"Float": 1.0}),
            "blend_mode",
        ),
        ("shadows", serde_json::json!({"Enum": "x"}), "shadows"),
        ("midtones", serde_json::json!({"Bool": true}), "midtones"),
        ("highlights", serde_json::json!({"Enum": "x"}), "highlights"),
        ("midpoint", serde_json::json!({"Bool": true}), "midpoint"),
        (
            "animation_speed",
            serde_json::json!({"Enum": "x"}),
            "animation_speed",
        ),
        (
            "animation_smoothly",
            serde_json::json!({"Bool": true}),
            "animation_smoothly",
        ),
        (
            "random_seed",
            serde_json::json!({"Enum": "x"}),
            "random_seed",
        ),
        // Out-of-range scalars, both sides of every hard range.
        (
            "intensity",
            serde_json::json!({"Float": 100.5}),
            "intensity",
        ),
        ("intensity", serde_json::json!({"Float": -0.5}), "intensity"),
        (
            "grain_size",
            serde_json::json!({"Float": 10.5}),
            "grain_size",
        ),
        (
            "grain_size",
            serde_json::json!({"Float": -0.5}),
            "grain_size",
        ),
        ("softness", serde_json::json!({"Float": 10.5}), "softness"),
        ("softness", serde_json::json!({"Float": -0.5}), "softness"),
        (
            "aspect_ratio",
            serde_json::json!({"Float": 10.5}),
            "aspect_ratio",
        ),
        (
            "aspect_ratio",
            serde_json::json!({"Float": -0.5}),
            "aspect_ratio",
        ),
        (
            "red_strength",
            serde_json::json!({"Float": 10.5}),
            "red_strength",
        ),
        (
            "green_strength",
            serde_json::json!({"Float": 10.5}),
            "green_strength",
        ),
        (
            "blue_strength",
            serde_json::json!({"Float": 10.5}),
            "blue_strength",
        ),
        ("red_size", serde_json::json!({"Float": 5.5}), "red_size"),
        (
            "green_size",
            serde_json::json!({"Float": 5.5}),
            "green_size",
        ),
        ("blue_size", serde_json::json!({"Float": 5.5}), "blue_size"),
        (
            "saturation",
            serde_json::json!({"Float": 2.5}),
            "saturation",
        ),
        (
            "saturation",
            serde_json::json!({"Float": -0.5}),
            "saturation",
        ),
        (
            "tint_amount",
            serde_json::json!({"Float": 100.5}),
            "tint_amount",
        ),
        (
            "tint_amount",
            serde_json::json!({"Float": -0.5}),
            "tint_amount",
        ),
        ("shadows", serde_json::json!({"Float": 5.5}), "shadows"),
        ("shadows", serde_json::json!({"Float": -0.5}), "shadows"),
        ("midtones", serde_json::json!({"Float": 5.5}), "midtones"),
        (
            "highlights",
            serde_json::json!({"Float": 5.5}),
            "highlights",
        ),
        ("midpoint", serde_json::json!({"Float": 1.5}), "midpoint"),
        ("midpoint", serde_json::json!({"Float": -0.5}), "midpoint"),
        (
            "animation_speed",
            serde_json::json!({"Float": 1.5}),
            "animation_speed",
        ),
        (
            "animation_speed",
            serde_json::json!({"Float": -0.5}),
            "animation_speed",
        ),
        (
            "animation_smoothly",
            serde_json::json!({"Float": 1.5}),
            "animation_smoothly",
        ),
        (
            "animation_smoothly",
            serde_json::json!({"Float": -0.5}),
            "animation_smoothly",
        ),
        (
            "random_seed",
            serde_json::json!({"Float": 10000.5}),
            "random_seed",
        ),
        (
            "random_seed",
            serde_json::json!({"Float": -0.5}),
            "random_seed",
        ),
        // tint colour RGB and alpha hard range; the stored alpha is validated too.
        (
            "tint_color",
            serde_json::json!({"Color": {"r": 1.5, "g": 1.0, "b": 1.0, "a": 1.0}}),
            "tint_color",
        ),
        (
            "tint_color",
            serde_json::json!({"Color": {"r": 1.0, "g": -0.1, "b": 1.0, "a": 1.0}}),
            "tint_color",
        ),
        (
            "tint_color",
            serde_json::json!({"Color": {"r": 1.0, "g": 1.0, "b": 1.1, "a": 1.0}}),
            "tint_color",
        ),
        (
            "tint_color",
            serde_json::json!({"Color": {"r": 1.0, "g": 1.0, "b": 1.0, "a": 1.5}}),
            "tint_color",
        ),
        (
            "tint_color",
            serde_json::json!({"Color": {"r": 1.0, "g": 1.0, "b": 1.0, "a": -0.1}}),
            "tint_color",
        ),
        // Non-finite: JSON numbers that overflow f32 arrive as +/- infinity.
        (
            "intensity",
            serde_json::json!({"Float": 1.0e39}),
            "intensity",
        ),
        (
            "grain_size",
            serde_json::json!({"Float": -1.0e39}),
            "grain_size",
        ),
        (
            "softness",
            serde_json::json!({"Float": -1.0e39}),
            "softness",
        ),
        (
            "aspect_ratio",
            serde_json::json!({"Float": 1.0e39}),
            "aspect_ratio",
        ),
        (
            "red_strength",
            serde_json::json!({"Float": 1.0e39}),
            "red_strength",
        ),
        (
            "green_strength",
            serde_json::json!({"Float": 1.0e39}),
            "green_strength",
        ),
        (
            "blue_strength",
            serde_json::json!({"Float": -1.0e39}),
            "blue_strength",
        ),
        ("red_size", serde_json::json!({"Float": 1.0e39}), "red_size"),
        (
            "green_size",
            serde_json::json!({"Float": 1.0e39}),
            "green_size",
        ),
        (
            "blue_size",
            serde_json::json!({"Float": 1.0e39}),
            "blue_size",
        ),
        (
            "saturation",
            serde_json::json!({"Float": 1.0e39}),
            "saturation",
        ),
        (
            "tint_amount",
            serde_json::json!({"Float": 1.0e39}),
            "tint_amount",
        ),
        ("shadows", serde_json::json!({"Float": 1.0e39}), "shadows"),
        ("midtones", serde_json::json!({"Float": 1.0e39}), "midtones"),
        (
            "highlights",
            serde_json::json!({"Float": 1.0e39}),
            "highlights",
        ),
        ("midpoint", serde_json::json!({"Float": 1.0e39}), "midpoint"),
        (
            "animation_speed",
            serde_json::json!({"Float": 1.0e39}),
            "animation_speed",
        ),
        (
            "animation_smoothly",
            serde_json::json!({"Float": 1.0e39}),
            "animation_smoothly",
        ),
        (
            "random_seed",
            serde_json::json!({"Float": 1.0e39}),
            "random_seed",
        ),
        (
            "tint_color",
            serde_json::json!({"Color": {"r": 1.0e39, "g": 1.0, "b": 1.0, "a": 1.0}}),
            "tint_color",
        ),
        (
            "tint_color",
            serde_json::json!({"Color": {"r": 1.0, "g": 1.0, "b": 1.0, "a": 1.0e39}}),
            "tint_color",
        ),
        // Unknown blend option keys (case-sensitive, only the five supported).
        (
            "blend_mode",
            serde_json::json!({"Enum": "difference"}),
            "blend_mode",
        ),
        (
            "blend_mode",
            serde_json::json!({"Enum": "Film"}),
            "blend_mode",
        ),
        ("blend_mode", serde_json::json!({"Enum": ""}), "blend_mode"),
        // Stage C: wrong stored types for every control.
        (
            "blend_amount",
            serde_json::json!({"Bool": true}),
            "blend_amount",
        ),
        (
            "matte_combination",
            serde_json::json!({"Bool": true}),
            "matte_combination",
        ),
        ("matte_blur", serde_json::json!({"Enum": "x"}), "matte_blur"),
        (
            "match_mode",
            serde_json::json!({"Bool": true}),
            "match_mode",
        ),
        (
            "match_color",
            serde_json::json!({"Float": 0.5}),
            "match_color",
        ),
        (
            "match_tolerance",
            serde_json::json!({"Enum": "x"}),
            "match_tolerance",
        ),
        (
            "match_softness",
            serde_json::json!({"Bool": true}),
            "match_softness",
        ),
        (
            "match_invert",
            serde_json::json!({"Float": 0.0}),
            "match_invert",
        ),
        (
            "matte_source",
            serde_json::json!({"Float": 0.5}),
            "matte_source",
        ),
        (
            "matte_channel",
            serde_json::json!({"Float": 1.0}),
            "matte_channel",
        ),
        (
            "matte_size",
            serde_json::json!({"Bool": true}),
            "matte_size",
        ),
        // Stage C scalar hard ranges, both sides.
        (
            "blend_amount",
            serde_json::json!({"Float": 100.5}),
            "blend_amount",
        ),
        (
            "blend_amount",
            serde_json::json!({"Float": -0.5}),
            "blend_amount",
        ),
        (
            "matte_blur",
            serde_json::json!({"Float": 100.5}),
            "matte_blur",
        ),
        (
            "matte_blur",
            serde_json::json!({"Float": -0.5}),
            "matte_blur",
        ),
        (
            "match_tolerance",
            serde_json::json!({"Float": 1.1}),
            "match_tolerance",
        ),
        (
            "match_tolerance",
            serde_json::json!({"Float": -0.1}),
            "match_tolerance",
        ),
        (
            "match_softness",
            serde_json::json!({"Float": 1.1}),
            "match_softness",
        ),
        (
            "match_softness",
            serde_json::json!({"Float": -0.1}),
            "match_softness",
        ),
        // Stage C match colour RGB and ignored alpha hard ranges.
        (
            "match_color",
            serde_json::json!({"Color": {"r": 1.5, "g": 0.5, "b": 0.5, "a": 1.0}}),
            "match_color",
        ),
        (
            "match_color",
            serde_json::json!({"Color": {"r": 0.5, "g": -0.1, "b": 0.5, "a": 1.0}}),
            "match_color",
        ),
        (
            "match_color",
            serde_json::json!({"Color": {"r": 0.5, "g": 0.5, "b": 1.1, "a": 1.0}}),
            "match_color",
        ),
        (
            "match_color",
            serde_json::json!({"Color": {"r": 0.5, "g": 0.5, "b": 0.5, "a": 1.5}}),
            "match_color",
        ),
        (
            "match_color",
            serde_json::json!({"Color": {"r": 0.5, "g": 0.5, "b": 0.5, "a": -0.1}}),
            "match_color",
        ),
        // Stage C non-finite scalars and colours (JSON overflow to f32 infinity).
        (
            "blend_amount",
            serde_json::json!({"Float": 1.0e39}),
            "blend_amount",
        ),
        (
            "blend_amount",
            serde_json::json!({"Float": -1.0e39}),
            "blend_amount",
        ),
        (
            "matte_blur",
            serde_json::json!({"Float": 1.0e39}),
            "matte_blur",
        ),
        (
            "matte_blur",
            serde_json::json!({"Float": -1.0e39}),
            "matte_blur",
        ),
        (
            "match_tolerance",
            serde_json::json!({"Float": 1.0e39}),
            "match_tolerance",
        ),
        (
            "match_softness",
            serde_json::json!({"Float": -1.0e39}),
            "match_softness",
        ),
        (
            "match_color",
            serde_json::json!({"Color": {"r": 1.0e39, "g": 0.5, "b": 0.5, "a": 1.0}}),
            "match_color",
        ),
        (
            "match_color",
            serde_json::json!({"Color": {"r": 0.5, "g": 0.5, "b": 0.5, "a": -1.0e39}}),
            "match_color",
        ),
        // Stage C unknown menu keys, case-sensitive and excluding the rejected
        // host separator (match_mode has exactly eight real options).
        (
            "matte_combination",
            serde_json::json!({"Enum": "add"}),
            "matte_combination",
        ),
        (
            "matte_combination",
            serde_json::json!({"Enum": "Multiply"}),
            "matte_combination",
        ),
        (
            "matte_combination",
            serde_json::json!({"Enum": ""}),
            "matte_combination",
        ),
        (
            "match_mode",
            serde_json::json!({"Enum": "difference"}),
            "match_mode",
        ),
        (
            "match_mode",
            serde_json::json!({"Enum": "Off"}),
            "match_mode",
        ),
        ("match_mode", serde_json::json!({"Enum": "2"}), "match_mode"),
        (
            "matte_channel",
            serde_json::json!({"Enum": "luminance"}),
            "matte_channel",
        ),
        (
            "matte_channel",
            serde_json::json!({"Enum": "inverted intensity"}),
            "matte_channel",
        ),
        (
            "matte_channel",
            serde_json::json!({"Enum": ""}),
            "matte_channel",
        ),
        (
            "matte_size",
            serde_json::json!({"Enum": "fit"}),
            "matte_size",
        ),
        (
            "matte_size",
            serde_json::json!({"Enum": "Stretch to Fit"}),
            "matte_size",
        ),
        ("matte_size", serde_json::json!({"Enum": ""}), "matte_size"),
    ];
    for (parameter, value, needle) in invalid_cases {
        let tampered = replace(&base, parameter, value.clone());
        let grade = film_grain_grade_from_node(&tampered, tt(0), None);
        assert!(
            grade.is_err(),
            "{parameter} = {value} must fail closed; got {grade:?}"
        );
        assert!(
            grade
                .expect_err("invalid")
                .to_string()
                .to_ascii_lowercase()
                .contains(&needle.to_ascii_lowercase()),
            "{parameter} = {value} should name {needle}"
        );
        let error = build(&tampered).expect_err("invalid value must fail graph build");
        invalid(&error, "film grain");
        invalid(&error, needle);
    }

    // A fresh bag with several independent bad values fails on the first one
    // rather than defaulting any of them. Both static values are replaced in
    // one JSON round-trip (serializing an already-infinite f32 would become
    // JSON null, which is deliberately not a representable authored value).
    let mut double_bad_json = serde_json::to_value(&base).expect("serialize base");
    {
        let bag = double_bad_json["properties"]["properties"]
            .as_object_mut()
            .expect("property map");
        for (parameter, value) in [
            ("intensity", serde_json::json!({"Float": 1.0e39})),
            ("softness", serde_json::json!({"Float": -1.0})),
        ] {
            bag.get_mut(&path(parameter))
                .expect("property path")
                .as_object_mut()
                .expect("property object")
                .insert("static_value".into(), value);
        }
    }
    let double_bad: EffectNode =
        serde_json::from_value(double_bad_json).expect("deserialize double-bad effect");
    invalid(&build(&double_bad).expect_err("double bad"), "intensity");

    // A VisualSource-typed binding that fails static property validation is
    // reported by the film-grain-specific validator, not as a generic schema
    // or missing-key error.
    let mut invalid_source_json = serde_json::to_value(&base).expect("serialize base");
    invalid_source_json["properties"]["properties"][path("matte_source")]
        .as_object_mut()
        .expect("matte_source property")
        .insert("animation_enabled".into(), serde_json::json!(true));
    let invalid_source: EffectNode =
        serde_json::from_value(invalid_source_json).expect("deserialize invalid visual source");
    assert_eq!(
        film_grain_stage_c_from_node(&invalid_source, tt(0)),
        Err(FilmGrainError::InvalidVisualSource { parameter: "matte_source" })
    );
    assert_eq!(
        film_grain_grade_from_node(&invalid_source, tt(0), None),
        Err(FilmGrainError::InvalidVisualSource { parameter: "matte_source" })
    );
    let error = build(&invalid_source).expect_err("invalid visual source must fail closed");
    invalid(&error, "film grain");
    invalid(&error, "matte_source");
    invalid(&error, "valid visual source");

    // Inclusive hard-range endpoints are accepted on an active grade.
    let maximum = fresh_node(&[
        ("intensity", float(100.0)),
        ("grain_size", float(10.0)),
        ("softness", float(10.0)),
        ("aspect_ratio", float(10.0)),
        ("red_strength", float(10.0)),
        ("green_strength", float(10.0)),
        ("blue_strength", float(10.0)),
        ("red_size", float(5.0)),
        ("green_size", float(5.0)),
        ("blue_size", float(5.0)),
        ("monochrome", boolean(true)),
        ("saturation", float(2.0)),
        ("tint_amount", float(100.0)),
        ("tint_color", color(1.0, 1.0, 1.0)),
        ("blend_mode", menu("overlay")),
        ("shadows", float(5.0)),
        ("midtones", float(5.0)),
        ("highlights", float(5.0)),
        ("midpoint", float(1.0)),
        ("animation_speed", float(1.0)),
        ("animation_smoothly", float(1.0)),
        ("random_seed", float(10000.0)),
        ("blend_amount", float(100.0)),
        ("matte_combination", menu("screen")),
        ("matte_blur", float(100.0)),
        ("match_mode", menu("blue")),
        ("match_color", color(1.0, 1.0, 1.0)),
        ("match_tolerance", float(1.0)),
        ("match_softness", float(1.0)),
        ("match_invert", boolean(true)),
        ("matte_channel", menu("inverted_alpha")),
        ("matte_size", menu("stretch")),
    ]);
    let max_grade = node_grade(&maximum);
    assert_eq!(max_grade.parameters().intensity, 100.0);
    assert_eq!(max_grade.parameters().grain_size, 10.0);
    assert_eq!(max_grade.parameters().softness, 10.0);
    assert_eq!(max_grade.parameters().aspect_ratio, 10.0);
    assert!(max_grade.parameters().monochrome);
    assert_eq!(max_grade.parameters().saturation, 2.0);
    assert_eq!(max_grade.parameters().tint_amount, 100.0);
    assert_eq!(
        max_grade.parameters().blend_mode,
        FilmGrainBlendMode::Overlay
    );
    assert_eq!(max_grade.parameters().random_seed, 10000.0);
    assert_eq!(max_grade.seed(), 10000);
    assert_eq!(max_grade.sample_index(), 0);
    assert_eq!(
        film_grain_stage_c_from_node(&maximum, tt(0)),
        Ok(Some(FilmGrainStageC {
            blend_amount: 100.0,
            matte_combination: FilmGrainMatteCombination::Screen,
            matte_blur: 100.0,
            match_mode: GrainColorMatchMode::Blue,
            match_color: [1.0, 1.0, 1.0],
            match_tolerance: 1.0,
            match_softness: 1.0,
            match_invert: true,
            matte_source: VisualSourceReference::Unbound,
            matte_channel: FilmGrainMatteChannel::InvertedAlpha,
            matte_size: FilmGrainMatteSize::Stretch,
        }))
    );
    // Minimum-strength probes that are not identity: zero sizes, zero midpoint,
    // frozen speed, seed 10000, one active strength and highlight tone only.
    let minimum = fresh_node(&[
        ("intensity", float(1.0)),
        ("grain_size", float(0.0)),
        ("softness", float(0.0)),
        ("aspect_ratio", float(0.0)),
        ("red_strength", float(0.0)),
        ("green_strength", float(0.0)),
        ("blue_strength", float(1.0)),
        ("red_size", float(0.0)),
        ("green_size", float(0.0)),
        ("blue_size", float(0.0)),
        ("monochrome", boolean(false)),
        ("saturation", float(0.0)),
        ("tint_amount", float(0.0)),
        ("tint_color", color(0.0, 0.0, 0.0)),
        ("blend_mode", menu("multiply")),
        ("shadows", float(0.0)),
        ("midtones", float(0.0)),
        ("highlights", float(1.0)),
        ("midpoint", float(0.0)),
        ("animation_speed", float(0.0)),
        ("animation_smoothly", float(0.0)),
        ("random_seed", float(10000.0)),
        ("blend_amount", float(0.0)),
        ("matte_combination", menu("multiply")),
        ("matte_blur", float(0.0)),
        ("match_mode", menu("off")),
        ("match_color", color(0.0, 0.0, 0.0)),
        ("match_tolerance", float(0.0)),
        ("match_softness", float(0.0)),
        ("match_invert", boolean(false)),
        ("matte_channel", menu("intensity")),
        ("matte_size", menu("center")),
    ]);
    let min_grade = node_grade(&minimum);
    assert_eq!(min_grade.parameters().grain_size, 0.0);
    assert_eq!(min_grade.parameters().tint_color, [0.0, 0.0, 0.0]);
    assert_eq!(
        min_grade.parameters().blend_mode,
        FilmGrainBlendMode::Multiply
    );
    assert_eq!(min_grade.sample_index(), 0);
    assert_eq!(min_grade.blend_weight(), 0.0);
    assert_eq!(min_grade.seed(), 10000);
    assert!(!min_grade.is_identity());
    assert_eq!(
        film_grain_stage_c_from_node(&minimum, tt(0)),
        Ok(Some(FilmGrainStageC {
            blend_amount: 0.0,
            matte_combination: FilmGrainMatteCombination::Multiply,
            matte_blur: 0.0,
            match_mode: GrainColorMatchMode::Off,
            match_color: [0.0, 0.0, 0.0],
            match_tolerance: 0.0,
            match_softness: 0.0,
            match_invert: false,
            matte_source: VisualSourceReference::Unbound,
            matte_channel: FilmGrainMatteChannel::Intensity,
            matte_size: FilmGrainMatteSize::Center,
        }))
    );
}

// ---------------------------------------------------------------------------
// Hash sensitivity: all 31 controls + compiled time, inert legacy rows
// ---------------------------------------------------------------------------

#[test]
fn hash_includes_all_31_controls_and_compiled_time_and_ignores_inert_legacy_rows() {
    let default = fresh_node(&[]);
    let default_grade = node_grade(&default);
    let default_signature = signature(&default);
    let default_op = EffectRenderOp::FilmGrain { grade: default_grade };
    let default_bytes = op_hash_bytes(&default_op);
    assert_eq!(
        default_bytes.len(),
        147,
        "tag byte + 146 control/state bytes"
    );

    // Hash byte layout: tag 197 followed by the canonical controls in schema
    // order and the compiled time state: seed u32, k i64, k+1 i64, w f32.
    let p = default_grade.parameters();
    let mut expected = vec![197u8];
    for value in [
        p.intensity,
        p.grain_size,
        p.softness,
        p.aspect_ratio,
        p.red_strength,
        p.green_strength,
        p.blue_strength,
        p.red_size,
        p.green_size,
        p.blue_size,
    ] {
        expected.extend_from_slice(&value.to_bits().to_le_bytes());
    }
    expected.push(u8::from(p.monochrome));
    expected.extend_from_slice(&p.saturation.to_bits().to_le_bytes());
    expected.extend_from_slice(&p.tint_amount.to_bits().to_le_bytes());
    for component in p.tint_color {
        expected.extend_from_slice(&component.to_bits().to_le_bytes());
    }
    expected.push(p.blend_mode.as_u8());
    for value in [
        p.shadows,
        p.midtones,
        p.highlights,
        p.midpoint,
        p.red_shadows,
        p.red_midtones,
        p.red_highlights,
        p.green_shadows,
        p.green_midtones,
        p.green_highlights,
        p.blue_shadows,
        p.blue_midtones,
        p.blue_highlights,
        p.animation_speed,
        p.animation_smoothly,
    ] {
        expected.extend_from_slice(&value.to_bits().to_le_bytes());
    }
    expected.extend_from_slice(&default_grade.seed().to_le_bytes());
    expected.extend_from_slice(&default_grade.sample_index().to_le_bytes());
    expected.extend_from_slice(&default_grade.next_sample_index().to_le_bytes());
    expected.extend_from_slice(&default_grade.blend_weight().to_bits().to_le_bytes());
    assert_eq!(
        default_bytes, expected,
        "tag 197 + canonical controls + time state"
    );

    // Every one of the 31 Stage-A/B controls changes the grade, op hash and
    // compiled clip signature.
    let changes: [(&str, PropertyValue); 31] = [
        ("intensity", float(2.0)),
        ("grain_size", float(2.5)),
        ("softness", float(5.0)),
        ("aspect_ratio", float(2.0)),
        ("red_strength", float(2.0)),
        ("green_strength", float(2.0)),
        ("blue_strength", float(2.0)),
        ("red_size", float(2.0)),
        ("green_size", float(2.0)),
        ("blue_size", float(2.0)),
        ("monochrome", boolean(true)),
        ("saturation", float(0.5)),
        ("tint_amount", float(50.0)),
        ("tint_color", color(1.0, 0.5, 0.25)),
        ("blend_mode", menu("overlay")),
        ("shadows", float(0.5)),
        ("midtones", float(0.5)),
        ("highlights", float(0.5)),
        ("midpoint", float(0.25)),
        ("red_shadows", float(1.5)),
        ("red_midtones", float(1.5)),
        ("red_highlights", float(1.5)),
        ("green_shadows", float(1.5)),
        ("green_midtones", float(1.5)),
        ("green_highlights", float(1.5)),
        ("blue_shadows", float(1.5)),
        ("blue_midtones", float(1.5)),
        ("blue_highlights", float(1.5)),
        ("animation_speed", float(0.5)),
        ("animation_smoothly", float(0.5)),
        ("random_seed", float(1.0)),
    ];
    assert_eq!(changes.len(), 31);
    for (parameter, value) in changes {
        let changed = fresh_node(&[(parameter, value)]);
        let changed_grade = node_grade(&changed);
        assert_ne!(
            changed_grade, default_grade,
            "{parameter} must change the grade"
        );
        assert_ne!(
            signature(&changed),
            default_signature,
            "{parameter} signature"
        );
        let changed_bytes = op_hash_bytes(&EffectRenderOp::FilmGrain { grade: changed_grade });
        assert_ne!(changed_bytes, default_bytes, "{parameter} op hash");
        assert_eq!(changed_bytes[0], 197, "{parameter} keeps the v2 hash tag");
    }

    // Compiled time state is part of the hash even with identical parameters.
    let frame_one = FilmGrainGrade::new(default_parameters(), 1.0).expect("frame one");
    let moved_bytes = op_hash_bytes(&EffectRenderOp::FilmGrain { grade: frame_one });
    assert_ne!(moved_bytes, default_bytes);
    assert_eq!(moved_bytes[0], 197);
    let at_one_second_signature =
        compile_clip_effect_graph(std::slice::from_ref(&default), &[], one_second(), WS)
            .expect("compile at one second")
            .signature_hash();
    assert_ne!(
        at_one_second_signature, default_signature,
        "the compiled time state must change the compiled clip signature"
    );
    let fallback_one_second = film_grain_grade_from_node(&default, one_second(), None)
        .expect("fallback grade")
        .expect("v2 grade");
    assert_eq!(fallback_one_second.sample_index(), 24);
    assert_eq!(fallback_one_second.next_sample_index(), 25);
    let zero_seconds_grade = node_grade(&default);
    assert_ne!(
        op_hash_bytes(&EffectRenderOp::FilmGrain { grade: fallback_one_second }),
        op_hash_bytes(&EffectRenderOp::FilmGrain { grade: zero_seconds_grade })
    );

    // Legacy amount and size are inert in v2: editing them changes neither the
    // grade, hash bytes, signature nor pixels.
    let inert = fresh_node(&[("amount", float(1.0)), ("size", float(4.0))]);
    assert_eq!(node_grade(&inert), default_grade);
    assert_eq!(signature(&inert), default_signature);
    assert_eq!(
        op_hash_bytes(&EffectRenderOp::FilmGrain { grade: node_grade(&inert) }),
        default_bytes
    );
    let width = 11u32;
    let height = 7u32;
    let pixels = test_frame(width as usize, height as usize);
    assert_eq!(
        run_frame(&inert, &pixels, width, height, tt(0)),
        run_frame(&default, &pixels, width, height, tt(0))
    );

    // Non-integer seeds that quantize to the same integer are the same key.
    let seed_a = fresh_node(&[("random_seed", float(1.2))]);
    let seed_b = fresh_node(&[("random_seed", float(1.4))]);
    assert_eq!(node_grade(&seed_a), node_grade(&seed_b));
    assert_eq!(signature(&seed_a), signature(&seed_b));
    assert_eq!(
        op_hash_bytes(&EffectRenderOp::FilmGrain { grade: node_grade(&seed_a) }),
        op_hash_bytes(&EffectRenderOp::FilmGrain { grade: node_grade(&seed_b) })
    );

    // Inactive-in-output controls are still part of the cache key: under
    // monochrome, changing red size changes hash/signature but not pixels.
    let mono = fresh_node(&[("monochrome", boolean(true))]);
    let mono_changed = fresh_node(&[("monochrome", boolean(true)), ("red_size", float(4.0))]);
    assert_ne!(node_grade(&mono), node_grade(&mono_changed));
    assert_ne!(signature(&mono), signature(&mono_changed));
    assert_eq!(
        run_frame(&mono, &pixels, width, height, tt(0)),
        run_frame(&mono_changed, &pixels, width, height, tt(0)),
        "monochrome ignores RGB sizes in pixels while the hash still keys on them"
    );
}

// ---------------------------------------------------------------------------
// Tags, cost, scratch, requirements, names and GPU refusal
// ---------------------------------------------------------------------------

#[test]
fn film_grain_tags_cost_scratch_requirements_names_and_gpu_refusal() {
    let default_grade = FilmGrainGrade::default();
    let op = EffectRenderOp::FilmGrain { grade: default_grade };
    assert_eq!(
        hash_tag(&op),
        197,
        "FLM-01 hash tag is the first free tag after CMT-08's 196"
    );
    assert_eq!(shape_tag(&op), 197, "FLM-01 shape tag is 197");
    assert_eq!(op.estimated_cost(), 2);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        0
    );

    // The legacy pair keeps its old tags/cost/scratch; new pair is distinct.
    let legacy_op = EffectRenderOp::Grain { amount: 0.25 };
    assert_eq!(hash_tag(&legacy_op), 5);
    assert_eq!(shape_tag(&legacy_op), 6);
    assert_eq!(legacy_op.estimated_cost(), 2);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&legacy_op),
        0
    );
    assert_ne!(hash_tag(&op), hash_tag(&legacy_op));
    assert_ne!(shape_tag(&op), shape_tag(&legacy_op));
    for consumed in [1u8, 2, 5, 6, 194, 195, 196] {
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

    // Requirements: CPU Float32 only, PixelLocal, deterministic from the frame
    // coordinate (FrameSeeded), stateless, current-frame, no halo/temporal read.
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
    assert_eq!(requirements.determinism, EffectDeterminism::FrameSeeded);
    assert_eq!(
        requirements.resource_lifetime,
        crate::EffectResourceLifetime::Frame
    );
    assert!(crate::gpu_pipeline::spatial_pass_for(&op).is_none());
    assert_eq!(op.cache_policy(), crate::EffectCachePolicy::FrameDependent);

    // Operation names for diagnostics and the temporal/heterogeneous registries.
    assert_eq!(crate::execution::effect_render_op_name(&op), "film_grain");
    assert_eq!(crate::gpu_plan::operation_name(&op), "film_grain");
    assert_eq!(crate::temporal_execution::render_op_name(&op), "film_grain");
    assert_eq!(crate::execution::effect_render_op_name(&legacy_op), "grain");
    assert_eq!(crate::gpu_plan::operation_name(&legacy_op), "grain");
    assert_eq!(
        crate::temporal_execution::render_op_name(&legacy_op),
        "grain"
    );

    // GPU lowering reaches the typed unsupported blocker: no fused point op
    // and no spatial pass exists for this CPU-only operation.
    let lowered = crate::gpu_plan::lower_point_op(EffectGraphNodeId(0), &op)
        .expect_err("Film Grain must not lower to a GPU point op");
    assert!(matches!(
        lowered,
        crate::EffectGpuPlanBlocker::UnsupportedOperation { op: "film_grain", .. }
    ));

    // A fresh default graph is CPU Float32 only and refuses GPU admission and
    // whole-graph GPU lowering; the CPU fallback executes correctly.
    let fresh = fresh_node(&[]);
    let compiled = compile_clip_effect_graph(std::slice::from_ref(&fresh), &[], tt(0), WS)
        .expect("compile default Film Grain");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    match compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32,
        )
        .expect_err("fresh Film Grain is CPU-only")
    {
        crate::EffectExecutionAdmissionError::ExecutionModeNotAdmitted { backend, .. } => {
            assert_eq!(backend, EffectProcessingBackend::Gpu);
        }
        other => panic!("unexpected GPU admission error: {other:?}"),
    }
    assert!(
        lower_effect_graph_to_gpu_plan(&compiled).is_err(),
        "CPU-only Film Grain cannot lower to a whole-graph GPU point plan"
    );
    assert!(
        apply_compiled_effect_graph(&[0u8; 4], 1, 1, &compiled, 0).is_err(),
        "compiled U8 route refuses the CPU-only Float32 op"
    );

    // The raw RGBA8 op arm refuses explicitly with op name/requires_float32 and
    // leaves the buffer untouched.
    let mut u8_buffer = vec![37u8; 4];
    let u8_error = crate::adjustment::apply_render_op(&mut u8_buffer, 1, 1, &op, 0)
        .expect_err("Film Grain must refuse RGBA8");
    match u8_error {
        crate::EffectExecutionError::InvalidRenderParameter { op, parameter } => {
            assert_eq!(op, "film_grain");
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
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::FilmGrain { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::FilmGrain { .. },
                        ..
                    }
            )
        })
        .expect("Film Grain graph node");
    assert_eq!(
        crate::heterogeneous_execution::cpu_node_scratch_frames(node).expect("scratch accounting"),
        0
    );

    // Legacy Grain still gets GPU admission and lowers to the old fused point.
    let legacy = legacy_node(&[("amount", float(0.25))]);
    let legacy_compiled = compile_clip_effect_graph(std::slice::from_ref(&legacy), &[], tt(0), WS)
        .expect("legacy Grain compile");
    assert!(legacy_compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        )
        .is_ok());
    let plan = lower_effect_graph_to_gpu_plan(&legacy_compiled).expect("legacy GPU plan");
    assert!(matches!(
        plan.operations(),
        [crate::EffectGpuPointOp::Grain { amount }] if *amount == 0.25
    ));
}

// ---------------------------------------------------------------------------
// Frame context: frame-coordinate resolution and production path
// ---------------------------------------------------------------------------

#[test]
fn frame_context_resolves_the_compiled_frame_coordinate_and_animation() {
    let fresh = fresh_node(&[]);
    let at_one_second = one_second();

    // Without an explicit frame grid the documented 24 fps fallback is used:
    // 1 second -> frame coordinate 24 -> k=24, k+1=25.
    let fallback = film_grain_grade_from_node(&fresh, at_one_second, None)
        .expect("fallback grade")
        .expect("v2 grade");
    assert_eq!(fallback.sample_index(), 24);
    assert_eq!(fallback.next_sample_index(), 25);
    assert_eq!(fallback.blend_weight(), 0.0);

    // With the owning sequence's 25 fps frame grid the same time is frame 25.
    let ctx = frame_context_with(
        Rational::FPS_25,
        TimelineTime::ZERO,
        TimelineTime::new(2, 1).expect("two seconds"),
    );
    let gridded = film_grain_grade_from_node(&fresh, at_one_second, Some(ctx))
        .expect("gridded grade")
        .expect("v2 grade");
    assert_eq!(gridded.sample_index(), 25);
    assert_eq!(gridded.next_sample_index(), 26);
    assert_ne!(gridded, fallback);

    // The production preparation path forwards the frame context to the builder.
    let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        std::slice::from_ref(&fresh),
        &[],
        &[],
        &[],
        WS,
        ctx,
        &LutPreparationCache::uncached(),
    )
    .expect("prepare with frame context");
    let compiled = program.evaluate(at_one_second).expect("evaluate at 1s");
    let frame_context_grade = film_grain_op(compiled.graph()).expect("frame-context Film Grain op");
    assert_eq!(
        frame_context_grade, gridded,
        "builder must compile with the owning sequence's frame coordinate"
    );

    // Graph pixels from the frame-context path match the kernel at frame 25 and
    // differ from the 24-fps fallback path's pixels.
    let width = 17u32;
    let height = 11u32;
    let pixels = test_frame(width as usize, height as usize);
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    let view = EffectFloatFrameView::new(
        EffectFrameExtent::new(width, height),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        &pixels,
    );
    let gridded_pixels = apply_compiled_effect_graph_rgba_f32(view, &compiled, 0)
        .expect("apply gridded graph")
        .pixels()
        .to_vec();
    let mut expected = pixels.clone();
    film_grain_frame_f32(&mut expected, width as usize, height as usize, &gridded)
        .expect("frame 25 kernel");
    assert_eq!(
        gridded_pixels, expected,
        "frame-context graph matches frame 25 kernel"
    );

    let fallback_pixels = run_frame(&fresh, &pixels, width, height, at_one_second);
    let mut fallback_expected = pixels.clone();
    film_grain_frame_f32(
        &mut fallback_expected,
        width as usize,
        height as usize,
        &fallback,
    )
    .expect("frame 24 kernel");
    assert_eq!(
        fallback_pixels, fallback_expected,
        "fallback graph matches frame 24 kernel"
    );
    assert_ne!(
        gridded_pixels, fallback_pixels,
        "25 fps context and the 24 fps fallback must sample different grain frames"
    );

    // A smooth animation at a sub-frame coordinate is driven by the same
    // resolved coordinate: at 25 fps the 1s frame is exact (w=0); at 24 fps it
    // is 24.0 too (w=0) but a half-frame time 0.02s resolves to 0.5 at 25 fps.
    let half_frame = TimelineTime::new(1, 50).expect("half a 25fps frame");
    let smooth = fresh_node(&[("animation_smoothly", float(1.0))]);
    let smooth_ctx = film_grain_grade_from_node(&smooth, half_frame, Some(ctx))
        .expect("smooth context grade")
        .expect("v2 grade");
    assert_eq!(
        (smooth_ctx.sample_index(), smooth_ctx.next_sample_index()),
        (0, 1)
    );
    assert_eq!(smooth_ctx.blend_weight().to_bits(), 0.5_f32.to_bits());
    let smooth_fallback = film_grain_grade_from_node(&smooth, half_frame, None)
        .expect("smooth fallback grade")
        .expect("v2 grade");
    assert_eq!(smooth_fallback.sample_index(), 0);
    assert!((smooth_fallback.blend_weight() - 0.48).abs() < 1.0e-6);
}

// ---------------------------------------------------------------------------
// Namespaced placement
// ---------------------------------------------------------------------------

#[test]
fn placement_namespacing_keeps_dialect_selection_evaluation_and_inert_legacy_handling() {
    let mut fresh = fresh_node(&[]);
    fresh.instantiate_for_clip("颗粒".to_owned());
    assert!(
        fresh.properties.iter().all(|(stored_path, _)| *stored_path != path("intensity")
            && !stored_path.starts_with("effect.grain.")),
        "clip placement must namespace authoring paths"
    );
    assert!(grain_uses_film_grain_dialect(&fresh));
    assert_eq!(film_grain_dialect(&fresh), Ok(FilmGrainDialect::StageD));
    let definition = effect_definition(&EffectType::Grain).expect("definition");
    crate::prepared::validate_effect_schema_in_project(&fresh, &definition, None)
        .expect("placed fresh node validates");
    let placed_grade = node_grade(&fresh);
    assert_eq!(placed_grade, FilmGrainGrade::default());
    assert_eq!(signature(&fresh), signature(&fresh_node(&[])));
    // Editing a v2 property after placement is found by stable parameter ID.
    let mut placed_changed = fresh.clone();
    placed_changed
        .set_static_value_by_parameter(&id("softness"), float(9.0))
        .expect("set placed v2 softness");
    assert_eq!(node_grade(&placed_changed).parameters().softness, 9.0);
    // Editing a placed Stage C control resolves by definition-stable identity
    // too, and its active matte branch reaches the placed clip graph.
    let mut placed_stage_c = fresh.clone();
    placed_stage_c
        .set_static_value_by_parameter(&id("blend_amount"), float(50.0))
        .expect("set placed blend_amount");
    placed_stage_c
        .set_static_value_by_parameter(&id("match_mode"), menu("red"))
        .expect("set placed match_mode");
    let placed_stage_c_parsed = film_grain_stage_c_from_node(&placed_stage_c, tt(0))
        .expect("placed Stage C validates")
        .expect("placed Stage-C bag");
    assert_eq!(
        placed_stage_c_parsed,
        FilmGrainStageC {
            blend_amount: 50.0,
            match_mode: GrainColorMatchMode::Red,
            ..Default::default()
        }
    );
    let placed_stage_c_graph = build(&placed_stage_c).expect("placed active matte compiles");
    assert!(placed_stage_c_graph.nodes.iter().any(|node| {
        matches!(node.kind, EffectGraphNodeKind::MatteMix { amount, .. } if amount == 0.5)
    }));
    assert_ne!(signature(&placed_stage_c), signature(&fresh));

    // A placed preserved Stage-A/B bag still selects StageAb and shows the
    // no-matte behavior; namespacing does not turn it into Stage C.
    let mut placed_stage_ab = stage_ab_node(&[]);
    placed_stage_ab.instantiate_for_clip("颗粒".to_owned());
    assert!(grain_uses_film_grain_dialect(&placed_stage_ab));
    assert_eq!(
        film_grain_dialect(&placed_stage_ab),
        Ok(FilmGrainDialect::StageAb)
    );
    assert_eq!(
        film_grain_stage_c_from_node(&placed_stage_ab, tt(0)),
        Ok(None)
    );
    crate::prepared::validate_effect_schema_in_project(&placed_stage_ab, &definition, None)
        .expect("placed Stage-A/B node validates");
    assert_eq!(signature(&placed_stage_ab), signature(&fresh_node(&[])));
    // Setting the inert placed legacy amount does not change the grade.
    let mut placed_inert = fresh.clone();
    placed_inert
        .set_static_value_by_parameter(&id("amount"), float(1.0))
        .expect("set placed inert amount");
    assert_eq!(node_grade(&placed_inert), placed_grade);
    assert_eq!(signature(&placed_inert), signature(&fresh));

    // A placed legacy subset keeps the frozen dialect and old amount op.
    let mut legacy = legacy_node(&[("amount", float(0.5))]);
    legacy.instantiate_for_clip("颗粒".to_owned());
    assert!(!grain_uses_film_grain_dialect(&legacy));
    assert_eq!(film_grain_dialect(&legacy), Ok(FilmGrainDialect::Legacy));
    crate::prepared::validate_effect_schema_in_project(&legacy, &definition, None)
        .expect("placed legacy node validates");
    let legacy_graph = build(&legacy).expect("placed legacy compiles");
    assert_eq!(legacy_op(&legacy_graph), Some(0.5));
    assert_eq!(film_grain_op(&legacy_graph), None);
    let width = 9u32;
    let height = 5u32;
    let pixels = test_frame(width as usize, height as usize);
    assert_eq!(
        run_frame(&legacy, &pixels, width, height, tt(0)),
        run_frame(
            &legacy_node(&[("amount", float(0.5))]),
            &pixels,
            width,
            height,
            tt(0)
        ),
        "placement changes no legacy pixels"
    );
}

// ---------------------------------------------------------------------------
// Golden vectors
// ---------------------------------------------------------------------------

const GOLDEN_FRAME: [[f32; 4]; 6] = [
    [0.10, 0.20, 0.30, 1.0],
    [0.50, 0.50, 0.50, 0.5],
    [-0.20, 0.80, 1.25, 0.75],
    [0.90, 0.10, 0.40, 0.0],
    [0.25, 0.75, 0.50, 1.0],
    [1.40, 0.05, 0.05, 0.9],
];

fn golden_bits(pixels: &[[f32; 4]]) -> Vec<[u32; 4]> {
    pixels
        .iter()
        .map(|pixel| {
            [
                pixel[0].to_bits(),
                pixel[1].to_bits(),
                pixel[2].to_bits(),
                pixel[3].to_bits(),
            ]
        })
        .collect()
}

fn golden_render(parameters: FilmGrainParameters, frame_coordinate: f64) -> Vec<[u32; 4]> {
    let grade = FilmGrainGrade::new(parameters, frame_coordinate).expect("golden grade");
    let mut frame = GOLDEN_FRAME.to_vec();
    film_grain_frame_f32(&mut frame, 3, 2, &grade).expect("golden frame");
    golden_bits(&frame)
}

#[test]
fn fixed_small_frame_golden_vectors_pin_the_clean_room_kernel() {
    // Default grade at frame coordinate 0 (3 columns x 2 rows, row-major).
    let default_bits: [[u32; 4]; 6] = [
        [1036469932, 1044464586, 1050141848, 1065353216],
        [1056879970, 1057030045, 1056994624, 1056964608],
        [3193365583, 1062009452, 1067450368, 1061158912],
        [1063675494, 1036831949, 1053609165, 0],
        [1047967078, 1061166192, 1057017608, 1065353216],
        [1068708659, 1031907778, 1032600084, 1063675494],
    ];
    assert_eq!(
        golden_render(FilmGrainParameters::default(), 0.0),
        default_bits,
        "default Stage-A golden vector (tag 197, frame 0)"
    );
    // The golden frame is non-identity and alpha 0 pixel 3 stays bit-untouched.
    assert_ne!(golden_bits(&GOLDEN_FRAME), default_bits);
    assert_eq!(
        default_bits[3],
        [0.9_f32.to_bits(), 0.1_f32.to_bits(), 0.4_f32.to_bits(), 0]
    );

    // Coloured, animated, tinted, screen-blended grade at frame 2.5
    // (animation_speed .5 -> k=1, f=.25, animation_smoothly 1 -> w=.25).
    let custom = FilmGrainParameters {
        intensity: 40.0,
        grain_size: 2.25,
        softness: 6.0,
        aspect_ratio: 1.5,
        red_strength: 1.5,
        green_strength: 0.75,
        blue_strength: 2.0,
        red_size: 1.25,
        green_size: 3.0,
        blue_size: 0.5,
        monochrome: false,
        saturation: 0.75,
        tint_amount: 45.0,
        tint_color: [0.9, 0.5, 0.3],
        blend_mode: FilmGrainBlendMode::Screen,
        shadows: 1.5,
        midtones: 0.5,
        highlights: 2.0,
        midpoint: 0.4,
        animation_speed: 0.5,
        animation_smoothly: 1.0,
        random_seed: 7.0,
        ..Default::default()
    };
    let custom_bits: [[u32; 4]; 6] = [
        [3218190308, 3198050840, 1061745697, 1065353216],
        [3195238320, 1050079341, 1057481255, 1056964608],
        [3223022759, 1060459992, 1067450368, 1061158912],
        [1063675494, 1036831949, 1053609165, 0],
        [3204915422, 1059330092, 1057268433, 1065353216],
        [1068708659, 3188709453, 1058805947, 1063675494],
    ];
    assert_eq!(
        golden_render(custom, 2.5),
        custom_bits,
        "coloured animated screen golden vector"
    );

    // Monochrome overlay at a negative frame coordinate: -0.25 * .25 = -.0625
    // -> k=-1, f=.9375, animation_smoothly .5 -> w=.46875; the two's-complement
    // u32 lattice index keeps negative time deterministic.
    let mono = FilmGrainParameters {
        intensity: 60.0,
        grain_size: 3.0,
        softness: 10.0,
        aspect_ratio: 0.5,
        monochrome: true,
        saturation: 0.0,
        tint_amount: 80.0,
        tint_color: [0.8, 0.4, 0.2],
        blend_mode: FilmGrainBlendMode::Overlay,
        shadows: 0.5,
        midtones: 2.0,
        highlights: 3.0,
        midpoint: 0.45,
        animation_speed: 0.25,
        animation_smoothly: 0.5,
        random_seed: 10000.0,
        ..Default::default()
    };
    let mono_grade = FilmGrainGrade::new(mono, -0.25).expect("mono golden grade");
    assert_eq!(
        (mono_grade.sample_index(), mono_grade.next_sample_index()),
        (-1, 0)
    );
    assert_eq!(mono_grade.blend_weight().to_bits(), 0.46875_f32.to_bits());
    let mono_bits: [[u32; 4]; 6] = [
        [3216356768, 3213346133, 3201399804, 1065353216],
        [3200463272, 1035322744, 1051050720, 1056964608],
        [3192704205, 1071079345, 1067450368, 1061158912],
        [1063675494, 1036831949, 1053609165, 0],
        [3127198720, 1059194723, 1054719821, 1065353216],
        [1068708659, 1049335749, 1041557628, 1063675494],
    ];
    assert_eq!(
        golden_render(mono, -0.25),
        mono_bits,
        "monochrome overlay negative-frame golden vector"
    );

    // Determinism: repeating the exact grade/frame reproduces the same bits.
    assert_eq!(
        golden_render(FilmGrainParameters::default(), 0.0),
        default_bits
    );
}
