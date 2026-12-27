//! COL-01 Lumetri Color Stage A integration tests.
//!
//! Covers the fresh 13-key schema and workbook order, the new `builtin.lumetri_color`
//! registry identity, hash/shape tag 204, cost 12, the reserved scratch ceiling,
//! CPU-only FullFrame admission, authored animation/placement, fail-closed
//! validation, the new group, and graph-vs-kernel parity. Kernel-level unit
//! oracles live in `lumetri_color.rs`; the oracle below is an independent f64
//! transcription of the disclosed Mondrian clean-room contract in
//! `.work/col01-design.md` §4, not an Adobe/Resolve parity reference.

use std::collections::BTreeSet;
use std::hash::Hasher;

use mondrian_core::{
    automation::{Keyframe, ParameterUnit, PropertyDescriptor, PropertyValue, PropertyValueType},
    Color, ColorFrameAlpha, ImageSampling, TimelineTime, WorkingColorSpace,
};

use crate::{
    apply_compiled_effect_graph, apply_compiled_effect_graph_rgba_f32,
    apply_lumetri_color_rgba_f32_controlled, build_effect_render_graph, compile_clip_effect_graph,
    compiled_effect_graph_supports_rgba_f32, effect_definition, effect_library_types,
    instantiate_effect_node, lower_effect_graph_to_gpu_plan, lumetri_color_frame_f32,
    lumetri_color_grade_from_node, EffectColorDomain, EffectDeterminism, EffectExecutionModes,
    EffectFloatFrameView, EffectFrameExtent, EffectGraphBuildError, EffectGraphNodeId,
    EffectGraphNodeKind, EffectGraphTopology, EffectNode, EffectNodeExt, EffectProcessingBackend,
    EffectRenderGraph, EffectRenderOp, EffectResourceLifetime, EffectRoiPropagation,
    EffectTemporalInputExtent, EffectType, EffectValueFormat, EffectWorkingPrecision,
    LumetriColorError, LumetriColorExecutionError, LumetriColorGrade, LumetriColorParameters,
    ThreeWayColorGrade, LUMETRI_COLOR_DEFAULT_GRAY, LUMETRI_COLOR_ESTIMATED_COST,
    LUMETRI_COLOR_GROUP_BASIC, LUMETRI_COLOR_MAX_SCRATCH_FRAMES, LUMETRI_COLOR_PARAMETER_IDS,
    LUMETRI_COLOR_STAGE_A_PARAMETER_IDS,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;
const WORKING_SPACES: [WorkingColorSpace; 4] = [
    WorkingColorSpace::LinearRec709,
    WorkingColorSpace::LinearRec2020,
    WorkingColorSpace::LinearP3D65,
    WorkingColorSpace::AcesCg,
];

type ControlMutation = fn(&mut LumetriColorParameters);

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("valid test time")
}

fn path(parameter: &str) -> String {
    EffectType::LumetriColor.property_path(parameter)
}

fn id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::LumetriColor
        .parameter_id(parameter)
        .expect("Lumetri Color parameter id")
}

fn float(value: f32) -> PropertyValue {
    PropertyValue::Float(value)
}

fn color(r: f32, g: f32, b: f32, a: f32) -> PropertyValue {
    PropertyValue::Color(Color { r, g, b, a })
}

fn fresh_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::LumetriColor);
    for (parameter, value) in params {
        effect
            .set_static_value_by_parameter(&id(parameter), value.clone())
            .unwrap_or_else(|error| panic!("set fresh {parameter}: {error:?}"));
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

fn with_named_key(effect: &EffectNode, key: &str, value: PropertyValue) -> EffectNode {
    let mut node = effect.clone();
    let descriptor = PropertyDescriptor::new(path(key), key, value);
    node.define_property(descriptor);
    node
}

fn with_duplicate_identity(effect: &EffectNode) -> EffectNode {
    let mut node = effect.clone();
    let descriptor = PropertyDescriptor::new(
        path("basic_hdr_white_duplicate"),
        "Duplicate HDR white",
        float(100.0),
    )
    .with_parameter_id(id("basic_hdr_white"));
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

fn lumetri_op(graph: &EffectRenderGraph) -> Option<LumetriColorGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::LumetriColor { grade }, .. }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::LumetriColor { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn lumetri_op_count(graph: &EffectRenderGraph) -> usize {
    graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::LumetriColor { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::LumetriColor { .. },
                        ..
                    }
            )
        })
        .count()
}

fn node_grade(effect: &EffectNode) -> LumetriColorGrade {
    lumetri_color_grade_from_node(effect, tt(0), WS).expect("Lumetri Color grade at t=0")
}

fn node_grade_at(effect: &EffectNode, time: TimelineTime) -> LumetriColorGrade {
    lumetri_color_grade_from_node(effect, time, WS).expect("Lumetri Color grade at time")
}

fn node_grade_in(effect: &EffectNode, space: WorkingColorSpace) -> LumetriColorGrade {
    lumetri_color_grade_from_node(effect, tt(0), space).expect("Lumetri Color grade in space")
}

fn grade_with(mutate: impl FnOnce(&mut LumetriColorParameters)) -> LumetriColorGrade {
    LumetriColorGrade::new(parameters_with(mutate), WS).expect("valid test grade")
}

fn parameters_with(mutate: impl FnOnce(&mut LumetriColorParameters)) -> LumetriColorParameters {
    let mut parameters = LumetriColorParameters::default();
    mutate(&mut parameters);
    parameters
}

fn grade_in(
    space: WorkingColorSpace,
    mutate: impl FnOnce(&mut LumetriColorParameters),
) -> LumetriColorGrade {
    LumetriColorGrade::new(parameters_with(mutate), space).expect("valid test grade")
}

/// Recorder for the exact bytes written by `hash_signature`/`hash_state`.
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

fn grade_hash_bytes(grade: &LumetriColorGrade) -> Vec<u8> {
    let mut hasher = RecordingHasher::default();
    grade.hash_state(&mut hasher);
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

fn validate_prepared(effect: &EffectNode) -> Result<(), EffectGraphBuildError> {
    let definition = effect_definition(&EffectType::LumetriColor).expect("definition");
    crate::prepared::validate_effect_schema_in_project(effect, &definition, None)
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

fn default_grouped_schema() -> Vec<(String, String, String)> {
    let fresh = EffectNode::with_defaults(EffectType::LumetriColor);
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

// ---------------------------------------------------------------------------
// Independent f64 transcription of the disclosed clean-room contract
// ---------------------------------------------------------------------------

fn ref_smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    if edge1 <= edge0 {
        return if x < edge0 { 0.0 } else { 1.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn ref_identity(p: &LumetriColorParameters) -> bool {
    let g0 = f64::from(LUMETRI_COLOR_DEFAULT_GRAY);
    let wb = [
        f64::from(p.white_balance[0]),
        f64::from(p.white_balance[1]),
        f64::from(p.white_balance[2]),
    ];
    wb == [g0, g0, g0]
        && p.temperature == 0.0
        && p.tint == 0.0
        && p.basic_saturation == 100.0
        && p.exposure == 0.0
        && p.contrast == 0.0
        && p.highlights == 0.0
        && p.shadows == 0.0
        && p.whites == 0.0
        && p.blacks == 0.0
        && (!p.high_dynamic_range || p.hdr_specular == 0.0)
}

fn ref_rgb(
    p: &LumetriColorParameters,
    space: WorkingColorSpace,
    rgb: [f32; 3],
) -> Option<[f64; 3]> {
    if !rgb.iter().all(|channel| channel.is_finite()) {
        return Some(rgb.map(f64::from));
    }
    if ref_identity(p) {
        return Some(rgb.map(f64::from));
    }
    let mut x = rgb.map(f64::from);
    let g0 = f64::from(LUMETRI_COLOR_DEFAULT_GRAY);
    let wb_default = p.white_balance[0] == LUMETRI_COLOR_DEFAULT_GRAY
        && p.white_balance[1] == LUMETRI_COLOR_DEFAULT_GRAY
        && p.white_balance[2] == LUMETRI_COLOR_DEFAULT_GRAY;
    if !wb_default {
        for (channel, value) in x.iter_mut().enumerate() {
            let sample = f64::from(p.white_balance[channel]).max(1.0 / 255.0);
            let gain = (g0 / sample).clamp(0.25, 4.0);
            *value *= gain;
        }
        if !x.iter().all(|value| value.is_finite()) {
            return None;
        }
    }
    if p.temperature != 0.0 || p.tint != 0.0 {
        let u = f64::from(p.temperature) / 300.0;
        let v = f64::from(p.tint) / 300.0;
        let red_gain = 2.0_f64.powf(0.5 * u + 0.25 * v);
        let green_gain = 2.0_f64.powf(-0.5 * v);
        let blue_gain = 2.0_f64.powf(-0.5 * u + 0.25 * v);
        x = [x[0] * red_gain, x[1] * green_gain, x[2] * blue_gain];
        if !x.iter().all(|value| value.is_finite()) {
            return None;
        }
    }
    if p.exposure != 0.0 {
        let scale = 2.0_f64.powf(f64::from(p.exposure));
        x = [x[0] * scale, x[1] * scale, x[2] * scale];
        if !x.iter().all(|value| value.is_finite()) {
            return None;
        }
    }
    let tone_active = p.contrast != 0.0
        || p.highlights != 0.0
        || p.shadows != 0.0
        || p.whites != 0.0
        || p.blacks != 0.0
        || (p.high_dynamic_range && p.hdr_specular != 0.0);
    if tone_active {
        let l = space.luminance_coefficients().map(f64::from);
        let y = x[0] * l[0] + x[1] * l[1] + x[2] * l[2];
        if y > 0.0 {
            let z = if p.high_dynamic_range {
                y * 100.0 / f64::from(p.basic_hdr_white)
            } else {
                y.clamp(0.0, 1.0)
            };
            let t = z / (z + 0.18);
            let mut delta = (f64::from(p.contrast) / 150.0) * (2.0 * t - 1.0);
            delta += (f64::from(p.shadows) / 150.0) * (1.0 - ref_smoothstep(0.0, 0.5, t))
                + (f64::from(p.highlights) / 150.0) * ref_smoothstep(0.5, 1.0, t)
                + (f64::from(p.blacks) / 150.0) * (1.0 - ref_smoothstep(0.0, 0.25, t))
                + (f64::from(p.whites) / 150.0) * ref_smoothstep(0.75, 1.0, t);
            if p.high_dynamic_range {
                delta += (f64::from(p.hdr_specular) / 150.0) * ref_smoothstep(1.0, 2.0, z);
            }
            let gain = 2.0_f64.powf(delta);
            x = [x[0] * gain, x[1] * gain, x[2] * gain];
            if !x.iter().all(|value| value.is_finite()) {
                return None;
            }
        }
    }
    if p.basic_saturation != 100.0 {
        let l = space.luminance_coefficients().map(f64::from);
        let y = x[0] * l[0] + x[1] * l[1] + x[2] * l[2];
        let scale = f64::from(p.basic_saturation) / 100.0;
        x = [
            y + (x[0] - y) * scale,
            y + (x[1] - y) * scale,
            y + (x[2] - y) * scale,
        ];
        if !x.iter().all(|value| value.is_finite()) {
            return None;
        }
    }
    Some(x)
}

fn ref_pixel(p: &LumetriColorParameters, space: WorkingColorSpace, pixel: [f32; 4]) -> [f64; 4] {
    let original = pixel.map(f64::from);
    if ref_identity(p) {
        return original;
    }
    if !pixel.iter().all(|value| value.is_finite()) || pixel[3] <= 0.0 {
        return original;
    }
    match ref_rgb(p, space, [pixel[0], pixel[1], pixel[2]]) {
        Some(rgb) => [rgb[0], rgb[1], rgb[2], original[3]],
        None => original,
    }
}

fn assert_close(actual: f32, expected: f64, context: &str) {
    let actual_f64 = f64::from(actual);
    let tolerance = 2.0e-5 * expected.abs().max(1.0);
    assert!(
        (actual_f64 - expected).abs() <= tolerance,
        "{context}: actual {actual} ({actual_f64}), expected {expected}, tolerance {tolerance}"
    );
}

fn assert_pixels_match_oracle(
    p: &LumetriColorParameters,
    space: WorkingColorSpace,
    input: &[[f32; 4]],
    output: &[[f32; 4]],
    context: &str,
) {
    assert_eq!(input.len(), output.len(), "{context}: pixel count");
    for (index, (source, actual)) in input.iter().zip(output.iter()).enumerate() {
        let expected = ref_pixel(p, space, *source);
        assert_eq!(
            actual[3].to_bits(),
            source[3].to_bits(),
            "{context}: pixel {index} alpha must be bit-preserved"
        );
        for channel in 0..3 {
            assert_close(
                actual[channel],
                expected[channel],
                &format!("{context}: pixel {index} channel {channel}"),
            );
        }
    }
}

fn default_grouped_rows() -> Vec<(String, String, String)> {
    default_grouped_schema()
}

// ---------------------------------------------------------------------------
// Schema, identity and registration
// ---------------------------------------------------------------------------

#[test]
fn fresh_schema_has_exactly_thirteen_stage_a_workbook_controls_in_order() {
    let fresh = EffectNode::with_defaults(EffectType::LumetriColor);
    let ordered = default_grouped_rows();
    let labels = [
        ("high_dynamic_range", "高动态范围"),
        ("basic_hdr_white", "基本校正·HDR 白色"),
        ("white_balance", "白平衡"),
        ("temperature", "颜色·色温"),
        ("tint", "颜色·色调"),
        ("basic_saturation", "颜色·饱和度"),
        ("exposure", "曝光度"),
        ("contrast", "亮度·对比度"),
        ("highlights", "高光"),
        ("shadows", "阴影"),
        ("whites", "白色"),
        ("blacks", "黑色"),
        ("hdr_specular", "HDR 高光"),
    ];
    assert_eq!(
        ordered,
        labels
            .iter()
            .map(|(parameter, label)| {
                (
                    parameter.to_string(),
                    label.to_string(),
                    LUMETRI_COLOR_GROUP_BASIC.to_string(),
                )
            })
            .collect::<Vec<_>>(),
        "exactly thirteen workbook-order rows under the one 基本校正 group"
    );
    assert_eq!(ordered.len(), 13);
    assert_eq!(fresh.properties.iter().count(), 13);
    assert_eq!(
        instantiate_effect_node(EffectType::LumetriColor)
            .expect("instantiate")
            .properties
            .iter()
            .count(),
        13
    );
    assert_eq!(
        LUMETRI_COLOR_PARAMETER_IDS, LUMETRI_COLOR_STAGE_A_PARAMETER_IDS,
        "the currently implemented parameter set is exactly Stage A"
    );

    // A new effect key with its own namespace/category and no legacy alias.
    assert_eq!(EffectType::LumetriColor.key(), "builtin.lumetri_color");
    assert_eq!(
        EffectType::from_key("builtin.lumetri_color"),
        EffectType::LumetriColor
    );
    assert_eq!(EffectType::LumetriColor.display_name(), "综合调色");
    assert_eq!(
        EffectType::LumetriColor.property_namespace(),
        "lumetri_color"
    );
    assert_eq!(EffectType::LumetriColor.category_path(), ["颜色", "调色"]);
    assert_ne!(
        EffectType::from_key("builtin.lumetri"),
        EffectType::LumetriColor,
        "no short alias is registered"
    );

    let float_rows: [(&str, f32, f64, f64, f64, ParameterUnit); 11] = [
        (
            "basic_hdr_white",
            100.0,
            100.0,
            1000.0,
            1.0,
            ParameterUnit::Nits,
        ),
        (
            "temperature",
            0.0,
            -300.0,
            300.0,
            0.1,
            ParameterUnit::Unitless,
        ),
        ("tint", 0.0, -300.0, 300.0, 0.1, ParameterUnit::Unitless),
        (
            "basic_saturation",
            100.0,
            0.0,
            300.0,
            0.1,
            ParameterUnit::Percent,
        ),
        ("exposure", 0.0, -7.0, 7.0, 0.01, ParameterUnit::Stops),
        ("contrast", 0.0, -150.0, 150.0, 0.1, ParameterUnit::Unitless),
        (
            "highlights",
            0.0,
            -150.0,
            150.0,
            0.1,
            ParameterUnit::Unitless,
        ),
        ("shadows", 0.0, -150.0, 150.0, 0.1, ParameterUnit::Unitless),
        ("whites", 0.0, -150.0, 150.0, 0.1, ParameterUnit::Unitless),
        ("blacks", 0.0, -150.0, 150.0, 0.1, ParameterUnit::Unitless),
        (
            "hdr_specular",
            0.0,
            -150.0,
            150.0,
            0.1,
            ParameterUnit::Unitless,
        ),
    ];
    for (parameter, default, minimum, maximum, step, unit) in float_rows {
        let row = fresh
            .properties
            .property(&path(parameter))
            .unwrap_or_else(|| panic!("fresh property {parameter}"));
        let descriptor = &row.descriptor;
        let schema = &descriptor.schema;
        let label = labels.iter().find(|(key, _)| *key == parameter).unwrap().1;
        assert_eq!(descriptor.display_name, label);
        assert_eq!(
            descriptor.ui_metadata.group_name.as_deref(),
            Some("基本校正")
        );
        assert_eq!(
            schema.parameter_id.as_str(),
            format!("mondrian.effect.builtin.lumetri_color.{parameter}"),
            "{parameter} definition-stable identity"
        );
        assert_eq!(
            schema.message_id,
            format!("mondrian.effect.builtin.lumetri_color.{parameter}.label"),
            "{parameter} message id"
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
        assert_eq!(numeric[0].hard_range.min, minimum, "{parameter} min");
        assert_eq!(numeric[0].hard_range.max, maximum, "{parameter} max");
        assert_eq!(numeric[0].step, Some(step), "{parameter} UI step");
    }

    let hdr_row = fresh.properties.property(&path("high_dynamic_range")).expect("HDR row");
    assert_eq!(hdr_row.descriptor.display_name, "高动态范围");
    assert_eq!(
        hdr_row.descriptor.ui_metadata.group_name.as_deref(),
        Some("基本校正")
    );
    assert_eq!(
        hdr_row.descriptor.schema.value_type,
        PropertyValueType::Bool
    );
    assert_eq!(
        hdr_row.descriptor.schema.default_value,
        PropertyValue::Bool(false)
    );
    assert!(
        !hdr_row.descriptor.schema.is_animatable,
        "the HDR switch is a static Bool"
    );
    assert_eq!(hdr_row.descriptor.schema.unit, ParameterUnit::Unitless);
    assert!(hdr_row.descriptor.schema.numeric.is_none());
    assert!(hdr_row.descriptor.schema.enum_options.is_empty());

    let wb_row = fresh.properties.property(&path("white_balance")).expect("white balance row");
    assert_eq!(wb_row.descriptor.display_name, "白平衡");
    assert_eq!(
        wb_row.descriptor.ui_metadata.group_name.as_deref(),
        Some("基本校正")
    );
    assert_eq!(
        wb_row.descriptor.schema.value_type,
        PropertyValueType::Color
    );
    assert_eq!(
        wb_row.descriptor.schema.default_value,
        color(
            LUMETRI_COLOR_DEFAULT_GRAY,
            LUMETRI_COLOR_DEFAULT_GRAY,
            LUMETRI_COLOR_DEFAULT_GRAY,
            1.0
        )
    );
    assert!(
        wb_row.descriptor.schema.is_animatable,
        "Color rows are animatable"
    );
    assert_eq!(wb_row.descriptor.schema.unit, ParameterUnit::Unitless);
    assert!(wb_row.descriptor.schema.numeric.is_none());
    assert!(wb_row.descriptor.schema.enum_options.is_empty());

    let groups = ordered.iter().map(|(_, _, group)| group.as_str()).collect::<BTreeSet<_>>();
    assert_eq!(
        groups,
        BTreeSet::from(["基本校正"]),
        "exactly one new group"
    );

    let definition = effect_definition(&EffectType::LumetriColor).expect("definition");
    assert_eq!(definition.key(), "builtin.lumetri_color");
    assert_eq!(definition.display_name(), "综合调色");
    assert_eq!(definition.category_path(), ["颜色", "调色"]);
    assert!(definition.supports_visual_evaluation());
    validate_prepared(&fresh).expect("fresh schema validates");

    let serialized = serde_json::to_value(&fresh).expect("serialize fresh");
    let reopened: EffectNode = serde_json::from_value(serialized).expect("reopen fresh");
    assert_eq!(reopened, fresh);
    validate_prepared(&reopened).expect("reopened fresh validates");
    assert_eq!(node_grade(&reopened), LumetriColorGrade::default());
}

#[test]
fn registration_counts_identity_category_and_reserved_pair_are_exact() {
    let builtins = effect_library_types()
        .into_iter()
        .filter(|effect_type| !matches!(effect_type, EffectType::External(_)))
        .map(|effect_type| effect_type.key())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        builtins.len(),
        191,
        "COL-01 adds the 191st builtin effect (previous tree: 190)"
    );
    assert!(builtins.contains("builtin.lumetri_color"));
    assert!(builtins.contains("builtin.color_compressor"));
    assert!(builtins.contains("builtin.gamut_mapping"));
    assert_eq!(
        effect_library_types()
            .into_iter()
            .filter(|effect_type| !matches!(effect_type, EffectType::External(_)))
            .count(),
        191,
        "EffectType universe is 191 builtins"
    );
    assert_eq!(
        effect_library_types()
            .into_iter()
            .filter(|kind| *kind == EffectType::LumetriColor)
            .count(),
        1,
        "Lumetri Color is registered exactly once"
    );
    assert_eq!(
        instantiate_effect_node(EffectType::LumetriColor)
            .expect("instantiate")
            .properties
            .iter()
            .count(),
        13
    );

    let colors = crate::effect_category_tree();
    let color = colors.iter().find(|node| node.name == "颜色").expect("颜色 category root");
    let grading = color
        .children
        .iter()
        .find(|node| node.name == "调色")
        .expect("颜色 / 调色 category");
    assert!(grading.effects.contains(&EffectType::LumetriColor));
    assert_eq!(
        grading.effects.iter().filter(|kind| **kind == EffectType::LumetriColor).count(),
        1,
        "Lumetri Color appears once in its existing category"
    );

    let default_grade = LumetriColorGrade::default();
    let op = EffectRenderOp::LumetriColor { grade: default_grade };
    assert_eq!(
        hash_tag(&op),
        204,
        "COL-01 takes hash tag 204 after COL-09's 203"
    );
    assert_eq!(
        shape_tag(&op),
        204,
        "COL-01 takes shape tag 204 after COL-09's 203"
    );
    let previous = EffectRenderOp::ThreeWayColor { grade: ThreeWayColorGrade::default() };
    assert_eq!(hash_tag(&previous), 203);
    assert_eq!(shape_tag(&previous), 203);
    assert_eq!(hash_tag(&op), hash_tag(&previous) + 1);
    assert_eq!(shape_tag(&op), shape_tag(&previous) + 1);
    for consumed in [
        1u8, 5, 6, 11, 12, 14, 15, 16, 17, 18, 19, 187, 188, 189, 190, 194, 195, 196, 197, 198,
        199, 200, 201, 202, 203,
    ] {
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
    assert_eq!(op.estimated_cost(), LUMETRI_COLOR_ESTIMATED_COST);
    assert_eq!(op.estimated_cost(), 12);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 2);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        2
    );
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        LUMETRI_COLOR_MAX_SCRATCH_FRAMES
    );
    assert_eq!(
        crate::adjustment::render_op_tile_scratch_bytes(&op, 16, 9),
        0
    );
    assert_eq!(op.cache_policy(), crate::EffectCachePolicy::Deterministic);
    assert!(crate::gpu_pipeline::spatial_pass_for(&op).is_none());

    let requirements = crate::graph::render_op_requirements(&op);
    assert_eq!(requirements.execution_modes, EffectExecutionModes::CPU_F32);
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
        EffectResourceLifetime::Frame
    );

    let definition = effect_definition(&EffectType::LumetriColor).expect("definition");
    let contract = definition.execution_contract();
    assert_eq!(contract.execution_modes, EffectExecutionModes::CPU_F32);
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
    assert_eq!(
        contract.temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(contract.determinism, EffectDeterminism::Deterministic);
    assert_eq!(contract.topology, EffectGraphTopology::GeneralDag);
    assert_eq!(contract.state_model, crate::EffectStateModel::Stateless);
    assert_eq!(contract.resource_lifetime, EffectResourceLifetime::Frame);
}

#[test]
fn excluded_fourteen_and_future_stage_b_c_rows_never_enter_the_schema() {
    let fresh = EffectNode::with_defaults(EffectType::LumetriColor);
    let stage_b = [
        "look",
        "look_intensity",
        "faded_film",
        "creative_sharpen",
        "vibrance",
        "creative_saturation",
        "tint_balance",
    ];
    let stage_c = [
        "hsl_set_color",
        "hsl_add_color",
        "hsl_remove_color",
        "hsl_show_mask",
        "hsl_invert_mask",
        "hsl_denoise",
        "hsl_blur",
        "hsl_correction_temperature",
        "hsl_correction_tint",
        "hsl_correction_contrast",
        "hsl_correction_sharpen",
        "hsl_correction_saturation",
        "vignette_amount",
        "vignette_midpoint",
        "vignette_roundness",
        "vignette_feather",
    ];
    // Plausible parameter spellings for the fourteen workbook rows that are
    // intentionally excluded (no schema, no inert placeholder, no coverage).
    let excluded = [
        "input_lut",
        "basic_intensity",
        "look_color_space",
        "hdr_range",
        "hue_saturation_selector",
        "hue_hue_selector",
        "hue_luminance_selector",
        "luminance_saturation_selector",
        "saturation_saturation_selector",
        "face_detection",
        "wheels_hdr_white",
        "speedgrade_custom_layer",
        "legacy_tone_and_saturation",
        "auto_color_active",
        "brightness",
    ];
    assert_eq!(stage_b.len(), 7);
    assert_eq!(stage_c.len(), 16);
    assert_eq!(
        excluded.len() - 1,
        14,
        "fourteen excluded rows plus the absent Brightness row"
    );
    for (kind, keys) in [
        ("Stage B", &stage_b[..]),
        ("Stage C", &stage_c[..]),
        ("excluded", &excluded[..]),
    ] {
        for key in keys {
            assert!(
                fresh.properties.property(&path(key)).is_none(),
                "{kind} key {key} must not be in the Lumetri Color Stage A schema"
            );
        }
    }
    assert_eq!(
        fresh.properties.iter().count(),
        13,
        "no future or excluded row is smuggled into the schema"
    );
    assert!(
        !fresh.properties.iter().any(|(_, property)| matches!(
            property.descriptor.schema.parameter_id.as_str().rsplit('.').next(),
            Some(key)
                if stage_b.contains(&key) || stage_c.contains(&key) || excluded.contains(&key)
        )),
        "stored parameter keys must be exactly the Stage A rows"
    );

    // Injected future/excluded keys are not accepted as extra bag members;
    // both the prepared validation gate and the graph builder name them.
    for key in ["look", "hsl_show_mask", "input_lut"] {
        let extra = with_named_key(&fresh, key, float(0.0));
        let error =
            validate_prepared(&extra).expect_err("extra future/excluded key must fail prepared");
        invalid(&error, key);
        let error = build(&extra).expect_err("extra future/excluded key must fail graph build");
        invalid(&error, key);
    }
}

#[test]
fn default_and_inert_configurations_emit_no_op_and_preserve_pixels_bitwise() {
    let fresh = fresh_node(&[]);
    let graph = build(&fresh).expect("default builds");
    assert_eq!(lumetri_op_count(&graph), 0, "default node emits no op");
    assert_eq!(lumetri_op(&graph), None);
    validate_prepared(&fresh).expect("default prepared");

    let width = 7usize;
    let height = 5usize;
    let pixels = test_frame(width, height);
    for space in WORKING_SPACES {
        let output = run_frame_in(&fresh, &pixels, width as u32, height as u32, tt(0), space);
        for (index, (left, right)) in output.iter().zip(pixels.iter()).enumerate() {
            for channel in 0..4 {
                assert_eq!(
                    left[channel].to_bits(),
                    right[channel].to_bits(),
                    "default pixel {index} channel {channel} in {space:?}"
                );
            }
        }
    }

    // Inert controls (HDR switch/white with neutral tone, inert specular while
    // HDR is off, ignored Color alpha) do not defeat elision and change no bit.
    let inert_cases: Vec<(&str, Vec<(&str, PropertyValue)>)> = vec![
        (
            "hdr switch alone",
            vec![("high_dynamic_range", PropertyValue::Bool(true))],
        ),
        ("hdr white alone", vec![("basic_hdr_white", float(250.0))]),
        (
            "hdr switch + white, neutral tone",
            vec![
                ("high_dynamic_range", PropertyValue::Bool(true)),
                ("basic_hdr_white", float(200.0)),
            ],
        ),
        (
            "specular while hdr off",
            vec![("hdr_specular", float(120.0))],
        ),
        (
            "white balance alpha only",
            vec![(
                "white_balance",
                color(
                    LUMETRI_COLOR_DEFAULT_GRAY,
                    LUMETRI_COLOR_DEFAULT_GRAY,
                    LUMETRI_COLOR_DEFAULT_GRAY,
                    0.25,
                ),
            )],
        ),
    ];
    for (name, params) in inert_cases {
        let inert = fresh_node(&params);
        let grade = node_grade(&inert);
        assert!(grade.is_identity(), "{name} must be the exact identity");
        let built = build(&inert).unwrap_or_else(|error| panic!("{name} build: {error:?}"));
        assert_eq!(lumetri_op_count(&built), 0, "{name} emits no op");
        assert_eq!(
            signature(&inert),
            signature(&fresh),
            "{name} does not change the signature"
        );
        let output = run_frame(&inert, &pixels, width as u32, height as u32, tt(0));
        for (index, (left, right)) in output.iter().zip(pixels.iter()).enumerate() {
            for channel in 0..4 {
                assert_eq!(
                    left[channel].to_bits(),
                    right[channel].to_bits(),
                    "{name}: pixel {index} channel {channel}"
                );
            }
        }
    }

    // Every remaining effective control, once non-neutral, wakes exactly one op
    // (HDR specular is paired with the HDR switch it is gated by by design).
    let active_cases: Vec<(&str, Vec<(&str, PropertyValue)>)> = vec![
        (
            "white_balance",
            vec![("white_balance", color(0.9, 0.85, 0.75, 1.0))],
        ),
        ("temperature", vec![("temperature", float(25.0))]),
        ("tint", vec![("tint", float(-25.0))]),
        ("basic_saturation", vec![("basic_saturation", float(80.0))]),
        ("exposure", vec![("exposure", float(0.5))]),
        ("contrast", vec![("contrast", float(20.0))]),
        ("highlights", vec![("highlights", float(20.0))]),
        ("shadows", vec![("shadows", float(20.0))]),
        ("whites", vec![("whites", float(20.0))]),
        ("blacks", vec![("blacks", float(20.0))]),
        (
            "hdr_specular with hdr on",
            vec![
                ("high_dynamic_range", PropertyValue::Bool(true)),
                ("hdr_specular", float(20.0)),
            ],
        ),
    ];
    for (name, params) in active_cases {
        let active = fresh_node(&params);
        let grade = node_grade(&active);
        assert!(!grade.is_identity(), "{name} must not be identity");
        let built = build(&active).unwrap_or_else(|error| panic!("{name} build: {error:?}"));
        assert_eq!(
            lumetri_op(&built),
            Some(grade),
            "{name} grade reaches one op"
        );
        assert_eq!(lumetri_op_count(&built), 1, "{name} emits exactly one op");
        assert_ne!(
            signature(&active),
            signature(&fresh),
            "{name} changes the signature"
        );
    }
}

fn node_from_params(p: &LumetriColorParameters) -> EffectNode {
    fresh_node(&[
        (
            "high_dynamic_range",
            PropertyValue::Bool(p.high_dynamic_range),
        ),
        ("basic_hdr_white", float(p.basic_hdr_white)),
        (
            "white_balance",
            color(
                p.white_balance[0],
                p.white_balance[1],
                p.white_balance[2],
                p.white_balance[3],
            ),
        ),
        ("temperature", float(p.temperature)),
        ("tint", float(p.tint)),
        ("basic_saturation", float(p.basic_saturation)),
        ("exposure", float(p.exposure)),
        ("contrast", float(p.contrast)),
        ("highlights", float(p.highlights)),
        ("shadows", float(p.shadows)),
        ("whites", float(p.whites)),
        ("blacks", float(p.blacks)),
        ("hdr_specular", float(p.hdr_specular)),
    ])
}

fn mixed_frame(width: usize, height: usize) -> Vec<[f32; 4]> {
    let mut frame = test_frame(width, height);
    for (index, pixel) in frame.iter_mut().enumerate() {
        if index % 3 == 0 {
            pixel[0] *= 2.2;
            pixel[1] *= 2.2;
            pixel[2] *= 2.2;
        }
    }
    if !frame.is_empty() {
        // The last pixel of the 7x5 test frame has full coverage and a
        // negative working-space luminance; the tone stage must skip it.
        *frame.last_mut().unwrap() = [-0.5, 0.05, 0.02, 1.0];
    }
    frame
}

fn bits3(rgb: [f32; 3]) -> [u32; 3] {
    [rgb[0].to_bits(), rgb[1].to_bits(), rgb[2].to_bits()]
}

fn all_active_parameters() -> LumetriColorParameters {
    LumetriColorParameters {
        high_dynamic_range: true,
        basic_hdr_white: 200.0,
        white_balance: [0.9, 0.85, 0.75, 1.0],
        temperature: 35.0,
        tint: -20.0,
        basic_saturation: 130.0,
        exposure: 0.35,
        contrast: 25.0,
        highlights: 20.0,
        shadows: -10.0,
        whites: 15.0,
        blacks: -12.0,
        hdr_specular: 40.0,
    }
}

#[test]
fn white_balance_reference_gains_match_oracle_and_clamp_at_the_bounds() {
    let pixels = [
        [0.2, 0.4, 0.8, 1.0],
        [0.9, 0.85, 0.75, 0.5],
        [0.0, 1.0, 0.5, 0.25],
        [1.5, -0.1, 0.3, 1.0],
    ];
    let reference = [0.9_f32, 0.85, 0.75];
    let node = fresh_node(&[("white_balance", color(0.9, 0.85, 0.75, 0.25))]);
    let grade = node_grade(&node);
    assert_eq!(grade.parameters().white_balance, [0.9, 0.85, 0.75, 0.25]);
    assert!(!grade.is_identity());
    assert_eq!(lumetri_op(&build(&node).expect("wb builds")), Some(grade));
    let actual = run_frame(&node, &pixels, 4, 1, tt(0));
    assert_pixels_match_oracle(grade.parameters(), WS, &pixels, &actual, "white balance");

    let gain = |sample: f32| -> f64 {
        let sample = f64::from(sample).max(1.0 / 255.0);
        (f64::from(LUMETRI_COLOR_DEFAULT_GRAY) / sample).clamp(0.25, 4.0)
    };
    for (index, pixel) in pixels.iter().enumerate() {
        for channel in 0..3 {
            let expected = f64::from(pixel[channel]) * gain(reference[channel]);
            assert_close(
                actual[index][channel],
                expected,
                &format!("white balance manual gain pixel {index} channel {channel}"),
            );
        }
    }
    // Warm reference sample: red/green are attenuated (their reference sample
    // is above G0) and blue is slightly lifted (its sample is below G0).
    assert!(actual[0][0] < pixels[0][0]);
    assert!(actual[0][1] < pixels[0][1]);
    assert!(actual[0][2] > pixels[0][2]);

    // Default G0 is the exact identity.
    let default_grade = grade_with(|_| {});
    assert_eq!(
        default_grade.apply_rgb([0.123, 0.456, 0.789]),
        [0.123, 0.456, 0.789]
    );

    // A zero sample uses 1/255 and clamps to 4x; a 0.1 sample is also above the
    // upper gain clamp. A sample of 1.0 gives the minimum valid gain G0/1.0
    // (the lower 0.25 clamp is retained defensively but unreachable for
    // validated Color samples in [0, 1]). A G0 channel keeps gain exactly 1.0.
    let low = grade_with(|p| p.white_balance = [0.0, 0.5, 1.0, 1.0]);
    let out = low.apply_rgb([0.2, 0.4, 0.8]);
    let g0 = f64::from(LUMETRI_COLOR_DEFAULT_GRAY);
    assert_close(out[0], 0.2 * 4.0, "low WB clamp 4x");
    assert_close(out[1], 0.4 * (g0 / 0.5), "WB 0.5 sample gain");
    assert_close(out[2], 0.8 * g0, "WB 1.0 sample gives gain G0/1.0");
    let clamped = grade_with(|p| p.white_balance = [0.1, 0.15, 0.9, 1.0]);
    let clamped_out = clamped.apply_rgb([0.5, 0.5, 0.5]);
    assert_close(clamped_out[0], 0.5 * 4.0, "WB 0.1 sample clamps gain to 4x");
    assert_close(
        clamped_out[1],
        0.5 * 4.0,
        "WB 0.15 sample clamps gain to 4x",
    );
    let middle = grade_with(|p| {
        p.white_balance = [
            LUMETRI_COLOR_DEFAULT_GRAY,
            0.5,
            LUMETRI_COLOR_DEFAULT_GRAY,
            1.0,
        ]
    });
    let middle_out = middle.apply_rgb([0.2, 0.4, 0.8]);
    assert_eq!(
        middle_out[0].to_bits(),
        0.2_f32.to_bits(),
        "a G0 sample gives exact 1x gain"
    );
    assert_eq!(
        middle_out[2].to_bits(),
        0.8_f32.to_bits(),
        "a G0 sample gives exact 1x gain"
    );
    assert_close(middle_out[1], 0.4 * (g0 / 0.5), "non-G0 sample still moves");
    assert_close(
        out[1],
        ref_rgb(low.parameters(), WS, [0.2, 0.4, 0.8]).unwrap()[1],
        "WB oracle mid",
    );
}

#[test]
fn temperature_tint_and_exposure_match_oracle_directions_and_endpoints() {
    let base = [0.4_f32, 0.3, 0.2];
    let base64 = base.map(f64::from);

    // +300 temperature: R up by sqrt(2), B down by sqrt(2), G unchanged.
    let warm = grade_with(|p| p.temperature = 300.0);
    let warm_out = warm.apply_rgb(base);
    assert_close(
        warm_out[0],
        base64[0] * 2.0_f64.powf(0.5),
        "temperature +300 red",
    );
    assert_close(warm_out[1], base64[1], "temperature +300 green");
    assert_close(
        warm_out[2],
        base64[2] * 2.0_f64.powf(-0.5),
        "temperature +300 blue",
    );
    assert!(
        warm_out[0] > base[0] && warm_out[2] < base[2],
        "positive temperature is warm"
    );

    // -300 temperature: cold, the inverse gains.
    let cold = grade_with(|p| p.temperature = -300.0);
    let cold_out = cold.apply_rgb(base);
    assert_close(
        cold_out[0],
        base64[0] * 2.0_f64.powf(-0.5),
        "temperature -300 red",
    );
    assert_close(cold_out[1], base64[1], "temperature -300 green");
    assert_close(
        cold_out[2],
        base64[2] * 2.0_f64.powf(0.5),
        "temperature -300 blue",
    );
    assert!(
        cold_out[0] < base[0] && cold_out[2] > base[2],
        "negative temperature is cold"
    );

    // +300 tint: magenta (R and B up, G down). -300 tint: green (R/B down, G up).
    let magenta = grade_with(|p| p.tint = 300.0);
    let magenta_out = magenta.apply_rgb(base);
    assert_close(
        magenta_out[0],
        base64[0] * 2.0_f64.powf(0.25),
        "tint +300 red",
    );
    assert_close(
        magenta_out[1],
        base64[1] * 2.0_f64.powf(-0.5),
        "tint +300 green",
    );
    assert_close(
        magenta_out[2],
        base64[2] * 2.0_f64.powf(0.25),
        "tint +300 blue",
    );
    assert!(
        magenta_out[0] > base[0] && magenta_out[2] > base[2] && magenta_out[1] < base[1],
        "positive tint is magenta"
    );
    let green = grade_with(|p| p.tint = -300.0);
    let green_out = green.apply_rgb(base);
    assert_close(
        green_out[0],
        base64[0] * 2.0_f64.powf(-0.25),
        "tint -300 red",
    );
    assert_close(
        green_out[1],
        base64[1] * 2.0_f64.powf(0.5),
        "tint -300 green",
    );
    assert_close(
        green_out[2],
        base64[2] * 2.0_f64.powf(-0.25),
        "tint -300 blue",
    );
    let green_oracle = ref_rgb(green.parameters(), WS, base).unwrap();
    for channel in 0..3 {
        assert_close(
            green_out[channel],
            green_oracle[channel],
            "negative tint oracle",
        );
    }

    // Combined temperature and tint follows the same gains (u, v).
    let combined = grade_with(|p| {
        p.temperature = 90.0;
        p.tint = -60.0;
    });
    let combined_out = combined.apply_rgb(base);
    let combined_pixels = [
        [base[0], base[1], base[2], 1.0],
        [0.9, 0.1, 0.5, 1.0],
        [1.6, 0.2, -0.05, 1.0],
    ];
    let mut combined_frame = combined_pixels;
    assert!(lumetri_color_frame_f32(
        &mut combined_frame,
        3,
        1,
        &combined
    ));
    assert_pixels_match_oracle(
        combined.parameters(),
        WS,
        &combined_pixels,
        &combined_frame,
        "combined temperature/tint",
    );
    let combined_oracle = ref_rgb(combined.parameters(), WS, base).unwrap();
    for (channel, actual) in combined_out.iter().enumerate() {
        assert_close(
            *actual,
            combined_oracle[channel],
            &format!("combined temperature/tint channel {channel}"),
        );
    }
    let u = 90.0_f64 / 300.0;
    let v = -60.0_f64 / 300.0;
    assert_close(
        combined_out[0],
        base64[0] * 2.0_f64.powf(0.5 * u + 0.25 * v),
        "combined red gain",
    );
    assert_close(
        combined_out[1],
        base64[1] * 2.0_f64.powf(-0.5 * v),
        "combined green gain",
    );
    assert_close(
        combined_out[2],
        base64[2] * 2.0_f64.powf(-0.5 * u + 0.25 * v),
        "combined blue gain",
    );

    // Exposure +1 doubles; -7 and +7 hit their endpoint gains. No output clamp.
    let plus_one = grade_with(|p| p.exposure = 1.0);
    let doubled = plus_one.apply_rgb(base);
    assert_eq!(
        doubled,
        [base[0] * 2.0, base[1] * 2.0, base[2] * 2.0],
        "exposure +1 is exact x2"
    );
    let extended = plus_one.apply_rgb([2.0, -0.25, 0.5]);
    assert_eq!(
        extended,
        [4.0, -0.5, 1.0],
        "exposure keeps extended/negative values unclamped"
    );
    let under = grade_with(|p| p.exposure = -7.0);
    let under_out = under.apply_rgb([0.5, 0.25, 0.75]);
    assert_close(under_out[0], 0.5 * 2.0_f64.powi(-7), "exposure -7 red");
    assert_close(under_out[1], 0.25 * 2.0_f64.powi(-7), "exposure -7 green");
    assert_close(under_out[2], 0.75 * 2.0_f64.powi(-7), "exposure -7 blue");
    let over = grade_with(|p| p.exposure = 7.0);
    let over_out = over.apply_rgb([0.01, 0.005, 0.002]);
    assert_close(over_out[0], 0.01 * 2.0_f64.powi(7), "exposure +7 red");
    assert_close(over_out[1], 0.005 * 2.0_f64.powi(7), "exposure +7 green");
    assert_close(over_out[2], 0.002 * 2.0_f64.powi(7), "exposure +7 blue");
    assert!(
        under_out[0] > 0.0,
        "exposure -7 remains positive on a positive sample"
    );
    assert!(
        over_out[0] > 1.0,
        "exposure +7 is allowed past the unit range"
    );
}

#[test]
fn contrast_tonal_weights_oracle_pivot_endpoints_and_nonpositive_luma_skip() {
    let pivot = [0.18_f32, 0.18, 0.18, 1.0];
    let bright = [0.8_f32, 0.8, 0.8, 1.0];
    let bright_full = [1.0_f32, 1.0, 1.0, 1.0];
    let dark = [0.02_f32, 0.02, 0.02, 1.0];
    let near_black = [0.001_f32, 0.001, 0.001, 1.0];

    // Contrast pivots at 18% scene gray. +150 brightens above / darkens below
    // the pivot and -150 reverses both directions.
    let contrast_plus = grade_with(|p| p.contrast = 150.0);
    let contrast_minus = grade_with(|p| p.contrast = -150.0);
    let at_pivot = contrast_plus.apply_rgb([0.18, 0.18, 0.18]);
    assert!(
        (at_pivot[0] - 0.18).abs() < 2.0e-5,
        "contrast must leave the 18% pivot neutral: {at_pivot:?}"
    );
    let plus_bright = contrast_plus.apply_rgb([0.8, 0.8, 0.8]);
    let plus_dark = contrast_plus.apply_rgb([0.02, 0.02, 0.02]);
    assert!(
        plus_bright[0] > 0.8,
        "positive contrast lifts bright tones: {plus_bright:?}"
    );
    assert!(
        plus_dark[0] < 0.02,
        "positive contrast lowers dark tones: {plus_dark:?}"
    );
    let minus_bright = contrast_minus.apply_rgb([0.8, 0.8, 0.8]);
    let minus_dark = contrast_minus.apply_rgb([0.02, 0.02, 0.02]);
    assert!(
        minus_bright[0] < 0.8,
        "negative contrast lowers bright tones"
    );
    assert!(minus_dark[0] > 0.02, "negative contrast lifts dark tones");
    for (name, grade) in [
        ("contrast +150", &contrast_plus),
        ("contrast -150", &contrast_minus),
    ] {
        let pixels = vec![pivot, bright, bright_full, dark, near_black];
        let mut frame = pixels.clone();
        assert!(lumetri_color_frame_f32(&mut frame, 5, 1, grade));
        assert_pixels_match_oracle(grade.parameters(), WS, &pixels, &frame, name);
    }

    // Each tonal control is confined to its own weight region. Positive lifts
    // the corresponding region; negative lowers it; the opposite extreme stays
    // bit-identical.
    for (parameter, positive, bright_target, positive_increases, untouched) in [
        ("highlights", 150.0_f32, bright, true, dark),
        ("highlights", -150.0_f32, bright, false, dark),
        ("shadows", 150.0_f32, dark, true, bright),
        ("shadows", -150.0_f32, dark, false, bright),
        ("whites", 150.0_f32, bright_full, true, dark),
        ("whites", -150.0_f32, bright_full, false, dark),
        ("blacks", 150.0_f32, near_black, true, bright),
        ("blacks", -150.0_f32, near_black, false, bright),
    ] {
        let grade = LumetriColorGrade::new(
            parameters_with(|parameters| match parameter {
                "highlights" => parameters.highlights = positive,
                "shadows" => parameters.shadows = positive,
                "whites" => parameters.whites = positive,
                "blacks" => parameters.blacks = positive,
                _ => unreachable!(),
            }),
            WS,
        )
        .expect("valid tonal grade");
        let target_out = grade.apply_rgb([bright_target[0], bright_target[1], bright_target[2]]);
        if positive_increases {
            assert!(
                target_out[0] > bright_target[0],
                "{parameter} {positive} must lift its region: {target_out:?} vs {bright_target:?}"
            );
        } else {
            assert!(
                target_out[0] < bright_target[0],
                "{parameter} {positive} must lower its region: {target_out:?} vs {bright_target:?}"
            );
        }
        let untouched_out = grade.apply_rgb([untouched[0], untouched[1], untouched[2]]);
        assert_eq!(
            bits3(untouched_out),
            bits3([untouched[0], untouched[1], untouched[2]]),
            "{parameter} {positive} must not touch the far region"
        );
        let pixels = vec![bright, bright_full, dark, near_black];
        let mut frame = pixels.clone();
        assert!(lumetri_color_frame_f32(&mut frame, 4, 1, &grade));
        assert_pixels_match_oracle(
            grade.parameters(),
            WS,
            &pixels,
            &frame,
            &format!("{parameter} {positive}"),
        );
    }

    // Higher luma carries strictly more highlight/white weight, and lower luma
    // carries strictly more shadow/black weight (around the weight ramps).
    let mid = grade_with(|p| p.highlights = 100.0);
    assert!(mid.apply_rgb([0.7, 0.7, 0.7])[0] > mid.apply_rgb([0.25, 0.25, 0.25])[0]);
    let whites_grade = grade_with(|p| p.whites = 100.0);
    assert!(
        whites_grade.apply_rgb([0.95, 0.95, 0.95])[0] > whites_grade.apply_rgb([0.6, 0.6, 0.6])[0]
    );

    // A non-positive working-space luminance skips the whole tone stage. With
    // only tone controls active the input bits are returned untouched.
    let tone_only = grade_with(|p| {
        p.high_dynamic_range = true;
        p.basic_hdr_white = 100.0;
        p.contrast = 150.0;
        p.highlights = 150.0;
        p.shadows = 150.0;
        p.whites = 150.0;
        p.blacks = 150.0;
        p.hdr_specular = 150.0;
    });
    let negative_luma = [-1.0_f32, 0.2, 0.1];
    assert!(
        negative_luma[0] * 0.2126 + negative_luma[1] * 0.7152 + negative_luma[2] * 0.0722 < 0.0,
        "fixture must have Y <= 0"
    );
    assert_eq!(
        bits3(tone_only.apply_rgb(negative_luma)),
        bits3(negative_luma),
        "Y <= 0 must skip the complete tone stage including HDR specular"
    );
    // The same controls do change a positive-luma pixel.
    assert_ne!(
        bits3(tone_only.apply_rgb([0.4, 0.3, 0.2])),
        bits3([0.4, 0.3, 0.2])
    );
}

#[test]
fn hdr_switch_white_and_specular_match_oracle_and_follow_the_gating_contract() {
    let sdr = [0.2_f32, 0.4, 0.6];
    let hdr_pixel = [1.5_f32, 1.5, 1.5];
    let bright_full = [2.5_f32, 2.5, 2.5];

    let contrast_off = grade_with(|p| p.contrast = 60.0);
    let contrast_off_with_inert = grade_with(|p| {
        p.contrast = 60.0;
        p.basic_hdr_white = 200.0;
        p.hdr_specular = 100.0;
    });
    assert!(!contrast_off_with_inert.parameters().high_dynamic_range);
    for pixel in [sdr, hdr_pixel, bright_full, [0.5, 0.5, 0.5]] {
        assert_eq!(
            bits3(contrast_off_with_inert.apply_rgb(pixel)),
            bits3(contrast_off.apply_rgb(pixel)),
            "HDR off must ignore basic_hdr_white and hdr_specular"
        );
    }

    // HDR on with white 100 and specular 0 is the same scalar z=Y for Y<=1;
    // for Y>1 it leaves the SDR clamp and changes non-neutral tone output.
    let contrast_on_100 = grade_with(|p| {
        p.high_dynamic_range = true;
        p.basic_hdr_white = 100.0;
        p.contrast = 60.0;
    });
    let on_sdr = contrast_on_100.apply_rgb(sdr);
    let off_sdr = contrast_off.apply_rgb(sdr);
    assert_close(on_sdr[0], f64::from(off_sdr[0]), "W=100 SDR red");
    assert_close(on_sdr[1], f64::from(off_sdr[1]), "W=100 SDR green");
    assert_close(on_sdr[2], f64::from(off_sdr[2]), "W=100 SDR blue");
    let on_hdr = contrast_on_100.apply_rgb(hdr_pixel);
    let off_hdr = contrast_off.apply_rgb(hdr_pixel);
    assert!(
        (on_hdr[0] - off_hdr[0]).abs() > 1.0e-3,
        "HDR toggle with non-neutral tone must differ above Y>1: on={on_hdr:?} off={off_hdr:?}"
    );
    assert_close(
        on_hdr[0],
        ref_rgb(contrast_on_100.parameters(), WS, hdr_pixel).unwrap()[0],
        "HDR W=100 contrast oracle",
    );
    assert_close(
        off_hdr[0],
        ref_rgb(contrast_off.parameters(), WS, hdr_pixel).unwrap()[0],
        "SDR contrast oracle",
    );

    // White point changes the tone pivot/weight scale in HDR mode.
    let make = |white: f32| {
        grade_with(|p| {
            p.high_dynamic_range = true;
            p.basic_hdr_white = white;
            p.contrast = 60.0;
        })
    };
    let on200 = make(200.0);
    let on1000 = make(1000.0);
    let out200 = on200.apply_rgb(hdr_pixel);
    let out1000 = on1000.apply_rgb(hdr_pixel);
    assert_ne!(
        bits3(out200),
        bits3(on_hdr),
        "white 200 changes the HDR tone weight"
    );
    assert_ne!(
        bits3(out1000),
        bits3(on_hdr),
        "white 1000 changes the HDR tone weight"
    );
    assert_ne!(
        bits3(out200),
        bits3(out1000),
        "different HDR whites differ for Y>1"
    );
    // With white 1000 and Y=1.5, z=0.15 < 0.18, so positive contrast darkens
    // the pixel instead of lifting it: the pivot moved.
    assert!(
        out1000[0] < 1.5,
        "white 1000 moves the contrast pivot above Y=1.5: {out1000:?}"
    );
    for (name, grade) in [
        ("HDR white 200", &on200),
        ("HDR white 1000", &on1000),
        ("HDR white 100", &contrast_on_100),
    ] {
        let pixels = vec![
            [sdr[0], sdr[1], sdr[2], 1.0],
            [1.5, 1.5, 1.5, 1.0],
            [2.5, 2.5, 2.5, 1.0],
            [0.5, 0.5, 0.5, 1.0],
        ];
        let mut frame = pixels.clone();
        assert!(lumetri_color_frame_f32(&mut frame, 4, 1, grade));
        assert_pixels_match_oracle(grade.parameters(), WS, &pixels, &frame, name);
    }

    // HDR specular is gated to z > 1; +150 lifts and -150 lowers only there.
    let spec_positive = grade_with(|p| {
        p.high_dynamic_range = true;
        p.hdr_specular = 150.0;
    });
    let spec_negative = grade_with(|p| {
        p.high_dynamic_range = true;
        p.hdr_specular = -150.0;
    });
    for grade in [&spec_positive, &spec_negative] {
        assert!(!grade.is_identity());
        let below = [0.5_f32, 0.5, 0.5];
        assert_eq!(
            bits3(grade.apply_rgb(below)),
            bits3(below),
            "specular must not touch z <= 1"
        );
        let at_one = grade.apply_rgb([0.9, 0.9, 0.9]);
        assert_eq!(
            bits3(at_one),
            bits3([0.9, 0.9, 0.9]),
            "below z=1 smoothstep(1,2,z) is exactly zero"
        );
    }
    let positive_mid = spec_positive.apply_rgb([1.5, 1.5, 1.5]);
    let negative_mid = spec_negative.apply_rgb([1.5, 1.5, 1.5]);
    assert!(positive_mid[0] > 1.5, "positive specular lifts z in (1,2)");
    assert!(negative_mid[0] < 1.5, "negative specular lowers z in (1,2)");
    let positive_full = spec_positive.apply_rgb([2.5, 2.5, 2.5]);
    let negative_full = spec_negative.apply_rgb([2.5, 2.5, 2.5]);
    assert_close(positive_full[0], 2.5 * 2.0, "specular +150 at z>=2 doubles");
    assert_close(negative_full[0], 2.5 * 0.5, "specular -150 at z>=2 halves");
    for (name, grade) in [
        ("HDR specular +150", &spec_positive),
        ("HDR specular -150", &spec_negative),
    ] {
        let pixels = vec![
            [0.5, 0.5, 0.5, 1.0],
            [0.9, 0.9, 0.9, 1.0],
            [1.5, 1.5, 1.5, 1.0],
            [2.5, 2.5, 2.5, 1.0],
        ];
        let mut frame = pixels.clone();
        assert!(lumetri_color_frame_f32(&mut frame, 4, 1, grade));
        assert_pixels_match_oracle(grade.parameters(), WS, &pixels, &frame, name);
    }

    // With HDR off, specular is inert even with non-neutral contrast.
    let off_with_spec = grade_with(|p| {
        p.contrast = 60.0;
        p.hdr_specular = 150.0;
    });
    for pixel in [sdr, hdr_pixel, bright_full] {
        assert_eq!(
            bits3(off_with_spec.apply_rgb(pixel)),
            bits3(contrast_off.apply_rgb(pixel)),
            "specular is inert when HDR is off"
        );
    }

    // With a very high white point, z stays below 1 so specular is inert for
    // those pixels, although the grade (non-zero specular with HDR on) is not
    // the identity and still emits an op.
    let high_white_spec = grade_with(|p| {
        p.high_dynamic_range = true;
        p.basic_hdr_white = 1000.0;
        p.hdr_specular = 150.0;
    });
    assert!(!high_white_spec.is_identity());
    assert_eq!(
        bits3(high_white_spec.apply_rgb([1.0, 1.0, 1.0])),
        bits3([1.0, 1.0, 1.0]),
        "white 1000 puts Y=1 below z=1, so specular is inert there"
    );
}

#[test]
fn basic_saturation_matches_oracle_directions_and_endpoints_without_output_clamp() {
    let colored = [0.6_f32, 0.3, 0.1];
    let l = WS.luminance_coefficients().map(f64::from);
    let y64 =
        f64::from(colored[0]) * l[0] + f64::from(colored[1]) * l[1] + f64::from(colored[2]) * l[2];
    let gray = [y64 as f32, y64 as f32, y64 as f32];

    // 0 -> working-space luminance gray.
    let desaturated = grade_with(|p| p.basic_saturation = 0.0);
    let out = desaturated.apply_rgb(colored);
    for (channel, actual) in out.iter().enumerate() {
        assert_close(*actual, y64, &format!("saturation 0 channel {channel}"));
    }
    // 100 -> exact skip even when other stages are active.
    let neutral_100 = grade_with(|p| {
        p.temperature = 30.0;
        p.exposure = 0.5;
        p.contrast = 40.0;
        p.basic_saturation = 100.0;
    });
    let without_sat = grade_with(|p| {
        p.temperature = 30.0;
        p.exposure = 0.5;
        p.contrast = 40.0;
    });
    for pixel in [colored, [0.05, 0.3, 0.9], [1.4, 0.2, 0.1]] {
        assert_eq!(
            bits3(neutral_100.apply_rgb(pixel)),
            bits3(without_sat.apply_rgb(pixel)),
            "basic_saturation=100 must be an exact skip"
        );
    }

    // 50 moves channels halfway toward luminance; 300 scales chroma 3x.
    let half = grade_with(|p| p.basic_saturation = 50.0);
    let half_out = half.apply_rgb(colored);
    for channel in 0..3 {
        let expected = y64 + (f64::from(colored[channel]) - y64) * 0.5;
        assert_close(
            half_out[channel],
            expected,
            &format!("saturation 50 channel {channel}"),
        );
    }
    let triple = grade_with(|p| p.basic_saturation = 300.0);
    let triple_out = triple.apply_rgb(colored);
    for channel in 0..3 {
        let expected = y64 + (f64::from(colored[channel]) - y64) * 3.0;
        assert_close(
            triple_out[channel],
            expected,
            &format!("saturation 300 channel {channel}"),
        );
    }
    assert!(
        triple_out[2] < 0.0,
        "3x chroma is not clamped, so blue goes negative: {triple_out:?}"
    );
    assert!(
        triple_out[0] > 1.0,
        "3x chroma is not clamped, so red exceeds 1: {triple_out:?}"
    );
    assert!(half_out[0] < colored[0] && half_out[0] > out[0]);
    assert!(triple_out[0] > colored[0]);
    assert_eq!(
        bits3(gray),
        bits3(out),
        "0 saturation returns the same gray bits"
    );

    let pixels = vec![
        [colored[0], colored[1], colored[2], 1.0],
        [0.9, 0.1, 0.5, 1.0],
        [1.6, 0.2, -0.05, 0.5],
    ];
    for (name, grade) in [
        ("saturation 0", &desaturated),
        ("saturation 50", &half),
        ("saturation 300", &triple),
        ("saturation 100 with other stages", &neutral_100),
    ] {
        let mut frame = pixels.clone();
        assert!(lumetri_color_frame_f32(&mut frame, 3, 1, grade));
        assert_pixels_match_oracle(grade.parameters(), WS, &pixels, &frame, name);
    }
}

#[test]
fn all_controls_combined_follow_the_fixed_pipeline_order_and_match_the_oracle() {
    let params = all_active_parameters();
    let node = node_from_params(&params);
    let grade = node_grade(&node);
    assert_eq!(grade.parameters(), &params);
    let graph = build(&node).expect("all-active builds");
    assert_eq!(lumetri_op(&graph), Some(grade));
    assert_eq!(lumetri_op_count(&graph), 1);

    let width = 7usize;
    let height = 5usize;
    let pixels = mixed_frame(width, height);
    let actual = run_frame(&node, &pixels, width as u32, height as u32, tt(0));
    assert_pixels_match_oracle(&params, WS, &pixels, &actual, "all controls combined");
    let mut reference = pixels.clone();
    assert!(lumetri_color_frame_f32(
        &mut reference,
        width,
        height,
        &grade
    ));
    assert_eq!(
        actual, reference,
        "graph route equals the frame reference bitwise"
    );
    assert!(
        pixels.iter().zip(actual.iter()).any(|(source, result)| bits3([
            source[0], source[1], source[2]
        ]) != bits3([
            result[0], result[1], result[2]
        ])),
        "an all-active grade must change at least one eligible pixel"
    );

    // The fixed WB -> temp/tint -> exposure -> tone -> saturation order is what
    // the independent f64 oracle above computes. Show order sensitivity with a
    // deliberately reversed exposure/tone pair on a single pixel: the design
    // order matches the oracle, while tone-before-exposure would not.
    let order_grade = grade_with(|p| {
        p.exposure = 1.0;
        p.contrast = 120.0;
    });
    let pixel = [0.18_f32, 0.18, 0.18];
    let actual_order = order_grade.apply_rgb(pixel);
    let expected_order = ref_rgb(order_grade.parameters(), WS, pixel).unwrap();
    assert_close(actual_order[0], expected_order[0], "design pipeline order");
    // Tone-then-exposure alternative: contrast at the original pivot gives no
    // change, then exposure doubles; the design's exposure-first order gives a
    // different contrast weight at 2x the pivot luma.
    let l = WS.luminance_coefficients().map(f64::from);
    let y = f64::from(pixel[0]) * l[0] + f64::from(pixel[1]) * l[1] + f64::from(pixel[2]) * l[2];
    let t = y / (y + 0.18);
    let tone_delta = 1.2 * (2.0 * t - 1.0);
    let reversed_translation = 2.0 * f64::from(pixel[0]) * 2.0_f64.powf(tone_delta);
    assert!(
        (f64::from(actual_order[0]) - reversed_translation).abs() > 1.0e-3,
        "tone-before-exposure would give {reversed_translation}; design order gave {actual_order:?}"
    );
}

#[test]
fn working_space_luminance_changes_pixels_grade_and_hash() {
    let node = fresh_node(&[("contrast", float(120.0)), ("basic_saturation", float(0.0))]);
    let base_grade = node_grade_in(&node, WS);
    let sample = [[0.8_f32, 0.4, 0.1, 1.0], [0.3, 0.5, 0.2, 0.5]];
    let base_output = run_frame_in(&node, &sample, 2, 1, tt(0), WS);
    let base_hash = grade_hash_bytes(&base_grade);
    let base_signature = signature_in(&node, tt(0), WS);
    let mut seen_outputs = vec![base_output.clone()];
    let mut seen_hashes = vec![base_hash.clone()];
    let mut seen_signatures = vec![base_signature];
    for space in WORKING_SPACES.into_iter().skip(1) {
        let grade = node_grade_in(&node, space);
        assert_eq!(
            grade.parameters(),
            base_grade.parameters(),
            "same authored controls"
        );
        assert_eq!(grade.working_color_space(), space);
        assert_eq!(
            grade.luminance_coefficients(),
            space.luminance_coefficients()
        );
        assert_ne!(grade, base_grade);
        let hash = grade_hash_bytes(&grade);
        assert_ne!(
            hash, base_hash,
            "luminance coefficients must enter the grade hash for {space:?}"
        );
        let output = run_frame_in(&node, &sample, 2, 1, tt(0), space);
        assert_ne!(
            output, base_output,
            "different luminance changes the pixel for {space:?}"
        );
        let signature = signature_in(&node, tt(0), space);
        assert_ne!(
            signature, base_signature,
            "different luminance changes the compiled signature for {space:?}"
        );
        assert_pixels_match_oracle(
            grade.parameters(),
            space,
            &sample,
            &output,
            &format!("workspace {space:?}"),
        );
        for previous in &seen_outputs {
            assert_ne!(
                &output, previous,
                "each working space must produce a distinct output"
            );
        }
        for previous in &seen_hashes {
            assert_ne!(
                &hash, previous,
                "each working space needs a distinct grade hash"
            );
        }
        for previous in &seen_signatures {
            assert_ne!(
                &signature, previous,
                "each working space needs a distinct signature"
            );
        }
        seen_outputs.push(output);
        seen_hashes.push(hash);
        seen_signatures.push(signature);
    }
    // The same parameters compiled in each space differ in their precomputed
    // luminance only; all authored controls stay identical.
    for space in WORKING_SPACES {
        let grade = grade_in(space, |p| {
            p.contrast = 120.0;
            p.basic_saturation = 0.0;
        });
        assert_eq!(grade.parameters(), base_grade.parameters());
        assert_eq!(
            grade.luminance_coefficients(),
            space.luminance_coefficients()
        );
    }
}

fn assert_bad_bag(effect: &EffectNode, expected: LumetriColorError, needle: &str, context: &str) {
    assert_eq!(
        lumetri_color_grade_from_node(effect, tt(0), WS),
        Err(expected),
        "{context}: direct grade reader"
    );
    let error = validate_prepared(effect).expect_err("malformed bag must fail prepared");
    invalid(&error, needle);
    let error = build(effect).expect_err("malformed bag must fail graph build");
    invalid(&error, needle);
}

#[test]
fn hash_payload_is_tag_204_plus_controls_and_luminance_and_covers_all_thirteen_controls() {
    let base = all_active_parameters();
    let base_grade = LumetriColorGrade::new(base, WS).expect("valid base grade");
    let base_node = node_from_params(&base);
    let base_op = EffectRenderOp::LumetriColor { grade: base_grade };
    let bytes = op_hash_bytes(&base_op);
    assert_eq!(
        bytes.len(),
        70,
        "tag + Bool + 14 f32 words + 3 luminance f32 words"
    );
    assert_eq!(bytes[0], 204);

    let mut expected = vec![204u8, u8::from(base.high_dynamic_range)];
    expected.extend(base.basic_hdr_white.to_bits().to_le_bytes());
    for channel in &base.white_balance[..3] {
        expected.extend(channel.to_bits().to_le_bytes());
    }
    for value in [
        base.temperature,
        base.tint,
        base.basic_saturation,
        base.exposure,
        base.contrast,
        base.highlights,
        base.shadows,
        base.whites,
        base.blacks,
        base.hdr_specular,
    ] {
        expected.extend(value.to_bits().to_le_bytes());
    }
    for coefficient in base_grade.luminance_coefficients() {
        expected.extend(coefficient.to_bits().to_le_bytes());
    }
    assert_eq!(bytes, expected, "exact schema-order payload with tag first");

    let grade_bytes = grade_hash_bytes(&base_grade);
    assert_eq!(
        grade_bytes.len(),
        69,
        "tag excluded from the grade state stream"
    );
    assert_eq!(
        &bytes[1..],
        grade_bytes.as_slice(),
        "op hash is tag + grade hash_state"
    );
    let base_signature = signature_in(&base_node, tt(0), WS);
    assert_eq!(
        lumetri_op(&build(&base_node).expect("base builds")),
        Some(base_grade)
    );

    // Every one of the thirteen controls changes the op hash, grade stream and
    // active compiled signature. The three Color RGB channels are independently
    // covered under the one white_balance control.
    let variants: [(&str, ControlMutation); 15] = [
        ("high_dynamic_range", |p| p.high_dynamic_range = false),
        ("basic_hdr_white", |p| p.basic_hdr_white = 350.0),
        ("white_balance.r", |p| p.white_balance[0] = 0.8),
        ("white_balance.g", |p| p.white_balance[1] = 0.75),
        ("white_balance.b", |p| p.white_balance[2] = 0.65),
        ("temperature", |p| p.temperature = 10.0),
        ("tint", |p| p.tint = 10.0),
        ("basic_saturation", |p| p.basic_saturation = 150.0),
        ("exposure", |p| p.exposure = 0.7),
        ("contrast", |p| p.contrast = 40.0),
        ("highlights", |p| p.highlights = 30.0),
        ("shadows", |p| p.shadows = 10.0),
        ("whites", |p| p.whites = 25.0),
        ("blacks", |p| p.blacks = 0.0),
        ("hdr_specular", |p| p.hdr_specular = 70.0),
    ];
    for (name, mutate) in variants {
        let mut variant = base;
        mutate(&mut variant);
        let grade = LumetriColorGrade::new(variant, WS).expect("valid variant grade");
        assert_ne!(
            grade_hash_bytes(&grade),
            grade_bytes,
            "{name} must change the grade hash stream"
        );
        assert_ne!(
            op_hash_bytes(&EffectRenderOp::LumetriColor { grade }),
            bytes,
            "{name} must change the op hash payload"
        );
        let node = node_from_params(&variant);
        assert_ne!(
            signature_in(&node, tt(0), WS),
            base_signature,
            "{name} must change the active compiled signature"
        );
        assert_eq!(
            lumetri_op(&build(&node).expect("variant builds")),
            Some(grade),
            "{name} must reach the emitted op"
        );
        assert_ne!(
            grade.semantic_fingerprint(),
            base_grade.semantic_fingerprint(),
            "{name} must change the fingerprint"
        );
    }
    // All 13 control IDs are covered by the sensitivity list above (the Color
    // row contributes r/g/b and one count; all eleven Floats and the Bool are
    // present as separate entries).
    assert_eq!(variants.len(), 15);
    let covered: BTreeSet<&str> =
        variants.iter().map(|(name, _)| name.split('.').next().unwrap()).collect();
    assert_eq!(
        covered,
        LUMETRI_COLOR_STAGE_A_PARAMETER_IDS.into_iter().collect::<BTreeSet<_>>()
    );

    // Stored Color alpha is validated (elsewhere) but excluded from the hash,
    // signature and pixels.
    let mut alpha_variant = base;
    alpha_variant.white_balance[3] = 0.25;
    let alpha_grade = LumetriColorGrade::new(alpha_variant, WS).expect("alpha variant grade");
    assert_eq!(
        grade_hash_bytes(&alpha_grade),
        grade_bytes,
        "white_balance alpha must not enter the hash"
    );
    assert_eq!(
        op_hash_bytes(&EffectRenderOp::LumetriColor { grade: alpha_grade }),
        bytes,
        "white_balance alpha must not enter the op payload"
    );
    assert_eq!(
        alpha_grade.semantic_fingerprint(),
        base_grade.semantic_fingerprint(),
        "white_balance alpha must not enter the fingerprint"
    );
    let alpha_node = node_from_params(&alpha_variant);
    assert_eq!(
        signature_in(&alpha_node, tt(0), WS),
        base_signature,
        "white_balance alpha must not change the compiled signature"
    );
    for pixel in [
        [0.6_f32, 0.3, 0.1, 1.0],
        [1.5, 0.2, 0.8, 0.5],
        [0.02, 0.9, 0.4, 0.0],
    ] {
        assert_eq!(
            alpha_grade.apply_pixel(pixel).map(f32::to_bits),
            base_grade.apply_pixel(pixel).map(f32::to_bits),
            "white_balance alpha must not reach pixels"
        );
    }

    // Working-space luminance coefficients enter both the grade hashes and the
    // compiled signature (same authored controls, different working space).
    for space in WORKING_SPACES.into_iter().skip(1) {
        let grade = LumetriColorGrade::new(base, space).expect("valid workspace grade");
        assert_ne!(
            grade_hash_bytes(&grade),
            grade_bytes,
            "luminance coefficients for {space:?} must change the grade hash"
        );
        assert_ne!(
            op_hash_bytes(&EffectRenderOp::LumetriColor { grade }),
            bytes,
            "luminance coefficients for {space:?} must change the op payload"
        );
        assert_ne!(
            signature_in(&base_node, tt(0), space),
            base_signature,
            "luminance coefficients for {space:?} must change the compiled signature"
        );
        assert_ne!(
            grade.semantic_fingerprint(),
            base_grade.semantic_fingerprint(),
            "luminance coefficients for {space:?} must change the fingerprint"
        );
    }

    // The optional SHA-256 fingerprint is stable and repeats deterministically.
    assert_eq!(
        base_grade.semantic_fingerprint(),
        base_grade.semantic_fingerprint()
    );
    assert_eq!(base_grade.semantic_fingerprint().len(), 32);
}

#[test]
fn negative_zero_is_canonicalized_before_validation_hashing_and_pixels() {
    // Make white balance the active row so the grade is non-identity; all
    // remaining zero-valued controls are tested for signed-zero canonicality.
    let positive = parameters_with(|p| {
        p.white_balance = [0.0, 0.0, 0.0, 0.0];
        p.basic_saturation = 0.0;
    });
    let mut negative = positive;
    negative.white_balance = [-0.0, -0.0, -0.0, -0.0];
    negative.temperature = -0.0;
    negative.tint = -0.0;
    negative.basic_saturation = -0.0;
    negative.exposure = -0.0;
    negative.contrast = -0.0;
    negative.highlights = -0.0;
    negative.shadows = -0.0;
    negative.whites = -0.0;
    negative.blacks = -0.0;
    negative.hdr_specular = -0.0;
    assert!(negative.temperature.is_sign_negative());
    assert!(negative.white_balance[0].is_sign_negative());
    assert!(!positive.temperature.is_sign_negative());

    let positive_grade = LumetriColorGrade::new(positive, WS).expect("positive zero grade");
    let negative_grade = LumetriColorGrade::new(negative, WS).expect("negative zero grade");
    assert_eq!(
        positive_grade, negative_grade,
        "negative zero must canonicalise to the same grade"
    );
    assert_eq!(
        grade_hash_bytes(&positive_grade),
        grade_hash_bytes(&negative_grade),
        "negative zero must hash identically"
    );
    assert_eq!(
        op_hash_bytes(&EffectRenderOp::LumetriColor { grade: positive_grade })[0],
        204
    );
    assert_eq!(
        positive_grade.semantic_fingerprint(),
        negative_grade.semantic_fingerprint()
    );
    for (canonical, source) in [
        (
            positive_grade.parameters().temperature.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().basic_saturation.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().exposure.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().white_balance[0].to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().white_balance[3].to_bits(),
            0.0_f32.to_bits(),
        ),
    ] {
        assert_eq!(canonical, source);
    }
    for pixel in [
        [0.6_f32, 0.3, 0.1, 1.0],
        [1.5, 0.2, 0.8, 0.5],
        [0.02, 0.9, 0.4, 0.0],
        [-0.3, 0.2, 0.5, 1.0],
    ] {
        assert_eq!(
            positive_grade.apply_pixel(pixel).map(f32::to_bits),
            negative_grade.apply_pixel(pixel).map(f32::to_bits),
            "signed zero must not change pixels"
        );
    }

    // Negative zero on default-valued controls canonicalises to the default
    // identity as well, without changing hash or pixels.
    let default_grade = LumetriColorGrade::default();
    let neg_default = grade_with(|p| {
        p.temperature = -0.0;
        p.tint = -0.0;
        p.exposure = -0.0;
        p.contrast = -0.0;
        p.highlights = -0.0;
        p.shadows = -0.0;
        p.whites = -0.0;
        p.blacks = -0.0;
        p.hdr_specular = -0.0;
    });
    assert_eq!(neg_default, default_grade);
    assert!(neg_default.is_identity());
    assert_eq!(
        grade_hash_bytes(&neg_default),
        grade_hash_bytes(&default_grade)
    );
    assert_eq!(
        neg_default.parameters().temperature.to_bits(),
        default_grade.parameters().temperature.to_bits()
    );
}

#[test]
fn animation_reaches_pixels_at_exact_times_and_invalid_keyframes_fail_closed() {
    let mut node = fresh_node(&[]);
    let start_wb = [
        LUMETRI_COLOR_DEFAULT_GRAY,
        LUMETRI_COLOR_DEFAULT_GRAY,
        LUMETRI_COLOR_DEFAULT_GRAY,
        1.0,
    ];
    let end_wb = [0.9_f32, 0.8, 0.8, 1.0];
    node.properties
        .set_keyframe(
            &path("white_balance"),
            Keyframe::linear(
                tt(0),
                color(start_wb[0], start_wb[1], start_wb[2], start_wb[3]),
            ),
        )
        .expect("white_balance start key");
    node.properties
        .set_keyframe(
            &path("white_balance"),
            Keyframe::linear(tt(10), color(end_wb[0], end_wb[1], end_wb[2], end_wb[3])),
        )
        .expect("white_balance end key");
    for (parameter, begin, end) in [
        ("temperature", 0.0_f32, 40.0),
        ("exposure", 0.0, 2.0),
        ("contrast", 0.0, 100.0),
        ("basic_saturation", 100.0, 50.0),
    ] {
        node.properties
            .set_keyframe(&path(parameter), Keyframe::linear(tt(0), float(begin)))
            .unwrap_or_else(|error| panic!("{parameter} start key: {error:?}"));
        node.properties
            .set_keyframe(&path(parameter), Keyframe::linear(tt(10), float(end)))
            .unwrap_or_else(|error| panic!("{parameter} end key: {error:?}"));
    }
    // The HDR switch is a static Bool: a keyframe is refused by the property
    // bag before it can reach any builder.
    assert!(
        node.properties
            .set_keyframe(
                &path("high_dynamic_range"),
                Keyframe::linear(tt(0), PropertyValue::Bool(true)),
            )
            .is_err(),
        "high_dynamic_range is non-animatable"
    );

    let at0 = node_grade_at(&node, tt(0));
    assert!(at0.is_identity(), "animated start is the default identity");
    assert_eq!(
        lumetri_op_count(&build_at(&node, tt(0)).expect("t0 builds")),
        0
    );
    let at10 = node_grade_at(&node, tt(10));
    assert!(!at10.is_identity());
    let p10 = at10.parameters();
    assert_eq!(p10.temperature, 40.0);
    assert_eq!(p10.exposure, 2.0);
    assert_eq!(p10.contrast, 100.0);
    assert_eq!(p10.basic_saturation, 50.0);
    assert!(!p10.high_dynamic_range);
    assert_eq!(p10.hdr_specular, 0.0);
    for (channel, (actual, expected)) in p10.white_balance.iter().zip(end_wb).enumerate() {
        assert!(
            (actual - expected).abs() <= 1.0e-6,
            "white_balance end channel {channel}: {:?}",
            p10.white_balance
        );
    }
    let mid = node_grade_at(&node, tt(5));
    assert_ne!(mid, at0);
    assert_ne!(mid, at10);
    assert_eq!(mid.parameters().exposure, 1.0);
    assert_eq!(mid.parameters().contrast, 50.0);
    assert_eq!(mid.parameters().basic_saturation, 75.0);
    assert_eq!(mid.parameters().temperature, 20.0);
    assert!(
        mid.parameters().white_balance[0] > LUMETRI_COLOR_DEFAULT_GRAY
            && mid.parameters().white_balance[0] < end_wb[0]
    );

    assert_eq!(
        signature_in(&node, tt(0), WS),
        signature(&fresh_node(&[])),
        "t0 identity compiles to the default signature"
    );
    assert_ne!(
        signature_in(&node, tt(0), WS),
        signature_in(&node, tt(5), WS)
    );
    assert_ne!(
        signature_in(&node, tt(5), WS),
        signature_in(&node, tt(10), WS)
    );
    assert_eq!(
        lumetri_op(&build_at(&node, tt(10)).expect("t10 builds")),
        Some(at10)
    );

    let width = 7usize;
    let height = 5usize;
    let pixels = mixed_frame(width, height);
    for (time, expected_grade, expect_op) in [
        (tt(0), at0, false),
        (tt(5), mid, true),
        (tt(10), at10, true),
    ] {
        let frame = run_frame(&node, &pixels, width as u32, height as u32, time);
        assert_pixels_match_oracle(
            expected_grade.parameters(),
            WS,
            &pixels,
            &frame,
            &format!("animated Lumetri Color at {time:?}"),
        );
        let graph = build_at(&node, time).expect("animated build");
        assert_eq!(lumetri_op_count(&graph), usize::from(expect_op));
        assert_eq!(lumetri_op(&graph), expect_op.then_some(expected_grade));
    }
    let frame0 = run_frame(&node, &pixels, width as u32, height as u32, tt(0));
    let frame10 = run_frame(&node, &pixels, width as u32, height as u32, tt(10));
    assert_ne!(frame0, frame10, "animated controls reach pixels");
}

#[test]
fn invalid_animated_frames_fail_closed_at_the_exact_time() {
    let mut node = fresh_node(&[]);
    for (time, value) in [(tt(0), 100.0_f32), (tt(10), 150.0)] {
        node.properties
            .set_keyframe(
                &path("basic_hdr_white"),
                Keyframe::linear(time, float(value)),
            )
            .expect("valid HDR white keyframe");
    }
    // The public keyframe writer already rejects out-of-range values, so build
    // the malformed persisted state directly: a type-compatible Number(2.0)
    // keyframe outside hard range. The exact-time reader must fail closed at
    // t=10 while t=0 still evaluates the authored 100.0, and the prepared
    // author-state gate must reject the bag with the parameter named.
    let mut serialized = serde_json::to_value(&node).expect("serialize animated node");
    let keyframes = serialized["properties"]["properties"][path("basic_hdr_white")]["channels"][0]
        ["keyframes"]
        .as_array_mut()
        .expect("basic_hdr_white keyframe array");
    keyframes
        .last_mut()
        .expect("basic_hdr_white end keyframe")
        .as_object_mut()
        .expect("keyframe object")
        .insert(
            "value".to_owned(),
            serde_json::json!({"kind": "number", "value": 2.0}),
        );
    let node: EffectNode =
        serde_json::from_value(serialized).expect("deserialize out-of-range animated node");

    assert!(lumetri_color_grade_from_node(&node, tt(0), WS).is_ok());
    assert_eq!(
        lumetri_color_grade_from_node(&node, tt(10), WS),
        Err(LumetriColorError::OutOfRange { parameter: "basic_hdr_white" })
    );
    for time in [tt(0), tt(10)] {
        let error = build_at(&node, time).expect_err("prepared gate must reject the bad keyframe");
        invalid(&error, "basic_hdr_white");
    }
    let error = validate_prepared(&node).expect_err("prepared schema gate rejects bad keyframe");
    invalid(&error, "basic_hdr_white");
}

#[test]
fn placement_namespacing_keeps_parameter_ids_evaluation_and_signature() {
    let params = all_active_parameters();
    let unplaced = node_from_params(&params);
    let mut placed = unplaced.clone();
    placed.instantiate_for_clip("基本校正".to_owned());
    assert!(
        placed.properties.iter().all(
            |(stored_path, _)| *stored_path != path("high_dynamic_range")
                && stored_path.contains("lumetri_color")
        ),
        "clip placement must namespace authoring paths"
    );
    for parameter in LUMETRI_COLOR_PARAMETER_IDS {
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
    let pixels = mixed_frame(7, 5);
    assert_eq!(
        run_frame(&placed, &pixels, 7, 5, tt(0)),
        run_frame(&unplaced, &pixels, 7, 5, tt(0)),
        "placement changes no pixels"
    );

    // Editing a placed node by stable parameter id is found and reaches the
    // grade/hash; there are no path-based aliases.
    let mut edited = placed.clone();
    edited
        .set_static_value_by_parameter(&id("exposure"), float(0.75))
        .expect("edit placed exposure");
    assert_eq!(node_grade(&edited).parameters().exposure, 0.75);
    assert_ne!(signature(&edited), signature(&placed));
    assert_eq!(
        lumetri_op(&build(&edited).expect("edited placed build")),
        Some(node_grade(&edited))
    );
}

#[test]
fn malformed_bags_fail_closed_at_grade_build_and_prepared_with_parameter_names() {
    let base_params = all_active_parameters();
    let base = node_from_params(&base_params);
    validate_prepared(&base).expect("base validates");
    assert!(lumetri_op(&build(&base).expect("base build")).is_some());

    // Missing keys name themselves in the direct reader, prepared schema gate
    // and graph build; nothing is defaulted or backfilled.
    for parameter in LUMETRI_COLOR_PARAMETER_IDS {
        let partial = remove(&base, parameter);
        assert_bad_bag(
            &partial,
            LumetriColorError::MissingParameter { parameter },
            parameter,
            &format!("missing {parameter}"),
        );
    }

    // Extra keys are rejected by the exact-bound gate and named as unexpected.
    let extra = with_named_key(&base, "bogus", float(0.0));
    let error = validate_prepared(&extra).expect_err("extra key must fail prepared");
    invalid(&error, "bogus");
    let error = build(&extra).expect_err("extra key must fail graph build");
    invalid(&error, "bogus");
    // The direct reader ignores an unrelated extra key (it reads only the 13
    // canonical ids); the bag gate is what rejects the structurally extra key.

    // Duplicate parameter identities fail the author-state gate and name the
    // duplicated parameter via the authored validation bridge.
    let duplicate = with_duplicate_identity(&base);
    let error = validate_prepared(&duplicate).expect_err("duplicate must fail prepared");
    invalid(&error, "basic_hdr_white");
    let error = build(&duplicate).expect_err("duplicate must fail graph build");
    invalid(&error, "basic_hdr_white");

    // Wrong value types fail closed with the failing parameter named.
    let float_parameters = [
        "basic_hdr_white",
        "temperature",
        "tint",
        "basic_saturation",
        "exposure",
        "contrast",
        "highlights",
        "shadows",
        "whites",
        "blacks",
        "hdr_specular",
    ];
    for parameter in float_parameters {
        let wrong = replace(&base, parameter, serde_json::json!({"Bool": true}));
        assert_bad_bag(
            &wrong,
            LumetriColorError::WrongType { parameter },
            parameter,
            &format!("wrong type {parameter}"),
        );
    }
    let bool_wrong = replace(
        &base,
        "high_dynamic_range",
        serde_json::json!({"Float": 1.0}),
    );
    assert_bad_bag(
        &bool_wrong,
        LumetriColorError::WrongType { parameter: "high_dynamic_range" },
        "high_dynamic_range",
        "wrong type high_dynamic_range",
    );
    let color_wrong = replace(&base, "white_balance", serde_json::json!({"Float": 0.5}));
    assert_bad_bag(
        &color_wrong,
        LumetriColorError::WrongType { parameter: "white_balance" },
        "white_balance",
        "wrong type white_balance",
    );

    // Non-finite numbers fail closed, naming the parameter, for every numeric
    // row and for each Color channel (including the ignored alpha).
    for parameter in float_parameters {
        for raw in [1.0e39_f64, -1.0e39_f64] {
            let nonfinite = replace(&base, parameter, serde_json::json!({"Float": raw}));
            assert_bad_bag(
                &nonfinite,
                LumetriColorError::NonFinite { parameter },
                parameter,
                &format!("non-finite {parameter}"),
            );
        }
    }
    for channel in ["r", "g", "b", "a"] {
        for raw in [1.0e39_f64, -1.0e39_f64] {
            let mut value =
                serde_json::json!({"Color": {"r": 0.9, "g": 0.85, "b": 0.75, "a": 1.0}});
            value["Color"][channel] = serde_json::json!(raw);
            let nonfinite = replace(&base, "white_balance", value);
            assert_bad_bag(
                &nonfinite,
                LumetriColorError::NonFinite { parameter: "white_balance" },
                "white_balance",
                &format!("non-finite white_balance {channel}"),
            );
        }
    }

    // Out-of-range finite numbers fail closed with the parameter named.
    let out_of_range: &[(&'static str, f64)] = &[
        ("basic_hdr_white", 99.9),
        ("basic_hdr_white", 1000.1),
        ("basic_hdr_white", 50.0),
        ("temperature", -300.1),
        ("temperature", 300.1),
        ("tint", -300.1),
        ("tint", 300.1),
        ("basic_saturation", -0.1),
        ("basic_saturation", 300.1),
        ("exposure", -7.01),
        ("exposure", 7.01),
        ("contrast", -150.1),
        ("contrast", 150.1),
        ("highlights", -150.1),
        ("highlights", 150.1),
        ("shadows", -150.1),
        ("shadows", 150.1),
        ("whites", -150.1),
        ("whites", 150.1),
        ("blacks", -150.1),
        ("blacks", 150.1),
        ("hdr_specular", -150.1),
        ("hdr_specular", 150.1),
    ];
    for &(parameter, raw) in out_of_range {
        let out_of_range = replace(&base, parameter, serde_json::json!({"Float": raw}));
        assert_bad_bag(
            &out_of_range,
            LumetriColorError::OutOfRange { parameter },
            parameter,
            &format!("out-of-range {parameter} {raw}"),
        );
    }
    for channel in ["r", "g", "b", "a"] {
        for raw in [-0.001_f64, 1.001] {
            let mut value =
                serde_json::json!({"Color": {"r": 0.9, "g": 0.85, "b": 0.75, "a": 1.0}});
            value["Color"][channel] = serde_json::json!(raw);
            let out_of_range = replace(&base, "white_balance", value);
            assert_bad_bag(
                &out_of_range,
                LumetriColorError::OutOfRange { parameter: "white_balance" },
                "white_balance",
                &format!("out-of-range white_balance {channel} {raw}"),
            );
        }
    }

    // Invalid values fail even when the affected control would be inert in the
    // identity: HDR specular while HDR is off, HDR white while HDR is off.
    for (node, parameter, reader_error) in [
        (
            replace(
                &fresh_node(&[]),
                "hdr_specular",
                serde_json::json!({"Float": 200.0}),
            ),
            "hdr_specular",
            LumetriColorError::OutOfRange { parameter: "hdr_specular" },
        ),
        (
            replace(
                &fresh_node(&[]),
                "basic_hdr_white",
                serde_json::json!({"Float": 50.0}),
            ),
            "basic_hdr_white",
            LumetriColorError::OutOfRange { parameter: "basic_hdr_white" },
        ),
        (
            replace(
                &fresh_node(&[]),
                "basic_hdr_white",
                serde_json::json!({"Float": 1.0e39}),
            ),
            "basic_hdr_white",
            LumetriColorError::NonFinite { parameter: "basic_hdr_white" },
        ),
    ] {
        assert_bad_bag(
            &node,
            reader_error,
            parameter,
            &format!("inert invalid {parameter}"),
        );
    }

    // Several bad values fail on the first schema-order parameter.
    // Mutate both static values in one JSON document: a second serialization
    // pass over an already-non-finite f32 would turn it into JSON null.
    let mut multi_bad_json = serde_json::to_value(&base).expect("serialize base");
    {
        let bag = multi_bad_json["properties"]["properties"]
            .as_object_mut()
            .expect("property object");
        bag.get_mut(&path("basic_hdr_white"))
            .expect("basic_hdr_white path")
            .as_object_mut()
            .expect("basic_hdr_white property")
            .insert("static_value".into(), serde_json::json!({"Float": 1.0e39}));
        bag.get_mut(&path("temperature"))
            .expect("temperature path")
            .as_object_mut()
            .expect("temperature property")
            .insert("static_value".into(), serde_json::json!({"Float": 999.0}));
    }
    let multi_bad: EffectNode =
        serde_json::from_value(multi_bad_json).expect("deserialize multi-bad node");
    assert_eq!(
        lumetri_color_grade_from_node(&multi_bad, tt(0), WS),
        Err(LumetriColorError::NonFinite { parameter: "basic_hdr_white" })
    );
    let error = build(&multi_bad).expect_err("multi-bad build");
    invalid(&error, "basic_hdr_white");

    // Wrong effect type is rejected before any property is read.
    let other = EffectNode::with_defaults(EffectType::BasicCorrection);
    assert_eq!(
        lumetri_color_grade_from_node(&other, tt(0), WS),
        Err(LumetriColorError::WrongEffectType)
    );
}

#[test]
fn requirements_name_gpu_refusal_and_u8_requires_float32_are_typed_and_cpu_only() {
    let params = all_active_parameters();
    let node = node_from_params(&params);
    let grade = node_grade(&node);
    let op = EffectRenderOp::LumetriColor { grade };
    assert_eq!(op.estimated_cost(), 12);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 2);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        2
    );
    assert!(crate::gpu_pipeline::spatial_pass_for(&op).is_none());

    assert_eq!(
        crate::execution::effect_render_op_name(&op),
        "lumetri_color"
    );
    assert_eq!(crate::gpu_plan::operation_name(&op), "lumetri_color");
    assert_eq!(
        crate::temporal_execution::render_op_name(&op),
        "lumetri_color"
    );

    // No GPU point kind exists: direct lowering reaches the typed unsupported
    // blocker with the op name, never a fused point op.
    let lowered = crate::gpu_plan::lower_point_op(EffectGraphNodeId(0), &op)
        .expect_err("Lumetri Color must not lower to a GPU point op");
    assert!(matches!(
        lowered,
        crate::EffectGpuPlanBlocker::UnsupportedOperation { op: "lumetri_color", .. }
    ));

    // The compiled active graph is CPU Float32 only: GPU admission and whole-
    // graph lowering fail, while the CPU Float32 path runs.
    let compiled = compile_clip_effect_graph(std::slice::from_ref(&node), &[], tt(0), WS)
        .expect("compile active Lumetri Color");
    assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
    match compiled
        .execution_envelope()
        .admit_single_frame_backend(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32,
        )
        .expect_err("Lumetri Color is CPU-only")
    {
        crate::EffectExecutionAdmissionError::ExecutionModeNotAdmitted { backend, .. } => {
            assert_eq!(backend, EffectProcessingBackend::Gpu);
        }
        other => panic!("unexpected GPU admission error: {other:?}"),
    }
    assert!(lower_effect_graph_to_gpu_plan(&compiled).is_err());
    assert!(
        apply_compiled_effect_graph(&[0u8; 4], 1, 1, &compiled, 0).is_err(),
        "the compiled U8 route refuses the CPU-only Float32 op"
    );

    // Raw RGBA8 op arm refuses explicitly with the op name and
    // `requires_float32`, without touching the buffer.
    let mut u8_buffer = vec![37u8; 4];
    let u8_error = crate::adjustment::apply_render_op(&mut u8_buffer, 1, 1, &op, 0)
        .expect_err("Lumetri Color must refuse RGBA8");
    match u8_error {
        crate::EffectExecutionError::InvalidRenderParameter { op, parameter } => {
            assert_eq!(op, "lumetri_color");
            assert_eq!(parameter, "requires_float32");
        }
        other => panic!("unexpected u8 error: {other:?}"),
    }
    assert_eq!(u8_buffer, vec![37u8; 4]);

    // Heterogeneous CPU scratch accounting charges the reserved two-frame
    // ceiling and recognises the new op as a supported CPU scalar node.
    let graph = build(&node).expect("active graph");
    let graph_node = graph
        .nodes
        .iter()
        .find(|graph_node| {
            matches!(
                &graph_node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::LumetriColor { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::LumetriColor { .. },
                        ..
                    }
            )
        })
        .expect("Lumetri Color graph node");
    assert_eq!(
        crate::heterogeneous_execution::cpu_node_scratch_frames(graph_node)
            .expect("scratch accounting"),
        2
    );
}

#[test]
fn cpu_graph_kernel_parity_honours_eligibility_overflow_checkpoints_and_full_frame_roi() {
    let params = all_active_parameters();
    let node = node_from_params(&params);
    let grade = node_grade(&node);
    let op = EffectRenderOp::LumetriColor { grade };
    let width = 7usize;
    let height = 5usize;
    let original = mixed_frame(width, height);

    // CPU graph route == frame helper == per-pixel grade.apply_pixel, bitwise.
    let graph_output = run_frame(&node, &original, width as u32, height as u32, tt(0));
    let mut reference = original.clone();
    assert!(lumetri_color_frame_f32(
        &mut reference,
        width,
        height,
        &grade
    ));
    assert_eq!(
        graph_output, reference,
        "graph CPU route equals the frame helper"
    );
    for (index, (source, actual)) in original.iter().zip(graph_output.iter()).enumerate() {
        assert_eq!(
            actual.map(f32::to_bits),
            grade.apply_pixel(*source).map(f32::to_bits),
            "pixel {index} equals grade.apply_pixel"
        );
        assert_eq!(
            actual[3].to_bits(),
            source[3].to_bits(),
            "alpha at pixel {index} preserved"
        );
    }
    // Determinism: a repeated render is bitwise identical.
    assert_eq!(
        run_frame(&node, &original, width as u32, height as u32, tt(0)),
        graph_output,
        "repeated render must be bitwise deterministic"
    );

    // Eligibility and intermediate non-finite fallback on a hand-built frame.
    let edge_pixels = vec![
        [0.8_f32, 0.2, 0.1, 0.0],
        [f32::NAN, 0.2, 0.3, 1.0],
        [0.2, f32::INFINITY, 0.3, 1.0],
        [0.2, 0.3, f32::NEG_INFINITY, 1.0],
        [0.8, 0.2, 0.1, f32::NAN],
        [0.8, 0.2, 0.1, -0.25],
        [0.8, 0.2, 0.1, 0.000_001],
        [3.0e38_f32, 2.0e38, 1.0e38, 1.0],
        [2.0, -0.1, 0.5, 1.0],
    ];
    // The public RGBA-f32 graph entry validates finite samples before running
    // the pipeline, so non-finite edge pixels are driven through the raw
    // production dispatch (the same op path) and compared with the per-pixel
    // oracle. Finite graph parity is covered above and below.
    let mut edge_output = edge_pixels.clone();
    let edge_supported = crate::adjustment::apply_render_op_f32_controlled(
        &mut edge_output,
        edge_pixels.len() as u32,
        1,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut || Ok::<(), &'static str>(()),
    )
    .expect("raw edge run");
    assert!(edge_supported);
    for (index, (source, actual)) in edge_pixels.iter().zip(edge_output.iter()).enumerate() {
        assert_eq!(
            actual.map(f32::to_bits),
            grade.apply_pixel(*source).map(f32::to_bits),
            "edge pixel {index} equals the pixel oracle"
        );
    }
    for index in 0..6 {
        for channel in 0..4 {
            assert_eq!(
                edge_output[index][channel].to_bits(),
                edge_pixels[index][channel].to_bits(),
                "ineligible/non-positive-coverage edge pixel {index} channel {channel} untouched"
            );
        }
    }
    // The all-active HDR grade overflows this finite RGB at Y*100 in HDR mode
    // and must publish the original pixel, not a half-processed value.
    for channel in 0..4 {
        assert_eq!(
            edge_output[7][channel].to_bits(),
            edge_pixels[7][channel].to_bits(),
            "finite overflow pixel {channel} falls back to the original bits"
        );
    }
    // A tiny positive alpha is eligible and processed; extended/negative finite
    // RGB is processed without clamping and the alpha is preserved.
    assert_eq!(edge_output[6][3].to_bits(), 0.000_001_f32.to_bits());
    assert_eq!(
        bits3([edge_output[6][0], edge_output[6][1], edge_output[6][2]]),
        bits3(grade.apply_rgb([0.8, 0.2, 0.1]))
    );
    assert_ne!(
        bits3([edge_output[8][0], edge_output[8][1], edge_output[8][2]]),
        bits3([2.0, -0.1, 0.5])
    );

    // Frame helper geometry failures return false without mutating the buffer.
    let mut untouched = vec![[0.3_f32, 0.2, 0.1, 1.0]; 5];
    let before = untouched.clone();
    assert!(!lumetri_color_frame_f32(&mut untouched, 0, 5, &grade));
    assert!(!lumetri_color_frame_f32(&mut untouched, 5, 0, &grade));
    assert!(!lumetri_color_frame_f32(&mut untouched, 3, 2, &grade));
    assert!(!lumetri_color_frame_f32(
        &mut untouched,
        usize::MAX,
        2,
        &grade
    ));
    assert_eq!(untouched, before, "failed frame calls must not write");

    // Controlled kernel extent handling.
    let mut small = vec![[0.1_f32, 0.2, 0.3, 1.0]; 5];
    let mut infallible = || Ok::<(), &'static str>(());
    assert_eq!(
        apply_lumetri_color_rgba_f32_controlled(&mut small, 3, 2, &grade, &mut infallible),
        Err(LumetriColorExecutionError::FrameTooSmall { expected: 6, actual: 5 })
    );
    assert_eq!(
        apply_lumetri_color_rgba_f32_controlled(&mut small, usize::MAX, 2, &grade, &mut infallible),
        Err(LumetriColorExecutionError::ExtentOverflow)
    );
    assert!(
        apply_lumetri_color_rgba_f32_controlled(&mut small, 0, 2, &grade, &mut infallible).is_ok()
    );

    // Cancellation checkpoint propagation through the direct helper: entry,
    // chunk 1, chunk 2 (cancel) for 5000 pixels.
    let large = vec![[0.8_f32, 0.2, 0.1, 1.0]; 5_000];
    let mut cancelled = large.clone();
    let mut calls = 0usize;
    let result =
        apply_lumetri_color_rgba_f32_controlled(&mut cancelled, 100, 50, &grade, &mut || {
            calls += 1;
            if calls >= 3 {
                Err("cancel")
            } else {
                Ok(())
            }
        });
    assert_eq!(
        result,
        Err(LumetriColorExecutionError::Checkpoint("cancel"))
    );
    assert_eq!(
        calls, 3,
        "entry + one processed 4096 chunk + cancelled second chunk"
    );
    // A non-cancelled run equals the frame helper and polls four checkpoints.
    let mut controlled = large.clone();
    let mut calls = 0usize;
    apply_lumetri_color_rgba_f32_controlled(&mut controlled, 100, 50, &grade, &mut || {
        calls += 1;
        Ok::<(), &'static str>(())
    })
    .expect("non-cancelled controlled run");
    assert_eq!(calls, 4, "entry + two 4096 chunks + final checkpoint");
    let mut helper = large.clone();
    assert!(lumetri_color_frame_f32(&mut helper, 100, 50, &grade));
    assert_eq!(
        controlled, helper,
        "controlled op equals the frame helper bitwise"
    );

    // Production dispatch route: cancellation is mapped to the caller error,
    // the non-cancelled route equals the helper, and a partial ROI returns
    // Ok(false) without touching the buffer (FullFrame contract).
    let mut dispatched = large.clone();
    let mut dispatched_calls = 0usize;
    let result = crate::adjustment::apply_render_op_f32_controlled(
        &mut dispatched,
        100,
        50,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut || {
            dispatched_calls += 1;
            if dispatched_calls >= 3 {
                Err("dispatch cancel")
            } else {
                Ok(())
            }
        },
    );
    assert!(result.is_err(), "third dispatch checkpoint cancels chunk 2");
    assert_eq!(dispatched_calls, 3);
    let mut dispatched_ok = large.clone();
    let mut dispatched_calls = 0usize;
    let supported = crate::adjustment::apply_render_op_f32_controlled(
        &mut dispatched_ok,
        100,
        50,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut || {
            dispatched_calls += 1;
            Ok::<(), &'static str>(())
        },
    )
    .expect("non-cancelled dispatch run");
    assert!(supported);
    assert_eq!(dispatched_calls, 4);
    assert_eq!(
        dispatched_ok, helper,
        "dispatch route equals the helper bitwise"
    );

    // Raw dispatch over an edge frame equals the per-pixel oracle, including
    // ineligible and overflow pixels.
    let mut raw_edge = edge_pixels.clone();
    let raw_supported = crate::adjustment::apply_render_op_f32_controlled(
        &mut raw_edge,
        edge_pixels.len() as u32,
        1,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut || Ok::<(), &'static str>(()),
    )
    .expect("raw edge run");
    assert!(raw_supported);
    // Compare bit patterns: the eligible NaN/Infinity rows cannot be compared
    // with `f32` equality (NaN != NaN), while their raw bits must be unchanged.
    assert_eq!(
        raw_edge.iter().map(|pixel| pixel.map(f32::to_bits)).collect::<Vec<_>>(),
        edge_output.iter().map(|pixel| pixel.map(f32::to_bits)).collect::<Vec<_>>(),
        "raw dispatch matches the graph route on edge pixels"
    );

    // Partial ROI: FullFrame operations fail closed without mutating pixels.
    let mut partial = vec![[0.25_f32, 0.5, 0.75, 1.0]; 4];
    let partial_before = partial.clone();
    let region = crate::adjustment::EffectRasterRegion::new(2, 2, 0, 0, 1, 1);
    let partial_result = crate::adjustment::apply_render_op_f32_region_controlled(
        &mut partial,
        region,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut || Ok::<(), &'static str>(()),
    );
    assert!(partial_result.is_ok());
    assert!(
        !partial_result.expect("partial call result"),
        "partial ROI is refused"
    );
    assert_eq!(
        partial, partial_before,
        "refused partial ROI leaves the buffer untouched"
    );
}

#[test]
fn existing_color_effects_keep_their_own_bags_ops_and_tags() {
    // The new effect has its own namespace; no Stage A parameter id is shared
    // with any existing color effect.
    for parameter in LUMETRI_COLOR_STAGE_A_PARAMETER_IDS {
        assert_eq!(
            id(parameter).as_str(),
            format!("mondrian.effect.builtin.lumetri_color.{parameter}")
        );
    }
    for other in [
        EffectType::BasicCorrection,
        EffectType::ColorWheel,
        EffectType::WhiteBalance,
        EffectType::GamutCompression,
        EffectType::HighlightRecovery,
        EffectType::ColorCompressor,
        EffectType::GamutMapping,
        EffectType::Vignette,
    ] {
        let definition = effect_definition(&other).expect("sibling definition");
        assert_ne!(definition.key(), "builtin.lumetri_color");
        let sibling = EffectNode::with_defaults(other.clone());
        for parameter in LUMETRI_COLOR_STAGE_A_PARAMETER_IDS {
            assert!(
                sibling
                    .properties
                    .iter()
                    .all(|(_, property)| property.descriptor.parameter_id() != &id(parameter)),
                "{other:?} must not share the Lumetri Color parameter id {parameter}"
            );
            if let Some(row) = sibling.properties.property(&other.property_path(parameter)) {
                // Bare workbook key names such as `exposure`, `temperature` and
                // `contrast` legitimately exist in sibling effects, but their
                // definition-stable ids and message ids remain namespaced and
                // distinct from COL-01's.
                assert_ne!(row.descriptor.parameter_id(), &id(parameter));
                assert_ne!(
                    row.descriptor.schema.message_id,
                    format!("mondrian.effect.builtin.lumetri_color.{parameter}.label")
                );
            }
        }
        assert!(
            sibling.properties.iter().all(|(_, property)| {
                property
                    .descriptor
                    .parameter_id()
                    .as_str()
                    .starts_with(&format!("mondrian.effect.{}.", other.key()))
            }),
            "{other:?} keeps its own definition-stable parameter ids"
        );
    }
    // Neighbouring hash tags remain frozen (COL-09 203, COL-23 199).
    let three_way = EffectRenderOp::ThreeWayColor { grade: ThreeWayColorGrade::default() };
    assert_eq!(hash_tag(&three_way), 203);
    assert_eq!(shape_tag(&three_way), 203);
    let compressor =
        EffectRenderOp::ColorCompressor { grade: crate::ColorCompressorGrade::default() };
    assert_eq!(hash_tag(&compressor), 199);
    assert_eq!(shape_tag(&compressor), 199);

    // Fresh siblings never emit a LumetriColor op.
    for other in [EffectType::ColorWheel, EffectType::ColorCompressor] {
        let sibling = EffectNode::with_defaults(other.clone());
        let graph = build_effect_render_graph(std::slice::from_ref(&sibling), tt(0), WS)
            .expect("sibling builds");
        assert_eq!(
            graph
                .nodes
                .iter()
                .filter(|graph_node| matches!(
                    &graph_node.kind,
                    EffectGraphNodeKind::UnaryEffect {
                        op: EffectRenderOp::LumetriColor { .. },
                        ..
                    } | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::LumetriColor { .. },
                        ..
                    }
                ))
                .count(),
            0,
            "sibling {other:?} must not emit a Lumetri Color op"
        );
    }
}

// COL01_STAGE_A_TESTS_APPEND_HERE
