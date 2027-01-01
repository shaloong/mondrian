//! COL-01 Integrated Color Stage A+B+C integration tests.
//!
//! Covers the fresh 63-key schema and workbook order, the new `builtin.integrated_color`
//! registry identity, hash/shape tag 204, cost 12, the reserved scratch ceiling,
//! Float32 FullFrame admission, authored animation/placement, fail-closed
//! validation, the six groups, rejection of incomplete 20- and 28-key
//! layouts, every Stage B/C control and graph-vs-kernel parity.
//! Kernel-level unit oracles live in `integrated_color.rs`; the oracle below is an
//! independent f64 transcription of the disclosed Mondrian clean-room contract in
//! `.work/archive/designs/col01-design.md` §4, not an Adobe/Resolve parity
//! reference.

use std::collections::BTreeSet;
use std::hash::Hasher;

mod wheels;

use mondrian_core::{
    automation::{Keyframe, ParameterUnit, PropertyDescriptor, PropertyValue, PropertyValueType},
    Color, ColorFrameAlpha, ImageSampling, TimelineTime, WorkingColorSpace,
};

use crate::{
    apply_compiled_effect_graph, apply_compiled_effect_graph_rgba_f32,
    apply_integrated_color_rgba_f32_controlled, build_effect_render_graph,
    compile_clip_effect_graph, compiled_effect_graph_supports_rgba_f32, effect_definition,
    effect_library_types, instantiate_effect_node,
    integrated_color::integrated_color_grade_from_node, integrated_color_frame_f32,
    lower_effect_graph_to_gpu_plan, EffectColorDomain, EffectDeterminism, EffectExecutionModes,
    EffectFloatFrameView, EffectFrameExtent, EffectGraphBuildError, EffectGraphNodeId,
    EffectGraphNodeKind, EffectGraphTopology, EffectNode, EffectNodeExt, EffectProcessingBackend,
    EffectRenderGraph, EffectRenderOp, EffectResourceLifetime, EffectRoiPropagation,
    EffectTemporalInputExtent, EffectType, EffectValueFormat, EffectWorkingPrecision,
    IntegratedColorError, IntegratedColorExecutionError, IntegratedColorGrade, IntegratedColorLook,
    IntegratedColorParameters, ThreeWayColorGrade, INTEGRATED_COLOR_DEFAULT_GRAY,
    INTEGRATED_COLOR_DEFAULT_VIGNETTE_FEATHER, INTEGRATED_COLOR_DEFAULT_VIGNETTE_MIDPOINT,
    INTEGRATED_COLOR_ESTIMATED_COST, INTEGRATED_COLOR_GROUP_BASIC, INTEGRATED_COLOR_GROUP_CREATIVE,
    INTEGRATED_COLOR_GROUP_HSL, INTEGRATED_COLOR_GROUP_VIGNETTE, INTEGRATED_COLOR_LOOK_KEYS,
    INTEGRATED_COLOR_LOOK_PROFILES, INTEGRATED_COLOR_MAX_HSL_BLUR,
    INTEGRATED_COLOR_MAX_HSL_DENOISE, INTEGRATED_COLOR_MAX_SCRATCH_FRAMES,
    INTEGRATED_COLOR_MAX_VIGNETTE_AMOUNT, INTEGRATED_COLOR_MAX_VIGNETTE_FEATHER,
    INTEGRATED_COLOR_MAX_VIGNETTE_MIDPOINT, INTEGRATED_COLOR_MAX_VIGNETTE_ROUNDNESS,
    INTEGRATED_COLOR_MIN_HSL_BLUR, INTEGRATED_COLOR_MIN_HSL_DENOISE,
    INTEGRATED_COLOR_MIN_VIGNETTE_AMOUNT, INTEGRATED_COLOR_MIN_VIGNETTE_FEATHER,
    INTEGRATED_COLOR_MIN_VIGNETTE_MIDPOINT, INTEGRATED_COLOR_MIN_VIGNETTE_ROUNDNESS,
    INTEGRATED_COLOR_PARAMETER_IDS, INTEGRATED_COLOR_STAGE_A_PARAMETER_IDS,
    INTEGRATED_COLOR_STAGE_B_PARAMETER_IDS, INTEGRATED_COLOR_STAGE_C_PARAMETER_IDS,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;
const WORKING_SPACES: [WorkingColorSpace; 4] = [
    WorkingColorSpace::LinearRec709,
    WorkingColorSpace::LinearRec2020,
    WorkingColorSpace::LinearP3D65,
    WorkingColorSpace::AcesCg,
];

type ControlMutation = fn(&mut IntegratedColorParameters);

fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).expect("valid test time")
}

fn path(parameter: &str) -> String {
    EffectType::IntegratedColor.property_path(parameter)
}

fn id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::IntegratedColor
        .parameter_id(parameter)
        .expect("Integrated Color parameter id")
}

fn float(value: f32) -> PropertyValue {
    PropertyValue::Float(value)
}

fn color(r: f32, g: f32, b: f32, a: f32) -> PropertyValue {
    PropertyValue::Color(Color { r, g, b, a })
}

fn fresh_node(params: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::IntegratedColor);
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

/// Keeps exactly the listed canonical parameters, preserving their stored
/// descriptors and values. Used to build Stage A prefix and partial bags.
fn retain_parameters(effect: &EffectNode, keep: &[&str]) -> EffectNode {
    let mut node = effect.clone();
    for parameter in INTEGRATED_COLOR_PARAMETER_IDS {
        if !keep.contains(&parameter) {
            assert!(
                node.properties.remove_property(&path(parameter)).is_some(),
                "retain helper: missing {parameter}"
            );
        }
    }
    node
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

fn with_canonical_key(effect: &EffectNode, key: &str, value: PropertyValue) -> EffectNode {
    let mut node = effect.clone();
    let descriptor = PropertyDescriptor::new(path(key), key, value).with_parameter_id(id(key));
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

fn integrated_op(graph: &EffectRenderGraph) -> Option<IntegratedColorGrade> {
    graph.nodes.iter().find_map(|node| match &node.kind {
        EffectGraphNodeKind::UnaryEffect {
            op: EffectRenderOp::IntegratedColor { grade }, ..
        }
        | EffectGraphNodeKind::DomainEffect {
            op: EffectRenderOp::IntegratedColor { grade }, ..
        } => Some(*grade),
        _ => None,
    })
}

fn integrated_op_count(graph: &EffectRenderGraph) -> usize {
    graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                &node.kind,
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::IntegratedColor { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::IntegratedColor { .. },
                        ..
                    }
            )
        })
        .count()
}

fn node_grade(effect: &EffectNode) -> IntegratedColorGrade {
    integrated_color_grade_from_node(effect, tt(0), WS)
        .expect("Integrated Color grade at t=0")
        .base
}

fn node_grade_at(effect: &EffectNode, time: TimelineTime) -> IntegratedColorGrade {
    integrated_color_grade_from_node(effect, time, WS)
        .expect("Integrated Color grade at time")
        .base
}

fn node_grade_in(effect: &EffectNode, space: WorkingColorSpace) -> IntegratedColorGrade {
    integrated_color_grade_from_node(effect, tt(0), space)
        .expect("Integrated Color grade in space")
        .base
}

fn grade_with(mutate: impl FnOnce(&mut IntegratedColorParameters)) -> IntegratedColorGrade {
    IntegratedColorGrade::new(parameters_with(mutate), WS).expect("valid test grade")
}

fn parameters_with(
    mutate: impl FnOnce(&mut IntegratedColorParameters),
) -> IntegratedColorParameters {
    let mut parameters = IntegratedColorParameters::default();
    mutate(&mut parameters);
    parameters
}

fn grade_in(
    space: WorkingColorSpace,
    mutate: impl FnOnce(&mut IntegratedColorParameters),
) -> IntegratedColorGrade {
    IntegratedColorGrade::new(parameters_with(mutate), space).expect("valid test grade")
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

fn grade_hash_bytes(grade: &IntegratedColorGrade) -> Vec<u8> {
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
    let definition = effect_definition(&EffectType::IntegratedColor).expect("definition");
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
    let fresh = EffectNode::with_defaults(EffectType::IntegratedColor);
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

fn ref_identity(p: &IntegratedColorParameters) -> bool {
    let g0 = f64::from(INTEGRATED_COLOR_DEFAULT_GRAY);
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
    p: &IntegratedColorParameters,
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
    let g0 = f64::from(INTEGRATED_COLOR_DEFAULT_GRAY);
    let wb_default = p.white_balance[0] == INTEGRATED_COLOR_DEFAULT_GRAY
        && p.white_balance[1] == INTEGRATED_COLOR_DEFAULT_GRAY
        && p.white_balance[2] == INTEGRATED_COLOR_DEFAULT_GRAY;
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

// ---------------------------------------------------------------------------
// Independent f64 transcription of the Stage B creative contract
// ---------------------------------------------------------------------------

fn ref_f32_bounded(value: f64) -> bool {
    value.is_finite() && value.abs() <= f64::from(f32::MAX)
}

fn ref_bounded(rgb: [f64; 3]) -> Option<[f64; 3]> {
    rgb.iter().all(|value| ref_f32_bounded(*value)).then_some(rgb)
}

fn ref_profile(look: IntegratedColorLook) -> [f64; 8] {
    // exposure, temperature, tint, contrast, vibrance, saturation, faded_film,
    // tint_balance -- transcribed from the design table, independent of the
    // production constant table.
    match look {
        IntegratedColorLook::None => [0.0, 0.0, 0.0, 0.0, 0.0, 100.0, 0.0, 0.0],
        IntegratedColorLook::WarmFilm => [0.10, 30.0, 6.0, 15.0, 8.0, 106.0, 10.0, 6.0],
        IntegratedColorLook::CoolFilm => [0.05, -30.0, -4.0, 10.0, 0.0, 96.0, 8.0, -6.0],
        IntegratedColorLook::FadedMatte => [-0.05, 8.0, 0.0, -22.0, -8.0, 84.0, 45.0, 0.0],
        IntegratedColorLook::HighContrast => [0.0, 0.0, 0.0, 45.0, 6.0, 108.0, 0.0, 0.0],
        IntegratedColorLook::BleachBypass => [0.05, -4.0, 0.0, 32.0, -5.0, 38.0, 6.0, 0.0],
        IntegratedColorLook::Monochrome => [0.0, 0.0, 0.0, 15.0, 0.0, 0.0, 10.0, 0.0],
        IntegratedColorLook::TealOrange => [0.0, 10.0, -6.0, 12.0, 12.0, 108.0, 6.0, -5.0],
    }
}

fn ref_faded_film(rgb: [f64; 3], fade: f64, luminance: [f64; 3]) -> Option<[f64; 3]> {
    if fade == 0.0 {
        return Some(rgb);
    }
    let f = fade / 150.0;
    let a = 0.40 * f;
    let b = 0.12 * f;
    let lift = ref_bounded([
        rgb[0] * (1.0 - a) + b,
        rgb[1] * (1.0 - a) + b,
        rgb[2] * (1.0 - a) + b,
    ])?;
    let y = lift[0] * luminance[0] + lift[1] * luminance[1] + lift[2] * luminance[2];
    if !ref_f32_bounded(y) {
        return None;
    }
    let scale = 1.0 - 0.25 * f;
    ref_bounded([
        y + (lift[0] - y) * scale,
        y + (lift[1] - y) * scale,
        y + (lift[2] - y) * scale,
    ])
}

fn ref_vibrance_saturation(
    rgb: [f64; 3],
    vibrance: f64,
    saturation: f64,
    luminance: [f64; 3],
) -> Option<[f64; 3]> {
    if vibrance == 0.0 && saturation == 100.0 {
        return Some(rgb);
    }
    let maximum = rgb[0].max(rgb[1]).max(rgb[2]);
    let minimum = rgb[0].min(rgb[1]).min(rgb[2]);
    let hsv = ((maximum - minimum) / maximum.max(1.0e-6)).clamp(0.0, 1.0);
    let muted = 1.0 - hsv;
    let mult = (1.0 + (vibrance / 100.0) * muted * muted) * (saturation / 100.0);
    if !ref_f32_bounded(mult) {
        return None;
    }
    let y = rgb[0] * luminance[0] + rgb[1] * luminance[1] + rgb[2] * luminance[2];
    if !ref_f32_bounded(y) {
        return None;
    }
    ref_bounded([
        y + (rgb[0] - y) * mult,
        y + (rgb[1] - y) * mult,
        y + (rgb[2] - y) * mult,
    ])
}

fn ref_tint_balance(rgb: [f64; 3], tint: f64) -> Option<[f64; 3]> {
    if tint == 0.0 {
        return Some(rgb);
    }
    let u = tint / 150.0;
    ref_bounded([
        rgb[0] * 2.0_f64.powf(0.25 * u),
        rgb[1] * 2.0_f64.powf(-0.5 * u),
        rgb[2] * 2.0_f64.powf(0.25 * u),
    ])
}

fn ref_look_graded(
    rgb: [f64; 3],
    look: IntegratedColorLook,
    luminance: [f64; 3],
) -> Option<[f64; 3]> {
    let [exposure, temperature, tint, contrast, vibrance, saturation, faded, balance] =
        ref_profile(look);
    let mut x = rgb;
    if temperature != 0.0 || tint != 0.0 {
        let u = temperature / 300.0;
        let v = tint / 300.0;
        x = ref_bounded([
            x[0] * 2.0_f64.powf(0.5 * u + 0.25 * v),
            x[1] * 2.0_f64.powf(-0.5 * v),
            x[2] * 2.0_f64.powf(-0.5 * u + 0.25 * v),
        ])?;
    }
    if exposure != 0.0 {
        let scale = 2.0_f64.powf(exposure);
        x = ref_bounded([x[0] * scale, x[1] * scale, x[2] * scale])?;
    }
    if contrast != 0.0 {
        let y = x[0] * luminance[0] + x[1] * luminance[1] + x[2] * luminance[2];
        if !ref_f32_bounded(y) {
            return None;
        }
        if y > 0.0 {
            let t = y / (y + 0.18);
            let delta = (contrast / 150.0) * (2.0 * t - 1.0);
            let gain = 2.0_f64.powf(delta);
            x = ref_bounded([x[0] * gain, x[1] * gain, x[2] * gain])?;
        }
    }
    x = ref_faded_film(x, faded, luminance)?;
    x = ref_vibrance_saturation(x, vibrance, saturation, luminance)?;
    ref_tint_balance(x, balance)
}

fn ref_full_identity(p: &IntegratedColorParameters) -> bool {
    ref_identity(p)
        && (p.look == IntegratedColorLook::None || p.look_intensity == 0.0)
        && p.faded_film == 0.0
        && p.creative_sharpen == 0.0
        && p.vibrance == 0.0
        && p.creative_saturation == 100.0
        && p.tint_balance == 0.0
        && !p.hsl_show_mask
        && p.hsl_correction_temperature == 0.0
        && p.hsl_correction_tint == 0.0
        && p.hsl_correction_contrast == 0.0
        && p.hsl_correction_sharpen == 0.0
        && p.hsl_correction_saturation == 100.0
        && p.vignette_amount == 0.0
}

/// Stage A plus Look mix plus faded film: the pre-sharpen intermediate.
fn ref_before_sharpen(
    p: &IntegratedColorParameters,
    space: WorkingColorSpace,
    rgb: [f32; 3],
) -> Option<[f64; 3]> {
    if !rgb.iter().all(|channel| channel.is_finite()) {
        return Some(rgb.map(f64::from));
    }
    let luminance = space.luminance_coefficients().map(f64::from);
    let mut x = rgb.map(f64::from);
    let g0 = f64::from(INTEGRATED_COLOR_DEFAULT_GRAY);
    let wb_default = p.white_balance[0] == INTEGRATED_COLOR_DEFAULT_GRAY
        && p.white_balance[1] == INTEGRATED_COLOR_DEFAULT_GRAY
        && p.white_balance[2] == INTEGRATED_COLOR_DEFAULT_GRAY;
    if !wb_default {
        for (channel, value) in x.iter_mut().enumerate() {
            let sample = f64::from(p.white_balance[channel]).max(1.0 / 255.0);
            let gain = (g0 / sample).clamp(0.25, 4.0);
            *value *= gain;
        }
        x = ref_bounded(x)?;
    }
    if p.temperature != 0.0 || p.tint != 0.0 {
        let u = f64::from(p.temperature) / 300.0;
        let v = f64::from(p.tint) / 300.0;
        x = ref_bounded([
            x[0] * 2.0_f64.powf(0.5 * u + 0.25 * v),
            x[1] * 2.0_f64.powf(-0.5 * v),
            x[2] * 2.0_f64.powf(-0.5 * u + 0.25 * v),
        ])?;
    }
    if p.exposure != 0.0 {
        let scale = 2.0_f64.powf(f64::from(p.exposure));
        x = ref_bounded([x[0] * scale, x[1] * scale, x[2] * scale])?;
    }
    let tone_active = p.contrast != 0.0
        || p.highlights != 0.0
        || p.shadows != 0.0
        || p.whites != 0.0
        || p.blacks != 0.0
        || (p.high_dynamic_range && p.hdr_specular != 0.0);
    if tone_active {
        let y = x[0] * luminance[0] + x[1] * luminance[1] + x[2] * luminance[2];
        if !ref_f32_bounded(y) {
            return None;
        }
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
            if !ref_f32_bounded(gain) {
                return None;
            }
            x = ref_bounded([x[0] * gain, x[1] * gain, x[2] * gain])?;
        }
    }
    if p.basic_saturation != 100.0 {
        let y = x[0] * luminance[0] + x[1] * luminance[1] + x[2] * luminance[2];
        if !ref_f32_bounded(y) {
            return None;
        }
        let scale = f64::from(p.basic_saturation) / 100.0;
        x = ref_bounded([
            y + (x[0] - y) * scale,
            y + (x[1] - y) * scale,
            y + (x[2] - y) * scale,
        ])?;
    }
    if p.look != IntegratedColorLook::None && p.look_intensity != 0.0 {
        let graded = ref_look_graded(x, p.look, luminance)?;
        let k = f64::from(p.look_intensity) / 100.0;
        x = ref_bounded([
            x[0] + k * (graded[0] - x[0]),
            x[1] + k * (graded[1] - x[1]),
            x[2] + k * (graded[2] - x[2]),
        ])?;
    }
    ref_faded_film(x, f64::from(p.faded_film), luminance)
}

fn ref_after_sharpen(
    p: &IntegratedColorParameters,
    space: WorkingColorSpace,
    pre: [f64; 3],
    mean: [f64; 3],
) -> Option<[f64; 3]> {
    let luminance = space.luminance_coefficients().map(f64::from);
    let mut x = pre;
    if p.creative_sharpen != 0.0 {
        let k = f64::from(p.creative_sharpen) / 100.0;
        x = ref_bounded([
            pre[0] + k * (pre[0] - mean[0]),
            pre[1] + k * (pre[1] - mean[1]),
            pre[2] + k * (pre[2] - mean[2]),
        ])?;
    }
    x = ref_vibrance_saturation(
        x,
        f64::from(p.vibrance),
        f64::from(p.creative_saturation),
        luminance,
    )?;
    ref_tint_balance(x, f64::from(p.tint_balance))
}

// ---------------------------------------------------------------------------
// Independent f64 transcription of the Stage C HSL Secondary / Vignette contract
// ---------------------------------------------------------------------------

fn ref_hsl(rgb: [f64; 3]) -> (f64, f64, f64) {
    let c = [
        rgb[0].clamp(0.0, 1.0),
        rgb[1].clamp(0.0, 1.0),
        rgb[2].clamp(0.0, 1.0),
    ];
    let high = c[0].max(c[1]).max(c[2]);
    let low = c[0].min(c[1]).min(c[2]);
    let chroma = high - low;
    let lightness = 0.5 * (high + low);
    if chroma <= 0.0 {
        return (0.0, 0.0, lightness);
    }
    let sextant = if high == c[0] {
        (c[1] - c[2]) / chroma
    } else if high == c[1] {
        (c[2] - c[0]) / chroma + 2.0
    } else {
        (c[0] - c[1]) / chroma + 4.0
    };
    let hue = (sextant / 6.0).rem_euclid(1.0);
    let range = 1.0 - (2.0 * lightness - 1.0).abs();
    let saturation = if range > 0.0 { chroma / range } else { 0.0 };
    (hue, saturation, lightness)
}

fn ref_hue_distance(a: f64, b: f64) -> f64 {
    let difference = (a - b).rem_euclid(1.0);
    if difference > 0.5 {
        1.0 - difference
    } else {
        difference
    }
}

fn ref_anchor_active(color: [f32; 4]) -> bool {
    color[0].max(color[1]).max(color[2]) > 0.0
}

fn ref_key(sample: [f64; 3], anchor: [f32; 4]) -> f64 {
    let (h_p, s_p, l_p) = ref_hsl(sample);
    let (h_c, s_c, l_c) = ref_hsl([
        f64::from(anchor[0]),
        f64::from(anchor[1]),
        f64::from(anchor[2]),
    ]);
    if s_c <= 1.0e-4 {
        return 1.0 - ref_smoothstep(0.12, 0.30, (l_p - l_c).abs());
    }
    if s_p <= 1.0e-4 {
        return 0.0;
    }
    let hue_key = 1.0 - ref_smoothstep(0.04, 0.10, ref_hue_distance(h_p, h_c));
    let saturation_key = 1.0 - ref_smoothstep(0.12, 0.30, (s_p - s_c).abs());
    let lightness_key = 1.0 - ref_smoothstep(0.12, 0.30, (l_p - l_c).abs());
    hue_key * saturation_key * lightness_key
}

fn ref_key_mask(p: &IntegratedColorParameters, rgb: [f64; 3]) -> f64 {
    let set_active = ref_anchor_active(p.hsl_set_color);
    let add_active = ref_anchor_active(p.hsl_add_color);
    let remove_active = ref_anchor_active(p.hsl_remove_color);
    let mut base = 0.0_f64;
    let mut has_base = false;
    if set_active {
        base = ref_key(rgb, p.hsl_set_color);
        has_base = true;
    }
    if add_active {
        base = base.max(ref_key(rgb, p.hsl_add_color));
        has_base = true;
    }
    if remove_active {
        let remove = ref_key(rgb, p.hsl_remove_color);
        return if has_base {
            base * (1.0 - remove)
        } else {
            1.0 - remove
        };
    }
    if has_base {
        base
    } else {
        1.0
    }
}

fn ref_correction_active(p: &IntegratedColorParameters) -> bool {
    p.hsl_correction_temperature != 0.0
        || p.hsl_correction_tint != 0.0
        || p.hsl_correction_contrast != 0.0
        || p.hsl_correction_sharpen != 0.0
        || p.hsl_correction_saturation != 100.0
}

fn ref_blur_radius(hsl_blur: f64) -> usize {
    ((hsl_blur / 20.0).ceil() as i64).clamp(1, 50) as usize
}

fn ref_local_pre(
    p: &IntegratedColorParameters,
    space: WorkingColorSpace,
    rgb: [f64; 3],
) -> Option<[f64; 3]> {
    let luminance = space.luminance_coefficients().map(f64::from);
    let mut q = rgb;
    if p.hsl_correction_temperature != 0.0 || p.hsl_correction_tint != 0.0 {
        let u = f64::from(p.hsl_correction_temperature) / 300.0;
        let v = f64::from(p.hsl_correction_tint) / 300.0;
        q = ref_bounded([
            q[0] * 2.0_f64.powf(0.5 * u + 0.25 * v),
            q[1] * 2.0_f64.powf(-0.5 * v),
            q[2] * 2.0_f64.powf(-0.5 * u + 0.25 * v),
        ])?;
    }
    if p.hsl_correction_contrast != 0.0 {
        let y = q[0] * luminance[0] + q[1] * luminance[1] + q[2] * luminance[2];
        if !ref_f32_bounded(y) {
            return None;
        }
        if y > 0.0 {
            let t = y / (y + 0.18);
            let delta = (f64::from(p.hsl_correction_contrast) / 150.0) * (2.0 * t - 1.0);
            let gain = 2.0_f64.powf(delta);
            if !ref_f32_bounded(gain) {
                return None;
            }
            q = ref_bounded([q[0] * gain, q[1] * gain, q[2] * gain])?;
        }
    }
    Some(q)
}

fn ref_local_after(
    p: &IntegratedColorParameters,
    space: WorkingColorSpace,
    q: [f64; 3],
    mean: [f64; 3],
) -> Option<[f64; 3]> {
    let luminance = space.luminance_coefficients().map(f64::from);
    let mut c = q;
    if p.hsl_correction_sharpen != 0.0 {
        let k = f64::from(p.hsl_correction_sharpen) / 100.0;
        c = ref_bounded([
            q[0] + k * (q[0] - mean[0]),
            q[1] + k * (q[1] - mean[1]),
            q[2] + k * (q[2] - mean[2]),
        ])?;
    }
    if p.hsl_correction_saturation != 100.0 {
        let y = c[0] * luminance[0] + c[1] * luminance[1] + c[2] * luminance[2];
        if !ref_f32_bounded(y) {
            return None;
        }
        let scale = f64::from(p.hsl_correction_saturation) / 100.0;
        c = ref_bounded([
            y + (c[0] - y) * scale,
            y + (c[1] - y) * scale,
            y + (c[2] - y) * scale,
        ])?;
    }
    Some(c)
}

fn ref_vignette(
    p: &IntegratedColorParameters,
    rgb: [f64; 3],
    column: usize,
    row: usize,
    width: usize,
    height: usize,
) -> Option<[f64; 3]> {
    if p.vignette_amount == 0.0 {
        return Some(rgb);
    }
    let u = ((column as f64 + 0.5) / width as f64) * 2.0 - 1.0;
    let v = ((row as f64 + 0.5) / height as f64) * 2.0 - 1.0;
    let radial = (u * u + v * v).sqrt() / 2.0_f64.sqrt();
    let rectangular = u.abs().max(v.abs());
    let q = f64::from(p.vignette_roundness) / 100.0;
    let distance = 0.5 * ((1.0 - q) * rectangular + (1.0 + q) * radial);
    let r0 = f64::from(p.vignette_midpoint) / 100.0;
    let half = 0.5 * (f64::from(p.vignette_feather) / 100.0);
    let feather = f64::from(p.vignette_feather);
    let weight = if feather == 0.0 {
        if distance >= r0 {
            1.0
        } else {
            0.0
        }
    } else {
        ref_smoothstep(r0 - half, r0 + half, distance)
    };
    let multiplier = (1.0 - weight) + weight * 2.0_f64.powf(0.5 * f64::from(p.vignette_amount));
    if !ref_f32_bounded(multiplier) {
        return None;
    }
    ref_bounded([
        rgb[0] * multiplier,
        rgb[1] * multiplier,
        rgb[2] * multiplier,
    ])
}

/// Full independent Stage A+B+C oracle for a 2D frame: eligibility, point
/// pipeline, in-bounds eligible 3x3 sharpen windows, HSL mask median/box
/// refinement, local correction with its own 3x3 eligible mean, coordinate
/// vignette and non-finite fallbacks. Every intermediate stage that the kernel
/// checks for f32 finiteness is checked against the f32 range here as well.
fn ref_frame_oracle(
    p: &IntegratedColorParameters,
    space: WorkingColorSpace,
    input: &[[f32; 4]],
    width: usize,
    height: usize,
) -> Vec<[f64; 4]> {
    assert_eq!(input.len(), width * height, "oracle frame extent");
    let original: Vec<[f64; 4]> = input.iter().map(|pixel| pixel.map(f64::from)).collect();
    if ref_full_identity(p) {
        return original;
    }
    let eligible: Vec<bool> = input
        .iter()
        .map(|pixel| pixel.iter().all(|channel| channel.is_finite()) && pixel[3] > 0.0)
        .collect();
    let index_of = |row: usize, column: usize| row * width + column;

    // Stage A plus Look plus faded film. An eligible pixel whose earlier
    // intermediate is non-finite contributes its original RGB (the bit-exact
    // fallback it would publish).
    let mut before_contrib: Vec<[f64; 3]> = vec![[0.0; 3]; input.len()];
    let mut before_ok: Vec<bool> = vec![false; input.len()];
    for (index, pixel) in input.iter().enumerate() {
        if !eligible[index] {
            continue;
        }
        let x0 = [
            f64::from(pixel[0]),
            f64::from(pixel[1]),
            f64::from(pixel[2]),
        ];
        match ref_before_sharpen(p, space, [pixel[0], pixel[1], pixel[2]]) {
            Some(pre) if pre.iter().all(|value| ref_f32_bounded(*value)) => {
                before_contrib[index] = pre;
                before_ok[index] = true;
            }
            _ => before_contrib[index] = x0,
        }
    }

    // Stage B result `pre` for every eligible pixel. `pre[index] = None` means
    // the pixel failed closed in Stage A/B and keeps its original bits; its
    // effective RGB for the Stage C spatial passes is the original RGB.
    let mut pre: Vec<Option<[f64; 3]>> = vec![None; input.len()];
    let mut effective_pre: Vec<[f64; 3]> = vec![[0.0; 3]; input.len()];
    for row in 0..height {
        for column in 0..width {
            let index = index_of(row, column);
            if !eligible[index] {
                continue;
            }
            let x0 = [
                f64::from(input[index][0]),
                f64::from(input[index][1]),
                f64::from(input[index][2]),
            ];
            let mean = if p.creative_sharpen != 0.0 {
                let first_row = row.saturating_sub(1);
                let last_row = (row + 1).min(height.saturating_sub(1));
                let first_column = column.saturating_sub(1);
                let last_column = (column + 1).min(width.saturating_sub(1));
                let mut sum = [0.0_f64; 3];
                let mut count = 0usize;
                for neighbour_row in first_row..=last_row {
                    for neighbour_column in first_column..=last_column {
                        let neighbour_index = index_of(neighbour_row, neighbour_column);
                        if !eligible[neighbour_index] {
                            continue;
                        }
                        let contribution = before_contrib[neighbour_index];
                        sum[0] += contribution[0];
                        sum[1] += contribution[1];
                        sum[2] += contribution[2];
                        count += 1;
                    }
                }
                if count == 0 {
                    effective_pre[index] = x0;
                    continue;
                }
                [
                    sum[0] / count as f64,
                    sum[1] / count as f64,
                    sum[2] / count as f64,
                ]
            } else {
                before_contrib[index]
            };
            let result = if before_ok[index] {
                ref_after_sharpen(p, space, before_contrib[index], mean)
                    .filter(|rgb| rgb.iter().all(|value| ref_f32_bounded(*value)))
            } else {
                None
            };
            match result {
                Some(value) => {
                    pre[index] = Some(value);
                    effective_pre[index] = value;
                }
                None => effective_pre[index] = x0,
            }
        }
    }

    // Stage C mask: raw key mask -> median denoise -> separable box blur ->
    // invert. Only active when Show Mask or a non-neutral correction needs it.
    let mask_needed = p.hsl_show_mask || ref_correction_active(p);
    let mut effective_mask = vec![1.0_f64; input.len()];
    if mask_needed {
        let mut raw = vec![0.0_f64; input.len()];
        for index in 0..input.len() {
            if eligible[index] {
                raw[index] = ref_key_mask(p, effective_pre[index]);
            }
        }
        let denoised = if p.hsl_denoise != 0.0 {
            let denoise = f64::from(p.hsl_denoise);
            let mut out = vec![0.0_f64; input.len()];
            for row in 0..height {
                for column in 0..width {
                    let index = index_of(row, column);
                    if !eligible[index] {
                        continue;
                    }
                    let first_row = row.saturating_sub(1);
                    let last_row = (row + 1).min(height.saturating_sub(1));
                    let first_column = column.saturating_sub(1);
                    let last_column = (column + 1).min(width.saturating_sub(1));
                    let mut values = Vec::with_capacity(9);
                    for neighbour_row in first_row..=last_row {
                        for neighbour_column in first_column..=last_column {
                            let neighbour_index = index_of(neighbour_row, neighbour_column);
                            if eligible[neighbour_index] {
                                values.push(raw[neighbour_index]);
                            }
                        }
                    }
                    if values.is_empty() {
                        out[index] = raw[index];
                        continue;
                    }
                    values.sort_unstable_by(|left, right| left.total_cmp(right));
                    let length = values.len();
                    let median = if length % 2 == 1 {
                        values[length / 2]
                    } else {
                        0.5 * (values[length / 2 - 1] + values[length / 2])
                    };
                    out[index] = raw[index] + (denoise / 100.0) * (median - raw[index]);
                }
            }
            out
        } else {
            raw
        };
        let blurred = if p.hsl_blur > 0.0 {
            let radius = ref_blur_radius(f64::from(p.hsl_blur));
            let mut horizontal = vec![0.0_f64; input.len()];
            for row in 0..height {
                for column in 0..width {
                    let index = index_of(row, column);
                    if !eligible[index] {
                        continue;
                    }
                    let first_column = column.saturating_sub(radius);
                    let last_column = (column + radius).min(width - 1);
                    let mut sum = 0.0_f64;
                    let mut count = 0usize;
                    for neighbour_column in first_column..=last_column {
                        let neighbour_index = index_of(row, neighbour_column);
                        if !eligible[neighbour_index] {
                            continue;
                        }
                        sum += denoised[neighbour_index];
                        count += 1;
                    }
                    horizontal[index] = if count == 0 {
                        denoised[index]
                    } else {
                        sum / count as f64
                    };
                }
            }
            let mut out = vec![0.0_f64; input.len()];
            for row in 0..height {
                for column in 0..width {
                    let index = index_of(row, column);
                    if !eligible[index] {
                        continue;
                    }
                    let first_row = row.saturating_sub(radius);
                    let last_row = (row + radius).min(height - 1);
                    let mut sum = 0.0_f64;
                    let mut count = 0usize;
                    for neighbour_row in first_row..=last_row {
                        let neighbour_index = index_of(neighbour_row, column);
                        if !eligible[neighbour_index] {
                            continue;
                        }
                        sum += horizontal[neighbour_index];
                        count += 1;
                    }
                    out[index] = if count == 0 {
                        denoised[index]
                    } else {
                        (sum / count as f64).clamp(0.0, 1.0)
                    };
                }
            }
            out
        } else {
            denoised.into_iter().map(|value| value.clamp(0.0, 1.0)).collect()
        };
        for index in 0..input.len() {
            if eligible[index] {
                effective_mask[index] = if p.hsl_invert_mask {
                    1.0 - blurred[index]
                } else {
                    blurred[index]
                };
            } else {
                effective_mask[index] = 0.0;
            }
        }
    }

    let correction_active = ref_correction_active(p);
    let mut output = original.clone();
    for row in 0..height {
        for column in 0..width {
            let index = index_of(row, column);
            let Some(pre_rgb) = pre[index] else {
                // Ineligible or Stage A/B failed closed: original bits.
                continue;
            };
            let mask = effective_mask[index];
            if p.hsl_show_mask {
                output[index] = [mask, mask, mask, original[index][3]];
                continue;
            }
            let mut x = pre_rgb;
            if correction_active && mask != 0.0 {
                let q0 = match ref_local_pre(p, space, pre_rgb)
                    .filter(|q| q.iter().all(|value| ref_f32_bounded(*value)))
                {
                    Some(q) => q,
                    None => continue,
                };
                let corrected = if p.hsl_correction_sharpen != 0.0 {
                    let first_row = row.saturating_sub(1);
                    let last_row = (row + 1).min(height.saturating_sub(1));
                    let first_column = column.saturating_sub(1);
                    let last_column = (column + 1).min(width.saturating_sub(1));
                    let mut sum = [0.0_f64; 3];
                    let mut count = 0usize;
                    for neighbour_row in first_row..=last_row {
                        for neighbour_column in first_column..=last_column {
                            let neighbour_index = index_of(neighbour_row, neighbour_column);
                            if !eligible[neighbour_index] {
                                continue;
                            }
                            let neighbour_effective = if pre[neighbour_index].is_some() {
                                effective_pre[neighbour_index]
                            } else {
                                [
                                    f64::from(input[neighbour_index][0]),
                                    f64::from(input[neighbour_index][1]),
                                    f64::from(input[neighbour_index][2]),
                                ]
                            };
                            let neighbour_fallback = [
                                f64::from(input[neighbour_index][0]),
                                f64::from(input[neighbour_index][1]),
                                f64::from(input[neighbour_index][2]),
                            ];
                            let neighbour_q = if pre[neighbour_index].is_some() {
                                match ref_local_pre(p, space, neighbour_effective)
                                    .filter(|q| q.iter().all(|value| ref_f32_bounded(*value)))
                                {
                                    Some(q) => q,
                                    None => neighbour_fallback,
                                }
                            } else {
                                neighbour_fallback
                            };
                            sum[0] += neighbour_q[0];
                            sum[1] += neighbour_q[1];
                            sum[2] += neighbour_q[2];
                            count += 1;
                        }
                    }
                    if count == 0 {
                        None
                    } else {
                        let mean = [
                            sum[0] / count as f64,
                            sum[1] / count as f64,
                            sum[2] / count as f64,
                        ];
                        ref_local_after(p, space, q0, mean)
                            .filter(|c| c.iter().all(|value| ref_f32_bounded(*value)))
                    }
                } else {
                    ref_local_after(p, space, q0, q0)
                        .filter(|c| c.iter().all(|value| ref_f32_bounded(*value)))
                };
                let Some(corrected) = corrected else {
                    continue;
                };
                if mask == 1.0 {
                    x = corrected;
                } else {
                    let mixed = [
                        pre_rgb[0] + mask * (corrected[0] - pre_rgb[0]),
                        pre_rgb[1] + mask * (corrected[1] - pre_rgb[1]),
                        pre_rgb[2] + mask * (corrected[2] - pre_rgb[2]),
                    ];
                    if !mixed.iter().all(|value| ref_f32_bounded(*value)) {
                        continue;
                    }
                    x = mixed;
                }
            }
            let Some(vignetted) = ref_vignette(p, x, column, row, width, height) else {
                continue;
            };
            if !vignetted.iter().all(|value| ref_f32_bounded(*value)) {
                continue;
            }
            output[index] = [vignetted[0], vignetted[1], vignetted[2], original[index][3]];
        }
    }
    output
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
    p: &IntegratedColorParameters,
    space: WorkingColorSpace,
    input: &[[f32; 4]],
    output: &[[f32; 4]],
    context: &str,
) {
    assert_frame_matches_oracle(p, space, input, input.len(), 1, output, context);
}

fn assert_frame_matches_oracle(
    p: &IntegratedColorParameters,
    space: WorkingColorSpace,
    input: &[[f32; 4]],
    width: usize,
    height: usize,
    output: &[[f32; 4]],
    context: &str,
) {
    assert_eq!(input.len(), output.len(), "{context}: pixel count");
    let expected = ref_frame_oracle(p, space, input, width, height);
    for (index, ((source, actual), expected)) in
        input.iter().zip(output.iter()).zip(expected.iter()).enumerate()
    {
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
fn fresh_schema_has_exactly_the_integrated_color_controls_in_order() {
    let fresh = EffectNode::with_defaults(EffectType::IntegratedColor);
    let ordered = default_grouped_rows();
    let labels = [
        ("basic_enabled", "启用基本校正"),
        ("input_lut", "输入 LUT"),
        ("input_lut_space", "输入 LUT 处理空间"),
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
        ("auto_balance", "自动色阶"),
        ("auto_balance_strength", "自动色阶强度"),
        ("face_detection", "人脸优先测光"),
        ("face_model", "人脸检测模型"),
        ("creative_enabled", "启用创意调色"),
        ("look", "Look"),
        ("look_intensity", "创意·强度"),
        ("faded_film", "淡化胶片"),
        ("creative_sharpen", "调整·锐化"),
        ("vibrance", "自然饱和度"),
        ("creative_saturation", "调整·饱和度"),
        ("tint_balance", "色调平衡"),
        ("curves_enabled", "启用曲线"),
        ("hue_vs_saturation", "色相对饱和度"),
        ("hue_vs_hue", "色相对色相"),
        ("hue_vs_luma", "色相对亮度"),
        ("luma_vs_saturation", "亮度对饱和度"),
        ("saturation_vs_saturation", "饱和度对饱和度"),
        ("wheels_enabled", "启用 HDR 色轮"),
        ("wheels_hdr_white", "色轮·HDR 白色"),
        ("hdr_range", "白场以上过渡范围"),
        ("shadow_wheel", "阴影色轮"),
        ("shadow_exposure", "阴影曝光"),
        ("midtone_wheel", "中间调色轮"),
        ("midtone_exposure", "中间调曝光"),
        ("highlight_wheel", "高光色轮"),
        ("highlight_exposure", "高光曝光"),
        ("specular_wheel", "镜面高光色轮"),
        ("specular_exposure", "镜面高光曝光"),
        ("hsl_enabled", "启用 HSL 辅助"),
        ("hsl_set_color", "设置颜色"),
        ("hsl_add_color", "添加颜色"),
        ("hsl_remove_color", "移除颜色"),
        ("hsl_show_mask", "显示蒙版"),
        ("hsl_invert_mask", "反转蒙版"),
        ("hsl_denoise", "蒙版降噪"),
        ("hsl_blur", "蒙版模糊"),
        ("hsl_correction_temperature", "更正·色温"),
        ("hsl_correction_tint", "更正·色调"),
        ("hsl_correction_contrast", "更正·对比度"),
        ("hsl_correction_sharpen", "更正·锐化"),
        ("hsl_correction_saturation", "更正·饱和度"),
        ("vignette_enabled", "启用晕影"),
        ("vignette_amount", "数量"),
        ("vignette_midpoint", "中点"),
        ("vignette_roundness", "圆度"),
        ("vignette_feather", "羽化"),
    ];
    let expected_group = |index: usize| {
        if index < 20 {
            INTEGRATED_COLOR_GROUP_BASIC
        } else if index < 28 {
            INTEGRATED_COLOR_GROUP_CREATIVE
        } else if index < 34 {
            "曲线"
        } else if index < 45 {
            "HDR 色轮"
        } else if index < 58 {
            INTEGRATED_COLOR_GROUP_HSL
        } else {
            INTEGRATED_COLOR_GROUP_VIGNETTE
        }
    };
    assert_eq!(
        ordered,
        labels
            .iter()
            .enumerate()
            .map(|(index, (parameter, label))| {
                (
                    parameter.to_string(),
                    label.to_string(),
                    expected_group(index).to_string(),
                )
            })
            .collect::<Vec<_>>(),
        "exactly 63 rows including 11 HDR wheel controls"
    );
    assert_eq!(ordered.len(), 63);
    assert_eq!(fresh.properties.iter().count(), 63);
    assert_eq!(
        instantiate_effect_node(EffectType::IntegratedColor)
            .expect("instantiate")
            .properties
            .iter()
            .count(),
        63
    );
    assert_eq!(
        labels.iter().map(|(parameter, _)| *parameter).collect::<Vec<_>>(),
        INTEGRATED_COLOR_PARAMETER_IDS.to_vec(),
        "fresh/schema order matches the exported parameter id list"
    );
    assert_eq!(
        &INTEGRATED_COLOR_PARAMETER_IDS[3..16],
        &INTEGRATED_COLOR_STAGE_A_PARAMETER_IDS[..],
        "the thirteen Stage A keys follow the input transform"
    );
    assert_eq!(
        &INTEGRATED_COLOR_PARAMETER_IDS[21..28],
        &INTEGRATED_COLOR_STAGE_B_PARAMETER_IDS[..],
        "the next seven keys are the frozen Stage B Creative prefix"
    );
    assert_eq!(
        [
            &INTEGRATED_COLOR_PARAMETER_IDS[46..58],
            &INTEGRATED_COLOR_PARAMETER_IDS[59..]
        ]
        .concat()
        .as_slice(),
        &INTEGRATED_COLOR_STAGE_C_PARAMETER_IDS[..],
        "the final sixteen keys are the Stage C HSL Secondary + Vignette controls"
    );

    // A new effect key with its own namespace/category and no legacy alias.
    assert_eq!(
        EffectType::IntegratedColor.key(),
        "builtin.integrated_color"
    );
    assert_eq!(
        EffectType::from_key("builtin.integrated_color"),
        EffectType::IntegratedColor
    );
    assert_eq!(EffectType::IntegratedColor.display_name(), "综合调色");
    assert_eq!(
        EffectType::IntegratedColor.property_namespace(),
        "integrated_color"
    );
    assert_eq!(
        EffectType::IntegratedColor.category_path(),
        ["颜色", "调色"]
    );
    assert_ne!(
        EffectType::from_key("builtin.integrated"),
        EffectType::IntegratedColor,
        "no short alias is registered"
    );

    let float_rows: [(&str, f32, f64, f64, f64, ParameterUnit); 35] = [
        (
            "wheels_hdr_white",
            100.,
            100.,
            1000.,
            1.,
            ParameterUnit::Nits,
        ),
        ("hdr_range", 100., 100., 10000., 1., ParameterUnit::Nits),
        ("shadow_exposure", 0., -4., 4., 0.01, ParameterUnit::Stops),
        ("midtone_exposure", 0., -4., 4., 0.01, ParameterUnit::Stops),
        (
            "highlight_exposure",
            0.,
            -4.,
            4.,
            0.01,
            ParameterUnit::Stops,
        ),
        ("specular_exposure", 0., -4., 4., 0.01, ParameterUnit::Stops),
        (
            "auto_balance_strength",
            50.0,
            0.0,
            100.0,
            0.1,
            ParameterUnit::Percent,
        ),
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
        (
            "look_intensity",
            100.0,
            0.0,
            200.0,
            0.1,
            ParameterUnit::Percent,
        ),
        ("faded_film", 0.0, 0.0, 150.0, 0.1, ParameterUnit::Unitless),
        (
            "creative_sharpen",
            0.0,
            -100.0,
            100.0,
            0.1,
            ParameterUnit::Unitless,
        ),
        ("vibrance", 0.0, -100.0, 100.0, 0.1, ParameterUnit::Unitless),
        (
            "creative_saturation",
            100.0,
            0.0,
            300.0,
            0.1,
            ParameterUnit::Percent,
        ),
        (
            "tint_balance",
            0.0,
            -150.0,
            150.0,
            0.1,
            ParameterUnit::Unitless,
        ),
        ("hsl_denoise", 0.0, 0.0, 100.0, 0.1, ParameterUnit::Unitless),
        ("hsl_blur", 0.0, 0.0, 1000.0, 0.1, ParameterUnit::Unitless),
        (
            "hsl_correction_temperature",
            0.0,
            -300.0,
            300.0,
            0.1,
            ParameterUnit::Unitless,
        ),
        (
            "hsl_correction_tint",
            0.0,
            -300.0,
            300.0,
            0.1,
            ParameterUnit::Unitless,
        ),
        (
            "hsl_correction_contrast",
            0.0,
            -150.0,
            150.0,
            0.1,
            ParameterUnit::Unitless,
        ),
        (
            "hsl_correction_sharpen",
            0.0,
            -100.0,
            100.0,
            0.1,
            ParameterUnit::Unitless,
        ),
        (
            "hsl_correction_saturation",
            100.0,
            0.0,
            300.0,
            0.1,
            ParameterUnit::Percent,
        ),
        (
            "vignette_amount",
            0.0,
            -5.0,
            5.0,
            0.01,
            ParameterUnit::Unitless,
        ),
        (
            "vignette_midpoint",
            50.0,
            0.0,
            100.0,
            0.1,
            ParameterUnit::Unitless,
        ),
        (
            "vignette_roundness",
            0.0,
            -100.0,
            100.0,
            0.1,
            ParameterUnit::Unitless,
        ),
        (
            "vignette_feather",
            50.0,
            0.0,
            100.0,
            0.1,
            ParameterUnit::Unitless,
        ),
    ];
    assert_eq!(
        float_rows.len(),
        35,
        "35 animatable floating-point controls"
    );
    for (parameter, default, minimum, maximum, step, unit) in float_rows {
        let row = fresh
            .properties
            .property(&path(parameter))
            .unwrap_or_else(|| panic!("fresh property {parameter}"));
        let descriptor = &row.descriptor;
        let schema = &descriptor.schema;
        let label = labels.iter().find(|(key, _)| *key == parameter).unwrap().1;
        let index = labels.iter().position(|(key, _)| *key == parameter).unwrap();
        let group = expected_group(index);
        assert_eq!(descriptor.display_name, label);
        assert_eq!(
            descriptor.ui_metadata.group_name.as_deref(),
            Some(group),
            "{parameter} group"
        );
        assert_eq!(
            schema.parameter_id.as_str(),
            format!("mondrian.effect.builtin.integrated_color.{parameter}"),
            "{parameter} definition-stable identity"
        );
        assert_eq!(
            schema.message_id,
            format!("mondrian.effect.builtin.integrated_color.{parameter}.label"),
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

    // Static HDR and mask toggles.
    for (parameter, label, group, default) in [
        ("face_detection", "人脸优先测光", "基本校正", false),
        ("wheels_enabled", "启用 HDR 色轮", "HDR 色轮", true),
        ("high_dynamic_range", "高动态范围", "基本校正", false),
        ("hsl_show_mask", "显示蒙版", "HSL 辅助", false),
        ("hsl_invert_mask", "反转蒙版", "HSL 辅助", false),
    ] {
        let row = fresh
            .properties
            .property(&path(parameter))
            .unwrap_or_else(|| panic!("fresh Bool row {parameter}"));
        assert_eq!(row.descriptor.display_name, label);
        assert_eq!(
            row.descriptor.ui_metadata.group_name.as_deref(),
            Some(group)
        );
        assert_eq!(row.descriptor.schema.value_type, PropertyValueType::Bool);
        assert_eq!(
            row.descriptor.schema.default_value,
            PropertyValue::Bool(default)
        );
        assert!(
            !row.descriptor.schema.is_animatable,
            "{parameter} is a static Bool"
        );
        assert_eq!(row.descriptor.schema.unit, ParameterUnit::Unitless);
        assert!(row.descriptor.schema.numeric.is_none());
        assert!(row.descriptor.schema.enum_options.is_empty());
    }

    let detector = &fresh.properties.property(&path("face_model")).unwrap().descriptor.schema;
    assert_eq!(detector.value_type, PropertyValueType::Enum);
    assert!(!detector.is_animatable);
    assert_eq!(
        detector.default_value,
        PropertyValue::Enum("yunet_2023".into())
    );
    let [option] = detector.enum_options.as_slice() else {
        panic!("expected one bundled face model");
    };
    assert_eq!(option.key, "yunet_2023");
    assert_eq!(option.display_name, "YuNet 2023");

    // Eight animatable Color rows including the four independent wheels.
    for (parameter, label, group, default) in [
        (
            "shadow_wheel",
            "阴影色轮",
            "HDR 色轮",
            color(1., 1., 1., 1.),
        ),
        (
            "midtone_wheel",
            "中间调色轮",
            "HDR 色轮",
            color(1., 1., 1., 1.),
        ),
        (
            "highlight_wheel",
            "高光色轮",
            "HDR 色轮",
            color(1., 1., 1., 1.),
        ),
        (
            "specular_wheel",
            "镜面高光色轮",
            "HDR 色轮",
            color(1., 1., 1., 1.),
        ),
        (
            "white_balance",
            "白平衡",
            "基本校正",
            color(
                INTEGRATED_COLOR_DEFAULT_GRAY,
                INTEGRATED_COLOR_DEFAULT_GRAY,
                INTEGRATED_COLOR_DEFAULT_GRAY,
                1.0,
            ),
        ),
        (
            "hsl_set_color",
            "设置颜色",
            "HSL 辅助",
            color(0.0, 0.0, 0.0, 1.0),
        ),
        (
            "hsl_add_color",
            "添加颜色",
            "HSL 辅助",
            color(0.0, 0.0, 0.0, 1.0),
        ),
        (
            "hsl_remove_color",
            "移除颜色",
            "HSL 辅助",
            color(0.0, 0.0, 0.0, 1.0),
        ),
    ] {
        let row = fresh
            .properties
            .property(&path(parameter))
            .unwrap_or_else(|| panic!("fresh Color row {parameter}"));
        assert_eq!(row.descriptor.display_name, label);
        assert_eq!(
            row.descriptor.ui_metadata.group_name.as_deref(),
            Some(group)
        );
        assert_eq!(
            row.descriptor.schema.parameter_id.as_str(),
            id(parameter).as_str()
        );
        assert_eq!(
            row.descriptor.schema.message_id,
            format!("mondrian.effect.builtin.integrated_color.{parameter}.label")
        );
        assert_eq!(row.descriptor.schema.value_type, PropertyValueType::Color);
        assert_eq!(row.descriptor.schema.default_value, default);
        assert!(
            row.descriptor.schema.is_animatable,
            "{parameter} Color rows are animatable"
        );
        assert_eq!(row.descriptor.schema.unit, ParameterUnit::Unitless);
        assert!(row.descriptor.schema.numeric.is_none());
        assert!(row.descriptor.schema.enum_options.is_empty());
    }

    let look_row = fresh.properties.property(&path("look")).expect("Look menu row");
    assert_eq!(look_row.descriptor.display_name, "Look");
    assert_eq!(
        look_row.descriptor.ui_metadata.group_name.as_deref(),
        Some("创意")
    );
    assert_eq!(
        look_row.descriptor.schema.parameter_id.as_str(),
        id("look").as_str()
    );
    assert_eq!(
        look_row.descriptor.schema.message_id,
        "mondrian.effect.builtin.integrated_color.look.label"
    );
    assert_eq!(
        look_row.descriptor.schema.value_type,
        PropertyValueType::Enum
    );
    assert_eq!(
        look_row.descriptor.schema.default_value,
        PropertyValue::Enum("none".to_owned())
    );
    assert!(
        !look_row.descriptor.schema.is_animatable,
        "the Look menu is a static non-animatable Enum"
    );
    assert_eq!(look_row.descriptor.schema.unit, ParameterUnit::Unitless);
    assert!(look_row.descriptor.schema.numeric.is_none());
    let look_options = &look_row.descriptor.schema.enum_options;
    assert_eq!(look_options.len(), 8);
    assert_eq!(
        look_options.iter().map(|option| option.key.as_str()).collect::<Vec<_>>(),
        INTEGRATED_COLOR_LOOK_KEYS.to_vec(),
        "the eight clean-room look options in menu order"
    );
    let look_labels = [
        "无",
        "暖调胶片",
        "冷调胶片",
        "褪色哑光",
        "高对比",
        "漂白旁路",
        "单色",
        "青橙",
    ];
    for (index, option) in look_options.iter().enumerate() {
        assert_eq!(option.display_name, look_labels[index], "look zh label");
        assert_eq!(
            option.message_id,
            format!(
                "builtin.integrated_color.look.{}",
                INTEGRATED_COLOR_LOOK_KEYS[index]
            ),
            "look option message id"
        );
    }
    assert_eq!(
        IntegratedColorLook::from_key("none"),
        Some(IntegratedColorLook::None)
    );
    assert_eq!(
        IntegratedColorLook::from_key("warm_film"),
        Some(IntegratedColorLook::WarmFilm)
    );
    assert_eq!(IntegratedColorLook::from_key("adobe_noir"), None);
    for (look, key) in [
        (IntegratedColorLook::None, "none"),
        (IntegratedColorLook::WarmFilm, "warm_film"),
        (IntegratedColorLook::CoolFilm, "cool_film"),
        (IntegratedColorLook::FadedMatte, "faded_matte"),
        (IntegratedColorLook::HighContrast, "high_contrast"),
        (IntegratedColorLook::BleachBypass, "bleach_bypass"),
        (IntegratedColorLook::Monochrome, "monochrome"),
        (IntegratedColorLook::TealOrange, "teal_orange"),
    ] {
        assert_eq!(look.key(), key);
        assert_eq!(
            look.profile(),
            INTEGRATED_COLOR_LOOK_PROFILES[look.index() as usize]
        );
    }

    // The excluded rows never enter the fresh schema. There is no
    // brightness alias and no holder for a future stage.
    for absent in [
        "basic_intensity",
        "look_color_space",
        "hue_saturation_selector",
        "hue_hue_selector",
        "hue_luminance_selector",
        "luminance_saturation_selector",
        "saturation_saturation_selector",
        "speedgrade_custom_layer",
        "legacy_tone_and_saturation",
        "brightness",
    ] {
        assert!(
            fresh.properties.property(&path(absent)).is_none(),
            "excluded key {absent} must not be in the fresh schema"
        );
    }

    let groups = ordered.iter().map(|(_, _, group)| group.as_str()).collect::<BTreeSet<_>>();
    assert_eq!(
        groups,
        BTreeSet::from([
            INTEGRATED_COLOR_GROUP_BASIC,
            INTEGRATED_COLOR_GROUP_CREATIVE,
            "曲线",
            "HDR 色轮",
            INTEGRATED_COLOR_GROUP_HSL,
            INTEGRATED_COLOR_GROUP_VIGNETTE,
        ]),
        "the six COL-01 groups"
    );
    assert_eq!(INTEGRATED_COLOR_GROUP_HSL, "HSL 辅助");
    assert_eq!(INTEGRATED_COLOR_GROUP_VIGNETTE, "晕影");
    assert_eq!(INTEGRATED_COLOR_DEFAULT_VIGNETTE_MIDPOINT, 50.0);
    assert_eq!(INTEGRATED_COLOR_DEFAULT_VIGNETTE_FEATHER, 50.0);

    let definition = effect_definition(&EffectType::IntegratedColor).expect("definition");
    assert_eq!(definition.key(), "builtin.integrated_color");
    assert_eq!(definition.display_name(), "综合调色");
    assert_eq!(definition.category_path(), ["颜色", "调色"]);
    assert!(definition.supports_visual_evaluation());
    validate_prepared(&fresh).expect("fresh schema validates");

    let serialized = serde_json::to_value(&fresh).expect("serialize fresh");
    let reopened: EffectNode = serde_json::from_value(serialized).expect("reopen fresh");
    assert_eq!(reopened, fresh);
    validate_prepared(&reopened).expect("reopened fresh validates");
    assert_eq!(node_grade(&reopened), IntegratedColorGrade::default());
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
        crate::EXPECTED_BUILTIN_COUNT,
        "COL-01 adds the 191st builtin effect (previous tree: 190)"
    );
    assert!(builtins.contains("builtin.integrated_color"));
    assert!(builtins.contains("builtin.color_compressor"));
    assert!(builtins.contains("builtin.gamut_mapping"));
    assert_eq!(
        effect_library_types()
            .into_iter()
            .filter(|effect_type| !matches!(effect_type, EffectType::External(_)))
            .count(),
        crate::EXPECTED_BUILTIN_COUNT,
        "check the executable builtin count"
    );
    assert_eq!(
        effect_library_types()
            .into_iter()
            .filter(|kind| *kind == EffectType::IntegratedColor)
            .count(),
        1,
        "Integrated Color is registered exactly once"
    );
    assert_eq!(
        instantiate_effect_node(EffectType::IntegratedColor)
            .expect("instantiate")
            .properties
            .iter()
            .count(),
        63
    );

    let colors = crate::effect_category_tree();
    let color = colors.iter().find(|node| node.name == "颜色").expect("颜色 category root");
    let grading = color
        .children
        .iter()
        .find(|node| node.name == "调色")
        .expect("颜色 / 调色 category");
    assert!(grading.effects.contains(&EffectType::IntegratedColor));
    assert_eq!(
        grading
            .effects
            .iter()
            .filter(|kind| **kind == EffectType::IntegratedColor)
            .count(),
        1,
        "Integrated Color appears once in its existing category"
    );

    let default_grade = IntegratedColorGrade::default();
    let op = EffectRenderOp::IntegratedColor { grade: default_grade };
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
    assert_eq!(op.estimated_cost(), INTEGRATED_COLOR_ESTIMATED_COST);
    assert_eq!(op.estimated_cost(), 12);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 2);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        2
    );
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        INTEGRATED_COLOR_MAX_SCRATCH_FRAMES
    );
    assert_eq!(
        crate::adjustment::render_op_tile_scratch_bytes(&op, 16, 9),
        0
    );
    assert_eq!(op.cache_policy(), crate::EffectCachePolicy::Deterministic);
    let pass = crate::gpu_pipeline::spatial_pass_for(&op).unwrap();
    assert_eq!(
        pass,
        crate::EffectGpuSpatialPass::IntegratedColor { grade: default_grade.into() }
    );
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (0, 0));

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
        EffectResourceLifetime::Frame
    );

    let definition = effect_definition(&EffectType::IntegratedColor).expect("definition");
    let contract = definition.execution_contract();
    assert_eq!(
        contract.execution_modes,
        EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
    );
    assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
    assert_eq!(
        contract.temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(contract.determinism, EffectDeterminism::Deterministic);
    assert_eq!(contract.topology, EffectGraphTopology::GeneralDag);
    assert_eq!(contract.state_model, crate::EffectStateModel::Stateless);
    assert_eq!(
        contract.resource_lifetime,
        EffectResourceLifetime::PreparedProgram
    );
}

#[test]
fn excluded_controls_never_enter_schema_and_stage_c_controls_are_present() {
    let fresh = EffectNode::with_defaults(EffectType::IntegratedColor);
    let stage_b = INTEGRATED_COLOR_STAGE_B_PARAMETER_IDS;
    let stage_c = INTEGRATED_COLOR_STAGE_C_PARAMETER_IDS;
    // Plausible parameter spellings for the workbook rows that are
    // intentionally excluded (no schema, no inert placeholder, no coverage).
    let excluded = [
        "basic_intensity",
        "look_color_space",
        "hue_saturation_selector",
        "hue_hue_selector",
        "hue_luminance_selector",
        "luminance_saturation_selector",
        "saturation_saturation_selector",
        "speedgrade_custom_layer",
        "legacy_tone_and_saturation",
        "brightness",
    ];
    assert_eq!(stage_b.len(), 7);
    assert_eq!(stage_c.len(), 16);
    assert_eq!(
        excluded.len() - 1,
        9,
        "nine excluded keys plus the absent Brightness row"
    );
    for key in stage_b {
        let row = fresh
            .properties
            .property(&path(key))
            .unwrap_or_else(|| panic!("Stage B key {key} must be in the fresh schema"));
        assert_eq!(
            row.descriptor.ui_metadata.group_name.as_deref(),
            Some("创意"),
            "Stage B key {key} group"
        );
    }
    for (index, key) in stage_c.iter().enumerate() {
        let row = fresh
            .properties
            .property(&path(key))
            .unwrap_or_else(|| panic!("Stage C key {key} must be in the fresh schema"));
        let expected_group = if index < 12 { "HSL 辅助" } else { "晕影" };
        assert_eq!(
            row.descriptor.ui_metadata.group_name.as_deref(),
            Some(expected_group),
            "Stage C key {key} group"
        );
    }
    // The twelve HSL and four vignette controls follow HDR grading.
    assert_eq!(stage_c[..12].len(), 12);
    assert_eq!(stage_c[12..].len(), 4);
    for key in excluded {
        assert!(
            fresh.properties.property(&path(key)).is_none(),
            "excluded key {key} must not be in the Integrated Color Stage A+B+C schema"
        );
    }
    assert_eq!(
        fresh.properties.iter().count(),
        63,
        "every implemented Stage C row is present and no excluded row is smuggled in"
    );
    assert!(
        !fresh.properties.iter().any(|(_, property)| matches!(
            property.descriptor.schema.parameter_id.as_str().rsplit('.').next(),
            Some(key) if excluded.contains(&key)
        )),
        "stored parameter keys must never be one of the excluded rows"
    );

    // Injected excluded/extra keys are not accepted as bag members; both the
    // prepared validation gate and the graph builder name them.
    for key in [
        "input_lut_strength",
        "brightness",
        "hue_hue_selector",
        "extra_after_stage_c",
    ] {
        let extra = with_named_key(&fresh, key, float(0.0));
        let error = validate_prepared(&extra).expect_err("extra/excluded key must fail prepared");
        invalid(&error, key);
        let error = build(&extra).expect_err("extra/excluded key must fail graph build");
        invalid(&error, key);
    }
    // A complete basic section mixed with a mask toggle is invalid.
    let stage_a = retain_parameters(&fresh, &INTEGRATED_COLOR_PARAMETER_IDS[..20]);
    assert_eq!(stage_a.properties.iter().count(), 20);
    let mixed = with_canonical_key(&stage_a, "hsl_show_mask", PropertyValue::Bool(true));
    let error = validate_prepared(&mixed).expect_err("mixed Stage A+C bag must fail prepared");
    invalid(&error, "hsl_show_mask");
    invalid(&error, "look");
    invalid(&error, "hsl_add_color");
    let error = build(&mixed).expect_err("mixed Stage A+C bag must fail graph build");
    invalid(&error, "hsl_show_mask");
    invalid(&error, "hsl_add_color");

    // Removing the curves and adding only one mask row cannot complete the grade.
    let stage_b_bag = retain_parameters(&fresh, &INTEGRATED_COLOR_PARAMETER_IDS[..28]);
    assert_eq!(stage_b_bag.properties.iter().count(), 28);
    let partial = with_canonical_key(&stage_b_bag, "hsl_show_mask", PropertyValue::Bool(true));
    let error = validate_prepared(&partial).expect_err("29-key partial bag must fail prepared");
    invalid(&error, "hsl_show_mask");
    invalid(&error, "hsl_add_color");
    invalid(&error, "vignette_feather");
    invalid(&error, "vignette_midpoint");
    let error = build(&partial).expect_err("29-key partial bag must fail graph build");
    invalid(&error, "hsl_show_mask");
    invalid(&error, "vignette_feather");
}

#[test]
fn default_and_inert_configurations_emit_no_op_and_preserve_pixels_bitwise() {
    let fresh = fresh_node(&[]);
    let graph = build(&fresh).expect("default builds");
    assert_eq!(integrated_op_count(&graph), 0, "default node emits no op");
    assert_eq!(integrated_op(&graph), None);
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
                    INTEGRATED_COLOR_DEFAULT_GRAY,
                    INTEGRATED_COLOR_DEFAULT_GRAY,
                    INTEGRATED_COLOR_DEFAULT_GRAY,
                    0.25,
                ),
            )],
        ),
        (
            "look none with non-default intensity",
            vec![("look_intensity", float(200.0))],
        ),
        (
            "warm film look with zero intensity",
            vec![
                ("look", PropertyValue::Enum("warm_film".to_owned())),
                ("look_intensity", float(0.0)),
            ],
        ),
        (
            "monochrome look with zero intensity and neutral tail",
            vec![
                ("look", PropertyValue::Enum("monochrome".to_owned())),
                ("look_intensity", float(0.0)),
            ],
        ),
        (
            "hsl set/add/remove colours with neutral correction",
            vec![
                ("hsl_set_color", color(0.9, 0.2, 0.1, 1.0)),
                ("hsl_add_color", color(0.1, 0.8, 0.2, 1.0)),
                ("hsl_remove_color", color(0.2, 0.1, 0.9, 1.0)),
                ("hsl_show_mask", PropertyValue::Bool(false)),
            ],
        ),
        (
            "hsl refine and invert while the mask has no consumer",
            vec![
                ("hsl_denoise", float(100.0)),
                ("hsl_blur", float(1000.0)),
                ("hsl_invert_mask", PropertyValue::Bool(true)),
            ],
        ),
        (
            "vignette midpoint roundness feather while amount is zero",
            vec![
                ("vignette_midpoint", float(0.0)),
                ("vignette_roundness", float(100.0)),
                ("vignette_feather", float(0.0)),
            ],
        ),
        (
            "hsl anchor alpha only",
            vec![
                ("hsl_set_color", color(0.0, 0.0, 0.0, 0.25)),
                ("hsl_add_color", color(0.0, 0.0, 0.0, 1.0)),
                ("hsl_remove_color", color(0.0, 0.0, 0.0, 0.0)),
            ],
        ),
    ];
    for (name, params) in inert_cases {
        let inert = fresh_node(&params);
        let grade = node_grade(&inert);
        assert!(grade.is_identity(), "{name} must be the exact identity");
        let built = build(&inert).unwrap_or_else(|error| panic!("{name} build: {error:?}"));
        assert_eq!(integrated_op_count(&built), 0, "{name} emits no op");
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
        (
            "look warm_film at default intensity",
            vec![("look", PropertyValue::Enum("warm_film".to_owned()))],
        ),
        (
            "look_intensity half with warm_film",
            vec![
                ("look", PropertyValue::Enum("warm_film".to_owned())),
                ("look_intensity", float(50.0)),
            ],
        ),
        ("faded_film", vec![("faded_film", float(20.0))]),
        ("creative_sharpen", vec![("creative_sharpen", float(50.0))]),
        ("vibrance", vec![("vibrance", float(30.0))]),
        (
            "creative_saturation",
            vec![("creative_saturation", float(80.0))],
        ),
        ("tint_balance", vec![("tint_balance", float(40.0))]),
        (
            "hsl_show_mask alone",
            vec![("hsl_show_mask", PropertyValue::Bool(true))],
        ),
        (
            "hsl_correction_temperature",
            vec![("hsl_correction_temperature", float(20.0))],
        ),
        (
            "hsl_correction_tint",
            vec![("hsl_correction_tint", float(-20.0))],
        ),
        (
            "hsl_correction_contrast",
            vec![("hsl_correction_contrast", float(20.0))],
        ),
        (
            "hsl_correction_sharpen",
            vec![("hsl_correction_sharpen", float(10.0))],
        ),
        (
            "hsl_correction_saturation",
            vec![("hsl_correction_saturation", float(80.0))],
        ),
        (
            "hsl set colour with active correction",
            vec![
                ("hsl_set_color", color(0.9, 0.2, 0.1, 1.0)),
                ("hsl_correction_contrast", float(20.0)),
            ],
        ),
        (
            "hsl invert mask with active correction",
            vec![
                ("hsl_invert_mask", PropertyValue::Bool(true)),
                ("hsl_correction_contrast", float(20.0)),
            ],
        ),
        ("vignette_amount", vec![("vignette_amount", float(0.5))]),
        (
            "vignette_amount negative",
            vec![("vignette_amount", float(-0.5))],
        ),
    ];
    for (name, params) in active_cases {
        let active = fresh_node(&params);
        let grade = node_grade(&active);
        assert!(!grade.is_identity(), "{name} must not be identity");
        let built = build(&active).unwrap_or_else(|error| panic!("{name} build: {error:?}"));
        assert_eq!(
            integrated_op(&built),
            Some(grade),
            "{name} grade reaches one op"
        );
        assert_eq!(
            integrated_op_count(&built),
            1,
            "{name} emits exactly one op"
        );
        assert_ne!(
            signature(&active),
            signature(&fresh),
            "{name} changes the signature"
        );
    }
}

fn node_from_params(p: &IntegratedColorParameters) -> EffectNode {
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
        ("look", PropertyValue::Enum(p.look.key().to_owned())),
        ("look_intensity", float(p.look_intensity)),
        ("faded_film", float(p.faded_film)),
        ("creative_sharpen", float(p.creative_sharpen)),
        ("vibrance", float(p.vibrance)),
        ("creative_saturation", float(p.creative_saturation)),
        ("tint_balance", float(p.tint_balance)),
        (
            "hsl_set_color",
            color(
                p.hsl_set_color[0],
                p.hsl_set_color[1],
                p.hsl_set_color[2],
                p.hsl_set_color[3],
            ),
        ),
        (
            "hsl_add_color",
            color(
                p.hsl_add_color[0],
                p.hsl_add_color[1],
                p.hsl_add_color[2],
                p.hsl_add_color[3],
            ),
        ),
        (
            "hsl_remove_color",
            color(
                p.hsl_remove_color[0],
                p.hsl_remove_color[1],
                p.hsl_remove_color[2],
                p.hsl_remove_color[3],
            ),
        ),
        ("hsl_show_mask", PropertyValue::Bool(p.hsl_show_mask)),
        ("hsl_invert_mask", PropertyValue::Bool(p.hsl_invert_mask)),
        ("hsl_denoise", float(p.hsl_denoise)),
        ("hsl_blur", float(p.hsl_blur)),
        (
            "hsl_correction_temperature",
            float(p.hsl_correction_temperature),
        ),
        ("hsl_correction_tint", float(p.hsl_correction_tint)),
        ("hsl_correction_contrast", float(p.hsl_correction_contrast)),
        ("hsl_correction_sharpen", float(p.hsl_correction_sharpen)),
        (
            "hsl_correction_saturation",
            float(p.hsl_correction_saturation),
        ),
        ("vignette_amount", float(p.vignette_amount)),
        ("vignette_midpoint", float(p.vignette_midpoint)),
        ("vignette_roundness", float(p.vignette_roundness)),
        ("vignette_feather", float(p.vignette_feather)),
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

fn bits4(pixel: [f32; 4]) -> [u32; 4] {
    pixel.map(f32::to_bits)
}

fn all_active_parameters() -> IntegratedColorParameters {
    IntegratedColorParameters {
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
        look: IntegratedColorLook::WarmFilm,
        look_intensity: 120.0,
        faded_film: 20.0,
        creative_sharpen: 35.0,
        vibrance: 25.0,
        creative_saturation: 120.0,
        tint_balance: 15.0,
        hsl_set_color: [0.8, 0.1, 0.1, 1.0],
        hsl_add_color: [0.1, 0.8, 0.1, 1.0],
        hsl_remove_color: [0.1, 0.1, 0.8, 1.0],
        hsl_show_mask: false,
        hsl_invert_mask: false,
        hsl_denoise: 30.0,
        hsl_blur: 40.0,
        hsl_correction_temperature: 15.0,
        hsl_correction_tint: -10.0,
        hsl_correction_contrast: 20.0,
        hsl_correction_sharpen: 25.0,
        hsl_correction_saturation: 115.0,
        vignette_amount: -1.25,
        vignette_midpoint: 45.0,
        vignette_roundness: 20.0,
        vignette_feather: 35.0,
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
    assert_eq!(
        integrated_op(&build(&node).expect("wb builds")),
        Some(grade)
    );
    let actual = run_frame(&node, &pixels, 4, 1, tt(0));
    assert_pixels_match_oracle(grade.parameters(), WS, &pixels, &actual, "white balance");

    let gain = |sample: f32| -> f64 {
        let sample = f64::from(sample).max(1.0 / 255.0);
        (f64::from(INTEGRATED_COLOR_DEFAULT_GRAY) / sample).clamp(0.25, 4.0)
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
    let g0 = f64::from(INTEGRATED_COLOR_DEFAULT_GRAY);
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
            INTEGRATED_COLOR_DEFAULT_GRAY,
            0.5,
            INTEGRATED_COLOR_DEFAULT_GRAY,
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
    assert!(integrated_color_frame_f32(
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
        assert!(integrated_color_frame_f32(&mut frame, 5, 1, grade));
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
        let grade = IntegratedColorGrade::new(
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
        assert!(integrated_color_frame_f32(&mut frame, 4, 1, &grade));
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
        assert!(integrated_color_frame_f32(&mut frame, 4, 1, grade));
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
        assert!(integrated_color_frame_f32(&mut frame, 4, 1, grade));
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
        assert!(integrated_color_frame_f32(&mut frame, 3, 1, grade));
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
    assert_eq!(integrated_op(&graph), Some(grade));
    assert_eq!(integrated_op_count(&graph), 1);

    let width = 7usize;
    let height = 5usize;
    let pixels = mixed_frame(width, height);
    let actual = run_frame(&node, &pixels, width as u32, height as u32, tt(0));
    assert_frame_matches_oracle(
        &params,
        WS,
        &pixels,
        width,
        height,
        &actual,
        "all controls combined",
    );
    let mut reference = pixels.clone();
    assert!(integrated_color_frame_f32(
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

fn assert_bad_bag(
    effect: &EffectNode,
    expected: IntegratedColorError,
    needle: &str,
    context: &str,
) {
    assert_eq!(
        integrated_color_grade_from_node(effect, tt(0), WS),
        Err(expected),
        "{context}: direct grade reader"
    );
    let error = validate_prepared(effect).expect_err("malformed bag must fail prepared");
    invalid(&error, needle);
    let error = build(effect).expect_err("malformed bag must fail graph build");
    invalid(&error, needle);
}

#[test]
fn hash_payload_is_tag_204_plus_controls_and_luminance_and_covers_all_thirty_six_controls() {
    let base = all_active_parameters();
    let base_grade = IntegratedColorGrade::new(base, WS).expect("valid base grade");
    let base_node = node_from_params(&base);
    let base_op = EffectRenderOp::IntegratedColor { grade: base_grade };
    let bytes = op_hash_bytes(&base_op);
    assert_eq!(
        bytes.len(),
        177,
        "tag + 3 Bool bytes + Look byte + 38 f32 words (28 Floats + 12 Color RGB) + 3 luminance words"
    );
    assert_eq!(bytes[0], 204);
    assert_eq!(
        bytes[58], 1,
        "Look WarmFilm is enum index 1 immediately after the thirteen Stage A controls"
    );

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
    expected.push(base.look.index());
    for value in [
        base.look_intensity,
        base.faded_film,
        base.creative_sharpen,
        base.vibrance,
        base.creative_saturation,
        base.tint_balance,
    ] {
        expected.extend(value.to_bits().to_le_bytes());
    }
    for color in [
        base.hsl_set_color,
        base.hsl_add_color,
        base.hsl_remove_color,
    ] {
        for channel in &color[..3] {
            expected.extend(channel.to_bits().to_le_bytes());
        }
    }
    expected.push(u8::from(base.hsl_show_mask));
    expected.push(u8::from(base.hsl_invert_mask));
    for value in [
        base.hsl_denoise,
        base.hsl_blur,
        base.hsl_correction_temperature,
        base.hsl_correction_tint,
        base.hsl_correction_contrast,
        base.hsl_correction_sharpen,
        base.hsl_correction_saturation,
        base.vignette_amount,
        base.vignette_midpoint,
        base.vignette_roundness,
        base.vignette_feather,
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
        176,
        "tag excluded from the grade state stream"
    );
    assert_eq!(
        &bytes[1..],
        grade_bytes.as_slice(),
        "op hash is tag + grade hash_state"
    );
    let base_signature = signature_in(&base_node, tt(0), WS);
    assert_eq!(
        integrated_op(&build(&base_node).expect("base builds")),
        Some(base_grade)
    );

    // Every one of the thirty-six controls changes the op hash, grade stream
    // and active compiled signature. Each Color RGB channel is independently
    // covered (four Colors x three channels); inert fields are still hashed.
    let variants: [(&str, ControlMutation); 44] = [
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
        ("look", |p| p.look = IntegratedColorLook::TealOrange),
        ("look_intensity", |p| p.look_intensity = 50.0),
        ("faded_film", |p| p.faded_film = 30.0),
        ("creative_sharpen", |p| p.creative_sharpen = 60.0),
        ("vibrance", |p| p.vibrance = 10.0),
        ("creative_saturation", |p| p.creative_saturation = 90.0),
        ("tint_balance", |p| p.tint_balance = 30.0),
        ("hsl_set_color.r", |p| p.hsl_set_color[0] = 0.7),
        ("hsl_set_color.g", |p| p.hsl_set_color[1] = 0.2),
        ("hsl_set_color.b", |p| p.hsl_set_color[2] = 0.2),
        ("hsl_add_color.r", |p| p.hsl_add_color[0] = 0.2),
        ("hsl_add_color.g", |p| p.hsl_add_color[1] = 0.7),
        ("hsl_add_color.b", |p| p.hsl_add_color[2] = 0.2),
        ("hsl_remove_color.r", |p| p.hsl_remove_color[0] = 0.2),
        ("hsl_remove_color.g", |p| p.hsl_remove_color[1] = 0.2),
        ("hsl_remove_color.b", |p| p.hsl_remove_color[2] = 0.7),
        ("hsl_show_mask", |p| p.hsl_show_mask = true),
        ("hsl_invert_mask", |p| p.hsl_invert_mask = true),
        ("hsl_denoise", |p| p.hsl_denoise = 15.0),
        ("hsl_blur", |p| p.hsl_blur = 60.0),
        ("hsl_correction_temperature", |p| {
            p.hsl_correction_temperature = 20.0
        }),
        ("hsl_correction_tint", |p| p.hsl_correction_tint = -5.0),
        ("hsl_correction_contrast", |p| {
            p.hsl_correction_contrast = 30.0
        }),
        ("hsl_correction_sharpen", |p| {
            p.hsl_correction_sharpen = 35.0
        }),
        ("hsl_correction_saturation", |p| {
            p.hsl_correction_saturation = 105.0
        }),
        ("vignette_amount", |p| p.vignette_amount = -0.5),
        ("vignette_midpoint", |p| p.vignette_midpoint = 55.0),
        ("vignette_roundness", |p| p.vignette_roundness = 10.0),
        ("vignette_feather", |p| p.vignette_feather = 45.0),
    ];
    for (name, mutate) in variants {
        let mut variant = base;
        mutate(&mut variant);
        let grade = IntegratedColorGrade::new(variant, WS).expect("valid variant grade");
        assert_ne!(
            grade_hash_bytes(&grade),
            grade_bytes,
            "{name} must change the grade hash stream"
        );
        assert_ne!(
            op_hash_bytes(&EffectRenderOp::IntegratedColor { grade }),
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
            integrated_op(&build(&node).expect("variant builds")),
            Some(grade),
            "{name} must reach the emitted op"
        );
        assert_ne!(
            grade.semantic_fingerprint(),
            base_grade.semantic_fingerprint(),
            "{name} must change the fingerprint"
        );
    }
    // All 36 scalar-grade control IDs are covered by the sensitivity list above (each Color
    // row contributes r/g/b and one count; all 28 Floats, 3 Bools and the Look
    // Enum are present as separate entries).
    assert_eq!(variants.len(), 44);
    let covered: BTreeSet<&str> =
        variants.iter().map(|(name, _)| name.split('.').next().unwrap()).collect();
    assert_eq!(
        covered,
        INTEGRATED_COLOR_STAGE_A_PARAMETER_IDS
            .into_iter()
            .chain(INTEGRATED_COLOR_STAGE_B_PARAMETER_IDS)
            .chain(INTEGRATED_COLOR_STAGE_C_PARAMETER_IDS)
            .collect::<BTreeSet<_>>()
    );
    // Every one of the eight Look option indices changes the hash stream and
    // fingerprint; all eight are distinct from each other.
    let mut look_streams = Vec::new();
    let mut look_fingerprints = Vec::new();
    for key in INTEGRATED_COLOR_LOOK_KEYS {
        let look = IntegratedColorLook::from_key(key).expect("known look key");
        let mut variant = base;
        variant.look = look;
        let grade = IntegratedColorGrade::new(variant, WS).expect("valid look variant");
        let stream = grade_hash_bytes(&grade);
        let fingerprint = grade.semantic_fingerprint();
        assert!(
            !look_streams.contains(&stream),
            "look index {} must have a distinct hash stream",
            look.index()
        );
        assert!(
            !look_fingerprints.contains(&fingerprint),
            "look index {} must have a distinct fingerprint",
            look.index()
        );
        look_streams.push(stream);
        look_fingerprints.push(fingerprint);
    }
    assert_eq!(look_streams.len(), 8);

    // Stored Color alpha is validated (elsewhere) but excluded from the hash,
    // signature and pixels.
    let mut alpha_variant = base;
    alpha_variant.white_balance[3] = 0.25;
    alpha_variant.hsl_set_color[3] = 0.25;
    alpha_variant.hsl_add_color[3] = 0.25;
    alpha_variant.hsl_remove_color[3] = 0.25;
    let alpha_grade = IntegratedColorGrade::new(alpha_variant, WS).expect("alpha variant grade");
    assert_eq!(
        grade_hash_bytes(&alpha_grade),
        grade_bytes,
        "white_balance alpha must not enter the hash"
    );
    assert_eq!(
        op_hash_bytes(&EffectRenderOp::IntegratedColor { grade: alpha_grade }),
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
        let grade = IntegratedColorGrade::new(base, space).expect("valid workspace grade");
        assert_ne!(
            grade_hash_bytes(&grade),
            grade_bytes,
            "luminance coefficients for {space:?} must change the grade hash"
        );
        assert_ne!(
            op_hash_bytes(&EffectRenderOp::IntegratedColor { grade }),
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
        p.look_intensity = 0.0;
        p.creative_saturation = 0.0;
        p.hsl_add_color = [0.0, 0.0, 0.0, 0.0];
        p.hsl_remove_color = [0.0, 0.0, 0.0, 0.0];
        p.hsl_set_color = [0.0, 0.0, 0.0, 0.0];
        p.hsl_correction_saturation = 0.0;
        p.vignette_midpoint = 0.0;
        p.vignette_feather = 0.0;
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
    negative.look_intensity = -0.0;
    negative.faded_film = -0.0;
    negative.creative_sharpen = -0.0;
    negative.vibrance = -0.0;
    negative.creative_saturation = -0.0;
    negative.tint_balance = -0.0;
    negative.hsl_set_color = [-0.0; 4];
    negative.hsl_add_color = [-0.0; 4];
    negative.hsl_remove_color = [-0.0; 4];
    negative.hsl_denoise = -0.0;
    negative.hsl_blur = -0.0;
    negative.hsl_correction_temperature = -0.0;
    negative.hsl_correction_tint = -0.0;
    negative.hsl_correction_contrast = -0.0;
    negative.hsl_correction_sharpen = -0.0;
    negative.hsl_correction_saturation = -0.0;
    negative.vignette_amount = -0.0;
    negative.vignette_midpoint = -0.0;
    negative.vignette_roundness = -0.0;
    negative.vignette_feather = -0.0;
    assert!(negative.temperature.is_sign_negative());
    assert!(negative.white_balance[0].is_sign_negative());
    assert!(!positive.temperature.is_sign_negative());

    let positive_grade = IntegratedColorGrade::new(positive, WS).expect("positive zero grade");
    let negative_grade = IntegratedColorGrade::new(negative, WS).expect("negative zero grade");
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
        op_hash_bytes(&EffectRenderOp::IntegratedColor { grade: positive_grade })[0],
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
        (
            positive_grade.parameters().look_intensity.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().faded_film.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().creative_sharpen.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().vibrance.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().creative_saturation.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().tint_balance.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().hsl_set_color[0].to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().hsl_add_color[3].to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().hsl_remove_color[2].to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().hsl_denoise.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().hsl_blur.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().hsl_correction_temperature.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().hsl_correction_tint.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().hsl_correction_contrast.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().hsl_correction_sharpen.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().hsl_correction_saturation.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().vignette_amount.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().vignette_midpoint.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().vignette_roundness.to_bits(),
            0.0_f32.to_bits(),
        ),
        (
            positive_grade.parameters().vignette_feather.to_bits(),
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
    let default_grade = IntegratedColorGrade::default();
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
        p.faded_film = -0.0;
        p.creative_sharpen = -0.0;
        p.vibrance = -0.0;
        p.tint_balance = -0.0;
        p.hsl_set_color = [-0.0, -0.0, -0.0, 1.0];
        p.hsl_add_color = [-0.0, -0.0, -0.0, 1.0];
        p.hsl_remove_color = [-0.0, -0.0, -0.0, 1.0];
        p.hsl_denoise = -0.0;
        p.hsl_blur = -0.0;
        p.hsl_correction_temperature = -0.0;
        p.hsl_correction_tint = -0.0;
        p.hsl_correction_contrast = -0.0;
        p.hsl_correction_sharpen = -0.0;
        p.vignette_amount = -0.0;
        p.vignette_roundness = -0.0;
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
        INTEGRATED_COLOR_DEFAULT_GRAY,
        INTEGRATED_COLOR_DEFAULT_GRAY,
        INTEGRATED_COLOR_DEFAULT_GRAY,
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
        ("look_intensity", 100.0, 50.0),
        ("faded_film", 0.0, 30.0),
        ("creative_sharpen", 0.0, 40.0),
        ("vibrance", 0.0, 20.0),
        ("creative_saturation", 100.0, 60.0),
        ("tint_balance", 0.0, 30.0),
        ("hsl_denoise", 0.0, 40.0),
        ("hsl_blur", 0.0, 30.0),
        ("hsl_correction_temperature", 0.0, 20.0),
        ("hsl_correction_contrast", 0.0, 30.0),
        ("hsl_correction_sharpen", 0.0, 20.0),
        ("hsl_correction_saturation", 100.0, 80.0),
        ("vignette_amount", 0.0, -1.0),
        ("vignette_midpoint", 50.0, 40.0),
        ("vignette_roundness", 0.0, 20.0),
        ("vignette_feather", 50.0, 30.0),
    ] {
        node.properties
            .set_keyframe(&path(parameter), Keyframe::linear(tt(0), float(begin)))
            .unwrap_or_else(|error| panic!("{parameter} start key: {error:?}"));
        node.properties
            .set_keyframe(&path(parameter), Keyframe::linear(tt(10), float(end)))
            .unwrap_or_else(|error| panic!("{parameter} end key: {error:?}"));
    }
    for (parameter, end) in [
        ("hsl_set_color", [0.9_f32, 0.2, 0.1, 1.0]),
        ("hsl_add_color", [0.1, 0.8, 0.2, 1.0]),
        ("hsl_remove_color", [0.2, 0.1, 0.9, 1.0]),
    ] {
        node.properties
            .set_keyframe(
                &path(parameter),
                Keyframe::linear(tt(0), color(0.0, 0.0, 0.0, 1.0)),
            )
            .unwrap_or_else(|error| panic!("{parameter} start key: {error:?}"));
        node.properties
            .set_keyframe(
                &path(parameter),
                Keyframe::linear(tt(10), color(end[0], end[1], end[2], end[3])),
            )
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
    // The Look menu is also a static non-animatable Enum.
    assert!(
        node.properties
            .set_keyframe(
                &path("look"),
                Keyframe::linear(tt(0), PropertyValue::Enum("warm_film".to_owned())),
            )
            .is_err(),
        "look is non-animatable"
    );
    for static_bool in ["hsl_show_mask", "hsl_invert_mask"] {
        assert!(
            node.properties
                .set_keyframe(
                    &path(static_bool),
                    Keyframe::linear(tt(0), PropertyValue::Bool(true)),
                )
                .is_err(),
            "{static_bool} is non-animatable"
        );
    }

    let at0 = node_grade_at(&node, tt(0));
    assert!(at0.is_identity(), "animated start is the default identity");
    assert_eq!(
        integrated_op_count(&build_at(&node, tt(0)).expect("t0 builds")),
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
    assert_eq!(p10.look, IntegratedColorLook::None);
    assert_eq!(p10.look_intensity, 50.0);
    assert_eq!(p10.faded_film, 30.0);
    assert_eq!(p10.creative_sharpen, 40.0);
    assert_eq!(p10.vibrance, 20.0);
    assert_eq!(p10.creative_saturation, 60.0);
    assert_eq!(p10.tint_balance, 30.0);
    assert_eq!(p10.hsl_denoise, 40.0);
    assert_eq!(p10.hsl_blur, 30.0);
    assert_eq!(p10.hsl_correction_temperature, 20.0);
    assert_eq!(p10.hsl_correction_contrast, 30.0);
    assert_eq!(p10.hsl_correction_sharpen, 20.0);
    assert_eq!(p10.hsl_correction_saturation, 80.0);
    assert_eq!(p10.vignette_amount, -1.0);
    assert_eq!(p10.vignette_midpoint, 40.0);
    assert_eq!(p10.vignette_roundness, 20.0);
    assert_eq!(p10.vignette_feather, 30.0);
    for (channel, (actual, expected)) in
        p10.hsl_set_color.iter().zip([0.9_f32, 0.2, 0.1, 1.0]).enumerate()
    {
        assert!(
            (actual - expected).abs() <= 1.0e-6,
            "hsl_set_color end channel {channel}: {:?}",
            p10.hsl_set_color
        );
    }
    assert!((p10.hsl_add_color[1] - 0.8).abs() <= 1.0e-6);
    assert!((p10.hsl_remove_color[2] - 0.9).abs() <= 1.0e-6);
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
    assert_eq!(mid.parameters().look_intensity, 75.0);
    assert_eq!(mid.parameters().faded_film, 15.0);
    assert_eq!(mid.parameters().creative_sharpen, 20.0);
    assert_eq!(mid.parameters().vibrance, 10.0);
    assert_eq!(mid.parameters().creative_saturation, 80.0);
    assert_eq!(mid.parameters().tint_balance, 15.0);
    assert_eq!(mid.parameters().hsl_denoise, 20.0);
    assert_eq!(mid.parameters().hsl_blur, 15.0);
    assert_eq!(mid.parameters().hsl_correction_temperature, 10.0);
    assert_eq!(mid.parameters().hsl_correction_contrast, 15.0);
    assert_eq!(mid.parameters().hsl_correction_sharpen, 10.0);
    assert_eq!(mid.parameters().hsl_correction_saturation, 90.0);
    assert_eq!(mid.parameters().vignette_amount, -0.5);
    assert_eq!(mid.parameters().vignette_midpoint, 45.0);
    assert_eq!(mid.parameters().vignette_roundness, 10.0);
    assert_eq!(mid.parameters().vignette_feather, 40.0);
    assert!(
        mid.parameters().white_balance[0] > INTEGRATED_COLOR_DEFAULT_GRAY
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
        integrated_op(&build_at(&node, tt(10)).expect("t10 builds")),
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
        assert_frame_matches_oracle(
            expected_grade.parameters(),
            WS,
            &pixels,
            width,
            height,
            &frame,
            &format!("animated Integrated Color at {time:?}"),
        );
        let graph = build_at(&node, time).expect("animated build");
        assert_eq!(integrated_op_count(&graph), usize::from(expect_op));
        assert_eq!(integrated_op(&graph), expect_op.then_some(expected_grade));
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

    assert!(integrated_color_grade_from_node(&node, tt(0), WS).is_ok());
    assert_eq!(
        integrated_color_grade_from_node(&node, tt(10), WS),
        Err(IntegratedColorError::OutOfRange { parameter: "basic_hdr_white" })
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
                && stored_path.contains("integrated_color")
        ),
        "clip placement must namespace authoring paths"
    );
    for parameter in INTEGRATED_COLOR_PARAMETER_IDS {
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
        integrated_op(&build(&edited).expect("edited placed build")),
        Some(node_grade(&edited))
    );
}

#[test]
fn malformed_bags_fail_closed_at_grade_build_and_prepared_with_parameter_names() {
    let base_params = all_active_parameters();
    let base = node_from_params(&base_params);
    validate_prepared(&base).expect("base validates");
    assert!(integrated_op(&build(&base).expect("base build")).is_some());

    // A 62-key bag (one key missing from the complete schema) is
    // not a legal prefix: the direct reader, prepared schema gate and graph
    // build all fail closed naming the missing key. Nothing is defaulted or
    // backfilled. A removed Stage B key names the Stage B tail, a removed
    // Stage C key names the Stage C tail.
    for parameter in INTEGRATED_COLOR_PARAMETER_IDS {
        let partial = remove(&base, parameter);
        let error = integrated_color_grade_from_node(&partial, tt(0), WS)
            .expect_err("62-key partial bag must fail direct reading");
        match &error {
            IntegratedColorError::InvalidBag { reason } => {
                assert!(
                    reason.contains(parameter),
                    "partial bag reason {reason:?} must name missing {parameter}"
                );
                assert!(reason.contains("missing:"), "{reason}");
            }
            other => panic!("expected InvalidBag for 60-key partial, got {other:?}"),
        }
        let prepared = validate_prepared(&partial).expect_err("62-key partial must fail prepared");
        invalid(&prepared, parameter);
        let built = build(&partial).expect_err("62-key partial must fail graph build");
        invalid(&built, parameter);
    }

    // Every prefix, including the two formerly complete drafts, is invalid.
    for count in 0..INTEGRATED_COLOR_PARAMETER_IDS.len() {
        let keep = &INTEGRATED_COLOR_PARAMETER_IDS[..count];
        let prefix = retain_parameters(&base, keep);
        assert_eq!(prefix.properties.iter().count(), count);
        let error = integrated_color_grade_from_node(&prefix, tt(0), WS)
            .expect_err("non-canonical prefix must fail direct reading");
        let IntegratedColorError::InvalidBag { reason } = &error else {
            panic!("prefix {count} expected InvalidBag, got {error:?}");
        };
        for missing in &INTEGRATED_COLOR_PARAMETER_IDS[count..] {
            assert!(
                reason.contains(missing),
                "prefix {count} reason must name missing `{missing}`: {reason}"
            );
        }
        for failure in [
            validate_prepared(&prefix).unwrap_err(),
            build(&prefix).unwrap_err(),
        ] {
            for parameter in &INTEGRATED_COLOR_PARAMETER_IDS[count..] {
                invalid(&failure, parameter);
            }
        }
    }
    let stage_b_bag = retain_parameters(&base, &INTEGRATED_COLOR_PARAMETER_IDS[..28]);
    assert_eq!(stage_b_bag.properties.iter().count(), 28);
    // A 28-key bag plus one Stage C control is 29 keys and fails closed.
    let stage_b_plus_one =
        with_canonical_key(&stage_b_bag, "hsl_show_mask", PropertyValue::Bool(true));
    let error = integrated_color_grade_from_node(&stage_b_plus_one, tt(0), WS)
        .expect_err("29-key partial bag must fail direct reading");
    match &error {
        IntegratedColorError::InvalidBag { reason } => {
            assert!(reason.contains("hsl_show_mask"), "{reason}");
            assert!(reason.contains("hsl_add_color"), "{reason}");
            assert!(reason.contains("vignette_feather"), "{reason}");
            assert!(reason.contains("hsl_invert_mask"), "{reason}");
        }
        other => panic!("expected InvalidBag for 29-key partial, got {other:?}"),
    }
    let prepared = validate_prepared(&stage_b_plus_one).expect_err("29-key partial fails prepared");
    invalid(&prepared, "hsl_add_color");
    invalid(&prepared, "hsl_invert_mask");
    invalid(&prepared, "hsl_show_mask");
    let built = build(&stage_b_plus_one).expect_err("29-key partial fails graph build");
    invalid(&built, "vignette_feather");

    // A 13-key bag that swaps one Stage A key for one Stage B key is mixed and
    // rejected even though the count matches the Stage A prefix.
    let mixed_swap = retain_parameters(
        &base,
        &[
            "high_dynamic_range",
            "basic_hdr_white",
            "white_balance",
            "temperature",
            "tint",
            "basic_saturation",
            "exposure",
            "contrast",
            "highlights",
            "shadows",
            "whites",
            "hdr_specular",
            "look",
        ],
    );
    let error = integrated_color_grade_from_node(&mixed_swap, tt(0), WS)
        .expect_err("mixed 13-key bag must fail");
    match error {
        IntegratedColorError::InvalidBag { reason } => {
            assert!(reason.contains("blacks"), "{reason}");
            assert!(reason.contains("look"), "{reason}");
        }
        other => panic!("mixed bag expected InvalidBag, got {other:?}"),
    }
    invalid(
        &validate_prepared(&mixed_swap).expect_err("mixed bag fails prepared"),
        "look",
    );
    invalid(
        &build(&mixed_swap).expect_err("mixed bag fails build"),
        "look",
    );
    let stage_a = retain_parameters(&base, &INTEGRATED_COLOR_STAGE_A_PARAMETER_IDS);
    invalid(&validate_prepared(&stage_a).unwrap_err(), "look");
    // Extra keys are rejected by the exact-prefix gate and named as unexpected.
    let extra = with_named_key(&base, "bogus", float(0.0));
    let error = integrated_color_grade_from_node(&extra, tt(0), WS)
        .expect_err("extra key must fail direct reading");
    match error {
        IntegratedColorError::InvalidBag { reason } => {
            assert!(reason.contains("bogus"), "{reason}");
        }
        other => panic!("extra key expected InvalidBag, got {other:?}"),
    }
    let error = validate_prepared(&extra).expect_err("extra key must fail prepared");
    invalid(&error, "bogus");
    let error = build(&extra).expect_err("extra key must fail graph build");
    invalid(&error, "bogus");
    // A stale key added to a 13-key Stage A bag is also rejected as a mixed
    // bag: it never falls back or back-fills a Stage B/C tail.
    let stage_a_with_stale = with_named_key(&stage_a, "input_lut_strength", float(0.0));
    let prepared =
        validate_prepared(&stage_a_with_stale).expect_err("Stage A + stale key must fail prepared");
    invalid(&prepared, "input_lut_strength");
    invalid(&prepared, "look");
    invalid(&prepared, "hsl_set_color");

    // Duplicate parameter identities fail the author-state gate and name the
    // duplicated parameter via the authored validation bridge.
    let duplicate = with_duplicate_identity(&base);
    assert!(matches!(
        integrated_color_grade_from_node(&duplicate, tt(0), WS),
        Err(IntegratedColorError::InvalidBag { .. })
    ));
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
        "look_intensity",
        "faded_film",
        "creative_sharpen",
        "vibrance",
        "creative_saturation",
        "tint_balance",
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
    assert_eq!(float_parameters.len(), 28);
    for parameter in float_parameters {
        let wrong = replace(&base, parameter, serde_json::json!({"Bool": true}));
        assert_bad_bag(
            &wrong,
            IntegratedColorError::WrongType { parameter },
            parameter,
            &format!("wrong type {parameter}"),
        );
    }
    for parameter in ["high_dynamic_range", "hsl_show_mask", "hsl_invert_mask"] {
        let bool_wrong = replace(&base, parameter, serde_json::json!({"Float": 1.0}));
        assert_bad_bag(
            &bool_wrong,
            IntegratedColorError::WrongType { parameter },
            parameter,
            &format!("wrong type {parameter}"),
        );
    }
    for parameter in [
        "white_balance",
        "hsl_set_color",
        "hsl_add_color",
        "hsl_remove_color",
    ] {
        let color_wrong = replace(&base, parameter, serde_json::json!({"Float": 0.5}));
        assert_bad_bag(
            &color_wrong,
            IntegratedColorError::WrongType { parameter },
            parameter,
            &format!("wrong type {parameter}"),
        );
    }
    let look_wrong = replace(&base, "look", serde_json::json!({"Float": 1.0}));
    assert_bad_bag(
        &look_wrong,
        IntegratedColorError::WrongType { parameter: "look" },
        "look",
        "wrong type look",
    );
    let unknown_look = replace(&base, "look", serde_json::json!({"Enum": "adobe_noir"}));
    assert_eq!(
        integrated_color_grade_from_node(&unknown_look, tt(0), WS),
        Err(IntegratedColorError::InvalidOption {
            parameter: "look",
            value: "adobe_noir".to_owned()
        }),
        "unknown Look option must fail closed naming the key"
    );
    let prepared = validate_prepared(&unknown_look).expect_err("unknown look fails prepared");
    invalid(&prepared, "look");
    invalid(&prepared, "adobe_noir");
    let built = build(&unknown_look).expect_err("unknown look fails build");
    invalid(&built, "look");
    invalid(&built, "adobe_noir");

    // Non-finite numbers fail closed, naming the parameter, for every numeric
    // row and for each Color channel (including the ignored alpha).
    for parameter in float_parameters {
        for raw in [1.0e39_f64, -1.0e39_f64] {
            let nonfinite = replace(&base, parameter, serde_json::json!({"Float": raw}));
            assert_bad_bag(
                &nonfinite,
                IntegratedColorError::NonFinite { parameter },
                parameter,
                &format!("non-finite {parameter}"),
            );
        }
    }
    for parameter in [
        "white_balance",
        "hsl_set_color",
        "hsl_add_color",
        "hsl_remove_color",
    ] {
        for channel in ["r", "g", "b", "a"] {
            for raw in [1.0e39_f64, -1.0e39_f64] {
                let mut value =
                    serde_json::json!({"Color": {"r": 0.9, "g": 0.85, "b": 0.75, "a": 1.0}});
                value["Color"][channel] = serde_json::json!(raw);
                let nonfinite = replace(&base, parameter, value);
                assert_bad_bag(
                    &nonfinite,
                    IntegratedColorError::NonFinite { parameter },
                    parameter,
                    &format!("non-finite {parameter} {channel}"),
                );
            }
        }
    }

    // Out-of-range finite numbers fail closed with the parameter named.
    let out_of_range: Vec<(&'static str, f64)> = vec![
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
        ("look_intensity", -0.1),
        ("look_intensity", 200.1),
        ("faded_film", -0.1),
        ("faded_film", 150.1),
        ("creative_sharpen", -100.1),
        ("creative_sharpen", 100.1),
        ("vibrance", -100.1),
        ("vibrance", 100.1),
        ("creative_saturation", -0.1),
        ("creative_saturation", 300.1),
        ("tint_balance", -150.1),
        ("tint_balance", 150.1),
        ("hsl_denoise", -0.1),
        ("hsl_denoise", 100.1),
        ("hsl_blur", -0.1),
        ("hsl_blur", 1000.1),
        ("hsl_correction_temperature", -300.1),
        ("hsl_correction_temperature", 300.1),
        ("hsl_correction_tint", -300.1),
        ("hsl_correction_tint", 300.1),
        ("hsl_correction_contrast", -150.1),
        ("hsl_correction_contrast", 150.1),
        ("hsl_correction_sharpen", -100.1),
        ("hsl_correction_sharpen", 100.1),
        ("hsl_correction_saturation", -0.1),
        ("hsl_correction_saturation", 300.1),
        ("vignette_amount", -5.01),
        ("vignette_amount", 5.01),
        ("vignette_midpoint", -0.1),
        ("vignette_midpoint", 100.1),
        ("vignette_roundness", -100.1),
        ("vignette_roundness", 100.1),
        ("vignette_feather", -0.1),
        ("vignette_feather", 100.1),
    ];
    assert_eq!(out_of_range.len(), 57, "35 A/B + 22 C out-of-range probes");
    for &(parameter, raw) in &out_of_range {
        let out_of_range_value = replace(&base, parameter, serde_json::json!({"Float": raw}));
        assert_bad_bag(
            &out_of_range_value,
            IntegratedColorError::OutOfRange { parameter },
            parameter,
            &format!("out-of-range {parameter} {raw}"),
        );
    }
    for parameter in [
        "white_balance",
        "hsl_set_color",
        "hsl_add_color",
        "hsl_remove_color",
    ] {
        for channel in ["r", "g", "b", "a"] {
            for raw in [-0.001_f64, 1.001] {
                let mut value =
                    serde_json::json!({"Color": {"r": 0.9, "g": 0.85, "b": 0.75, "a": 1.0}});
                value["Color"][channel] = serde_json::json!(raw);
                let out_of_range_value = replace(&base, parameter, value);
                assert_bad_bag(
                    &out_of_range_value,
                    IntegratedColorError::OutOfRange { parameter },
                    parameter,
                    &format!("out-of-range {parameter} {channel} {raw}"),
                );
            }
        }
    }

    // Invalid values fail even when the affected control would be inert in the
    // identity: HDR specular while HDR is off, HDR white while HDR is off, and
    // Stage C anchors/refine/midpoint fields while their stages are inert.
    for (node, parameter, reader_error) in [
        (
            replace(
                &fresh_node(&[]),
                "hdr_specular",
                serde_json::json!({"Float": 200.0}),
            ),
            "hdr_specular",
            IntegratedColorError::OutOfRange { parameter: "hdr_specular" },
        ),
        (
            replace(
                &fresh_node(&[]),
                "basic_hdr_white",
                serde_json::json!({"Float": 50.0}),
            ),
            "basic_hdr_white",
            IntegratedColorError::OutOfRange { parameter: "basic_hdr_white" },
        ),
        (
            replace(
                &fresh_node(&[]),
                "basic_hdr_white",
                serde_json::json!({"Float": 1.0e39}),
            ),
            "basic_hdr_white",
            IntegratedColorError::NonFinite { parameter: "basic_hdr_white" },
        ),
        (
            replace(
                &fresh_node(&[]),
                "look_intensity",
                serde_json::json!({"Float": 250.0}),
            ),
            "look_intensity",
            IntegratedColorError::OutOfRange { parameter: "look_intensity" },
        ),
        (
            replace(
                &fresh_node(&[]),
                "faded_film",
                serde_json::json!({"Float": -0.1}),
            ),
            "faded_film",
            IntegratedColorError::OutOfRange { parameter: "faded_film" },
        ),
        (
            replace(
                &fresh_node(&[]),
                "look",
                serde_json::json!({"Enum": "adobe_noir"}),
            ),
            "look",
            IntegratedColorError::InvalidOption {
                parameter: "look",
                value: "adobe_noir".to_owned(),
            },
        ),
        (
            replace(
                &fresh_node(&[]),
                "hsl_blur",
                serde_json::json!({"Float": 1000.1}),
            ),
            "hsl_blur",
            IntegratedColorError::OutOfRange { parameter: "hsl_blur" },
        ),
        (
            replace(
                &fresh_node(&[]),
                "hsl_correction_contrast",
                serde_json::json!({"Float": 150.1}),
            ),
            "hsl_correction_contrast",
            IntegratedColorError::OutOfRange { parameter: "hsl_correction_contrast" },
        ),
        (
            replace(
                &fresh_node(&[]),
                "vignette_midpoint",
                serde_json::json!({"Float": 100.1}),
            ),
            "vignette_midpoint",
            IntegratedColorError::OutOfRange { parameter: "vignette_midpoint" },
        ),
        (
            replace(
                &fresh_node(&[]),
                "vignette_feather",
                serde_json::json!({"Float": -0.1}),
            ),
            "vignette_feather",
            IntegratedColorError::OutOfRange { parameter: "vignette_feather" },
        ),
        (
            replace(
                &fresh_node(&[]),
                "hsl_show_mask",
                serde_json::json!({"Float": 1.0}),
            ),
            "hsl_show_mask",
            IntegratedColorError::WrongType { parameter: "hsl_show_mask" },
        ),
    ] {
        assert_bad_bag(
            &node,
            reader_error,
            parameter,
            &format!("inert invalid {parameter}"),
        );
    }
    // Non-finite HSL anchor colours are rejected even though all anchors are
    // inactive at the fresh default and no mask consumer is active.
    let mut anchor_bad = serde_json::to_value(fresh_node(&[])).expect("serialize fresh");
    {
        let bag = anchor_bad["properties"]["properties"].as_object_mut().expect("property object");
        bag.get_mut(&path("hsl_set_color"))
            .expect("hsl_set_color path")
            .as_object_mut()
            .expect("hsl_set_color property")
            .insert(
                "static_value".into(),
                serde_json::json!({"Color": {"r": 1.0e39, "g": 0.0, "b": 0.0, "a": 1.0}}),
            );
    }
    let anchor_bad: EffectNode =
        serde_json::from_value(anchor_bad).expect("deserialize anchor-bad node");
    assert_bad_bag(
        &anchor_bad,
        IntegratedColorError::NonFinite { parameter: "hsl_set_color" },
        "hsl_set_color",
        "non-finite inert hsl_set_color",
    );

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
        bag.get_mut(&path("hsl_set_color"))
            .expect("hsl_set_color path")
            .as_object_mut()
            .expect("hsl_set_color property")
            .insert(
                "static_value".into(),
                serde_json::json!({"Color": {"r": 1.0e39, "g": 0.0, "b": 0.0, "a": 1.0}}),
            );
    }
    let multi_bad: EffectNode =
        serde_json::from_value(multi_bad_json).expect("deserialize multi-bad node");
    assert_eq!(
        integrated_color_grade_from_node(&multi_bad, tt(0), WS),
        Err(IntegratedColorError::NonFinite { parameter: "basic_hdr_white" })
    );
    let error = build(&multi_bad).expect_err("multi-bad build");
    invalid(&error, "basic_hdr_white");

    // Wrong effect type is rejected before any property is read.
    let other = EffectNode::with_defaults(EffectType::BasicCorrection);
    assert_eq!(
        integrated_color_grade_from_node(&other, tt(0), WS),
        Err(IntegratedColorError::WrongEffectType)
    );
}

#[test]
fn integrated_color_previous_mask_captions_keep_the_same_frozen_grade() {
    let current = node_from_params(&all_active_parameters());
    let mut saved = serde_json::to_value(&current).unwrap();
    for (name, label) in [("hsl_denoise", "降噪"), ("hsl_blur", "模糊")] {
        saved["properties"]["properties"][path(name)]["descriptor"]["display_name"] =
            serde_json::Value::String(label.to_owned());
    }
    let previous: EffectNode = serde_json::from_value(saved).unwrap();
    assert_eq!(
        previous.properties.property(&path("hsl_blur")).unwrap().descriptor.display_name,
        "模糊"
    );
    let graph = compile_clip_effect_graph(&[previous], &[], tt(0), WS).unwrap();
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    assert!(
        matches!(pipeline.stages(), [crate::EffectGpuStage::Spatial {
        pass: crate::EffectGpuSpatialPass::IntegratedColor { grade }, ..
    }] if grade.semantic_fingerprint() == node_grade(&current).semantic_fingerprint())
    );
}

#[test]
fn integrated_color_admits_a_float_spatial_pass_and_refuses_u8_and_point_lowering() {
    let params = all_active_parameters();
    let node = node_from_params(&params);
    let grade = node_grade(&node);
    let op = EffectRenderOp::IntegratedColor { grade };
    assert_eq!(op.estimated_cost(), 12);
    assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 2);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
        2
    );
    let pass = crate::gpu_pipeline::spatial_pass_for(&op).unwrap();
    assert_eq!(
        pass,
        crate::EffectGpuSpatialPass::IntegratedColor { grade: grade.into() }
    );
    assert_eq!(pass.name(), crate::gpu_plan::operation_name(&op));
    assert_eq!(pass.horizontal_halo(), grade.device_plan().halo());
    assert_eq!(pass.vertical_halo(), grade.device_plan().halo());
    // The declared two-RGBA-f32 reserve is fixed for the op; the spatial path
    // peaks at 2 RGBA-f32 equivalents (8 f32 planes) and every point-only path
    // allocates none (point-only 0, spatial == the declared 2).
    assert!(grade.uses_spatial_sharpen());
    assert!(grade.uses_spatial_pass());
    let point_grade = grade_with(|p| p.exposure = 0.5);
    let point_op = EffectRenderOp::IntegratedColor { grade: point_grade };
    assert!(!point_grade.uses_spatial_sharpen());
    assert!(!point_grade.uses_spatial_pass());
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&point_op),
        2
    );
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&point_op),
        2
    );

    assert_eq!(
        crate::execution::effect_render_op_name(&op),
        "integrated_color"
    );
    assert_eq!(crate::gpu_plan::operation_name(&op), "integrated_color");
    assert_eq!(
        crate::temporal_execution::render_op_name(&op),
        "integrated_color"
    );

    // No GPU point kind exists: direct lowering reaches the typed unsupported
    // blocker with the op name, never a fused point op.
    let lowered = crate::gpu_plan::lower_point_op(EffectGraphNodeId(0), &op)
        .expect_err("Integrated Color must not lower to a GPU point op");
    assert!(matches!(
        lowered,
        crate::EffectGpuPlanBlocker::UnsupportedOperation { op: "integrated_color", .. }
    ));

    // The whole grade remains one spatial stage even with both sharpen filters.
    let compiled = compile_clip_effect_graph(std::slice::from_ref(&node), &[], tt(0), WS)
        .expect("compile active Integrated Color");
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
        matches!(pipeline.stages(), [crate::EffectGpuStage::Spatial {pass: actual, ..}] if *actual == pass)
    );
    assert!(lower_effect_graph_to_gpu_plan(&compiled).is_err());
    assert!(
        apply_compiled_effect_graph(&[0u8; 4], 1, 1, &compiled, 0).is_err(),
        "the compiled U8 route refuses the Float32 op"
    );

    // Raw RGBA8 op arm refuses explicitly with the op name and
    // `requires_float32`, without touching the buffer.
    let mut u8_buffer = vec![37u8; 4];
    let u8_error = crate::adjustment::apply_render_op(&mut u8_buffer, 1, 1, &op, 0)
        .expect_err("Integrated Color must refuse RGBA8");
    match u8_error {
        crate::EffectExecutionError::InvalidRenderParameter { op, parameter } => {
            assert_eq!(op, "integrated_color");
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
                EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::IntegratedColor { .. }, .. }
                    | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::IntegratedColor { .. },
                        ..
                    }
            )
        })
        .expect("Integrated Color graph node");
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
    let op = EffectRenderOp::IntegratedColor { grade };
    let width = 7usize;
    let height = 5usize;
    let original = mixed_frame(width, height);

    // CPU graph route == frame helper == full-frame oracle, bitwise. The
    // all-active grade includes creative_sharpen plus the Stage C median/box
    // refine and local sharpen, so it is a real spatial pass and must not be
    // compared with the 1x1 per-pixel entry.
    let graph_output = run_frame(&node, &original, width as u32, height as u32, tt(0));
    let mut reference = original.clone();
    assert!(integrated_color_frame_f32(
        &mut reference,
        width,
        height,
        &grade
    ));
    assert_eq!(
        graph_output, reference,
        "graph CPU route equals the frame helper"
    );
    assert_frame_matches_oracle(
        &params,
        WS,
        &original,
        width,
        height,
        &graph_output,
        "all-active spatial graph parity",
    );
    for (index, (source, actual)) in original.iter().zip(graph_output.iter()).enumerate() {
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
    // With creative_sharpen and the Stage C spatial triggers at zero the same
    // point controls are point-only: the graph == helper == per-pixel
    // apply_pixel bitwise (anchors active, correction point-only).
    let mut point_params = params;
    point_params.creative_sharpen = 0.0;
    point_params.hsl_denoise = 0.0;
    point_params.hsl_blur = 0.0;
    point_params.hsl_correction_sharpen = 0.0;
    point_params.vignette_amount = 0.0;
    let point_grade = IntegratedColorGrade::new(point_params, WS).expect("point-only grade");
    assert!(!point_grade.uses_spatial_sharpen());
    assert!(!point_grade.uses_spatial_pass());
    let point_node = node_from_params(&point_params);
    let point_output = run_frame(&point_node, &original, width as u32, height as u32, tt(0));
    let mut point_reference = original.clone();
    assert!(integrated_color_frame_f32(
        &mut point_reference,
        width,
        height,
        &point_grade
    ));
    assert_eq!(point_output, point_reference);
    for (index, (source, actual)) in original.iter().zip(point_output.iter()).enumerate() {
        assert_eq!(
            actual.map(f32::to_bits),
            point_grade.apply_pixel(*source).map(f32::to_bits),
            "point-only pixel {index} equals grade.apply_pixel"
        );
    }
    assert_frame_matches_oracle(
        &point_params,
        WS,
        &original,
        width,
        height,
        &point_output,
        "all-active point-only graph parity",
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
    // production dispatch (the same spatial op path) and compared with the
    // full-frame oracle. Finite graph parity is covered above and below.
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
    let edge_expected = ref_frame_oracle(&params, WS, &edge_pixels, edge_pixels.len(), 1);
    for (index, (source, actual)) in edge_pixels.iter().zip(edge_output.iter()).enumerate() {
        assert_eq!(
            actual[3].to_bits(),
            source[3].to_bits(),
            "edge pixel {index} preserves its alpha bits"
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
    // RGB is processed without clamping and the alpha is preserved. With the
    // all-active spatial grade the huge overflow neighbour contributes its
    // original RGB to the 3x3 mean, so these outputs follow the full-frame
    // oracle rather than the 1x1 per-pixel helper.
    assert_eq!(edge_output[6][3].to_bits(), 0.000_001_f32.to_bits());
    for index in [6usize, 8] {
        for channel in 0..3 {
            assert_close(
                edge_output[index][channel],
                edge_expected[index][channel],
                &format!("spatial edge pixel {index} channel {channel} oracle"),
            );
        }
        assert!(
            edge_output[index][..3].iter().all(|value| value.is_finite()),
            "spatial edge pixel {index} stays finite"
        );
    }
    assert!(
        edge_output[6][0] < 0.0,
        "huge neighbour pulls the sharpened centre negative"
    );

    // Frame helper geometry failures return false without mutating the buffer.
    let mut untouched = vec![[0.3_f32, 0.2, 0.1, 1.0]; 5];
    let before = untouched.clone();
    assert!(!integrated_color_frame_f32(&mut untouched, 0, 5, &grade));
    assert!(!integrated_color_frame_f32(&mut untouched, 5, 0, &grade));
    assert!(!integrated_color_frame_f32(&mut untouched, 3, 2, &grade));
    assert!(!integrated_color_frame_f32(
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
        apply_integrated_color_rgba_f32_controlled(&mut small, 3, 2, &grade, &mut infallible),
        Err(IntegratedColorExecutionError::FrameTooSmall { expected: 6, actual: 5 })
    );
    assert_eq!(
        apply_integrated_color_rgba_f32_controlled(
            &mut small,
            usize::MAX,
            2,
            &grade,
            &mut infallible
        ),
        Err(IntegratedColorExecutionError::ExtentOverflow)
    );
    assert!(
        apply_integrated_color_rgba_f32_controlled(&mut small, 0, 2, &grade, &mut infallible)
            .is_ok()
    );

    // Cancellation checkpoint propagation through the direct spatial helper:
    // entry, scratch-fill chunk 1, scratch-fill chunk 2 (cancel) for 5000
    // pixels.
    let large = vec![[0.8_f32, 0.2, 0.1, 1.0]; 5_000];
    let mut cancelled = large.clone();
    let mut calls = 0usize;
    let result =
        apply_integrated_color_rgba_f32_controlled(&mut cancelled, 100, 50, &grade, &mut || {
            calls += 1;
            if calls >= 3 {
                Err("cancel")
            } else {
                Ok(())
            }
        });
    assert_eq!(
        result,
        Err(IntegratedColorExecutionError::Checkpoint("cancel"))
    );
    assert_eq!(
        calls, 3,
        "entry + one scratch-fill 4096 chunk + cancelled second scratch chunk"
    );
    // A non-cancelled all-active spatial run equals the frame helper and polls
    // 18 checkpoints: entry + eight two-chunk passes (B before, B pre, raw mask,
    // median, blur h, blur v, q, output) + final.
    let mut controlled = large.clone();
    let mut calls = 0usize;
    apply_integrated_color_rgba_f32_controlled(&mut controlled, 100, 50, &grade, &mut || {
        calls += 1;
        Ok::<(), &'static str>(())
    })
    .expect("non-cancelled controlled run");
    assert_eq!(
        calls, 18,
        "all-active spatial: entry + eight two-chunk passes + final"
    );
    let mut helper = large.clone();
    assert!(integrated_color_frame_f32(&mut helper, 100, 50, &grade));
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
    assert!(
        result.is_err(),
        "third dispatch checkpoint cancels the second scratch chunk"
    );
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
    assert_eq!(dispatched_calls, 18, "spatial dispatch checkpoint cadence");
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
    for parameter in INTEGRATED_COLOR_PARAMETER_IDS {
        assert_eq!(
            id(parameter).as_str(),
            format!("mondrian.effect.builtin.integrated_color.{parameter}")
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
        assert_ne!(definition.key(), "builtin.integrated_color");
        let sibling = EffectNode::with_defaults(other.clone());
        for parameter in INTEGRATED_COLOR_PARAMETER_IDS {
            assert!(
                sibling
                    .properties
                    .iter()
                    .all(|(_, property)| property.descriptor.parameter_id() != &id(parameter)),
                "{other:?} must not share the Integrated Color parameter id {parameter}"
            );
            if let Some(row) = sibling.properties.property(&other.property_path(parameter)) {
                // Bare workbook key names such as `exposure`, `temperature` and
                // `contrast` legitimately exist in sibling effects, but their
                // definition-stable ids and message ids remain namespaced and
                // distinct from COL-01's.
                assert_ne!(row.descriptor.parameter_id(), &id(parameter));
                assert_ne!(
                    row.descriptor.schema.message_id,
                    format!("mondrian.effect.builtin.integrated_color.{parameter}.label")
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

    // Fresh siblings never emit a IntegratedColor op.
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
                        op: EffectRenderOp::IntegratedColor { .. },
                        ..
                    } | EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::IntegratedColor { .. },
                        ..
                    }
                ))
                .count(),
            0,
            "sibling {other:?} must not emit a Integrated Color op"
        );
    }
}

#[test]
fn full_color_layout_preserves_placement_pixels_and_rejects_truncated_snapshots() {
    let pixels = mixed_frame(7, 5);
    let fresh = fresh_node(&[]);
    assert!(node_grade(&fresh).is_identity());
    assert_eq!(integrated_op_count(&build(&fresh).unwrap()), 0);
    let active = fresh_node(&[
        ("contrast", float(40.0)),
        ("temperature", float(15.0)),
        ("exposure", float(0.5)),
        ("basic_saturation", float(80.0)),
    ]);
    let active_b_source = fresh_node(&[
        ("contrast", float(40.0)),
        ("temperature", float(15.0)),
        ("exposure", float(0.5)),
        ("basic_saturation", float(80.0)),
        ("creative_sharpen", float(30.0)),
        ("vibrance", float(20.0)),
        ("look", PropertyValue::Enum("warm_film".to_owned())),
        ("look_intensity", float(70.0)),
    ]);
    for original in [&fresh, &active, &active_b_source] {
        let mut placed = original.clone();
        placed.instantiate_for_clip("Color".to_owned());
        let encoded = serde_json::to_vec(&placed).unwrap();
        let reopened: EffectNode = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(reopened, placed);
        validate_prepared(&reopened).unwrap();
        let grade = node_grade(original);
        assert_eq!(node_grade(&reopened), grade);
        assert_eq!(signature(&reopened), signature(original));
        let output = run_frame(&reopened, &pixels, 7, 5, tt(0));
        assert_eq!(output, run_frame(original, &pixels, 7, 5, tt(0)));
        assert_frame_matches_oracle(
            grade.parameters(),
            WS,
            &pixels,
            7,
            5,
            &output,
            "complete layout",
        );
        for count in [15, 22] {
            let mut truncated =
                retain_parameters(original, &INTEGRATED_COLOR_PARAMETER_IDS[..count]);
            truncated.instantiate_for_clip("Incomplete".to_owned());
            let encoded = serde_json::to_vec(&truncated).unwrap();
            let rejected: EffectNode = serde_json::from_slice(&encoded).unwrap();
            assert_eq!(rejected, truncated);
            let expected = INTEGRATED_COLOR_PARAMETER_IDS[count];
            invalid(&validate_prepared(&rejected).unwrap_err(), expected);
            invalid(&build(&rejected).unwrap_err(), expected);
            assert!(matches!(
                integrated_color_grade_from_node(&rejected, tt(0), WS),
                Err(IntegratedColorError::InvalidBag { .. })
            ));
        }
    }
    // A full 63-key bag is valid and edits by definition-stable id reach
    // each new control; its placement keeps the same grade and pixels.
    let mut full = active_b_source.clone();
    for (parameter, value) in [
        ("hsl_set_color", color(0.9, 0.2, 0.1, 1.0)),
        ("hsl_show_mask", PropertyValue::Bool(false)),
        ("vignette_amount", float(-0.75)),
    ] {
        full.set_static_value_by_parameter(&id(parameter), value)
            .unwrap_or_else(|error| panic!("set {parameter}: {error:?}"));
    }
    validate_prepared(&full).expect("full Stage C bag validates");
    let full_grade = node_grade(&full);
    assert_eq!(full_grade.parameters().hsl_set_color, [0.9, 0.2, 0.1, 1.0]);
    assert_eq!(full_grade.parameters().vignette_amount, -0.75);
    assert!(!full_grade.is_identity());
    let mut placed_full = full.clone();
    placed_full.instantiate_for_clip("Stage C".to_owned());
    validate_prepared(&placed_full).expect("placed Stage C bag validates");
    assert_eq!(node_grade(&placed_full), full_grade);
    assert_eq!(signature(&placed_full), signature(&full));
    let full_output = run_frame(&full, &pixels, 7, 5, tt(0));
    assert_eq!(
        run_frame(&placed_full, &pixels, 7, 5, tt(0)),
        full_output,
        "placed Stage C bag changes no pixels"
    );
    assert_frame_matches_oracle(
        full_grade.parameters(),
        WS,
        &pixels,
        7,
        5,
        &full_output,
        "full Stage C placement parity",
    );
}

#[test]
fn look_profiles_are_distinct_at_full_intensity_and_follow_the_intensity_mix() {
    let pixel = [0.55_f32, 0.38, 0.22];
    let pixel64 = pixel.map(f64::from);
    let luminance = WS.luminance_coefficients().map(f64::from);
    let default_grade = grade_with(|_| {});
    assert_eq!(
        default_grade.apply_rgb(pixel).map(f32::to_bits),
        pixel.map(f32::to_bits),
        "look none is the exact identity"
    );
    let mut outputs: Vec<[f32; 3]> = Vec::new();
    for key in INTEGRATED_COLOR_LOOK_KEYS {
        let look = IntegratedColorLook::from_key(key).expect("look key");
        let grade = grade_with(|p| p.look = look);
        let actual = grade.apply_rgb(pixel);
        if look == IntegratedColorLook::None {
            assert_eq!(actual.map(f32::to_bits), pixel.map(f32::to_bits));
            assert!(grade.is_identity());
            assert_eq!(
                integrated_op_count(
                    &build(&node_from_params(grade.parameters())).expect("identity look builds")
                ),
                0
            );
        } else {
            assert!(!grade.is_identity(), "{key} must be an effective look");
            let expected = ref_look_graded(pixel64, look, luminance)
                .unwrap_or_else(|| panic!("{key} oracle overflow"));
            for channel in 0..3 {
                assert_close(
                    actual[channel],
                    expected[channel],
                    &format!("{key} full intensity channel {channel}"),
                );
            }
            assert_ne!(
                bits3(actual),
                bits3(pixel),
                "{key} at 100 must change the pixel"
            );
        }
        assert!(
            !outputs.iter().any(|previous| bits3(*previous) == bits3(actual)),
            "{key} at full intensity must be distinct from every other look"
        );
        outputs.push(actual);
    }
    assert_eq!(outputs.len(), 8);

    // Intensity 0 with any non-none look is the exact identity and emits no op.
    for key in [
        "warm_film",
        "cool_film",
        "faded_matte",
        "bleach_bypass",
        "teal_orange",
    ] {
        let look = IntegratedColorLook::from_key(key).expect("look key");
        let params = parameters_with(|p| {
            p.look = look;
            p.look_intensity = 0.0;
        });
        let grade = IntegratedColorGrade::new(params, WS).expect("zero-intensity look grade");
        assert!(grade.is_identity(), "{key} at intensity 0 is identity");
        assert_eq!(
            grade.apply_rgb(pixel).map(f32::to_bits),
            pixel.map(f32::to_bits)
        );
        assert_eq!(
            integrated_op_count(&build(&node_from_params(&params)).expect("zero-intensity builds")),
            0,
            "{key} at intensity 0 emits no op"
        );
    }
    // Non-none look at intensity 0 with a non-neutral Stage A control still
    // equals the same Stage A control with the neutral look tail.
    let neutral_tail = grade_with(|p| p.contrast = 30.0);
    let zero_look = grade_with(|p| {
        p.contrast = 30.0;
        p.look = IntegratedColorLook::TealOrange;
        p.look_intensity = 0.0;
    });
    assert!(!neutral_tail.is_identity() && !zero_look.is_identity());
    // The inert Look choice and its zero intensity are part of the canonical
    // hash state even though they produce the same pixels as the neutral tail.
    assert_ne!(
        grade_hash_bytes(&neutral_tail),
        grade_hash_bytes(&zero_look)
    );
    assert_ne!(
        neutral_tail.semantic_fingerprint(),
        zero_look.semantic_fingerprint()
    );
    for channel in 0..3 {
        assert_eq!(
            neutral_tail.apply_rgb(pixel)[channel].to_bits(),
            zero_look.apply_rgb(pixel)[channel].to_bits()
        );
    }
    let neutral_pixels = {
        let mut frame = vec![
            [pixel[0], pixel[1], pixel[2], 1.0],
            [0.9_f32, 0.1, 0.5, 0.5],
        ];
        assert!(integrated_color_frame_f32(&mut frame, 2, 1, &neutral_tail));
        frame
    };
    let zero_pixels = {
        let mut frame = vec![
            [pixel[0], pixel[1], pixel[2], 1.0],
            [0.9_f32, 0.1, 0.5, 0.5],
        ];
        assert!(integrated_color_frame_f32(&mut frame, 2, 1, &zero_look));
        frame
    };
    assert_eq!(neutral_pixels, zero_pixels);

    // Half intensity is the linear 50% mix: x + 0.5*(graded - x).
    let warm = IntegratedColorLook::WarmFilm;
    let warm_graded = ref_look_graded(pixel64, warm, luminance).expect("warm graded");
    for (intensity, k) in [(50.0_f32, 0.5_f64), (100.0, 1.0), (200.0, 2.0)] {
        let grade = grade_with(|p| {
            p.look = warm;
            p.look_intensity = intensity;
        });
        let actual = grade.apply_rgb(pixel);
        let expected = ref_before_sharpen(grade.parameters(), WS, pixel).expect("look mix oracle");
        for channel in 0..3 {
            let manual = pixel64[channel] + k * (warm_graded[channel] - pixel64[channel]);
            assert_close(
                actual[channel],
                manual,
                &format!("warm {intensity}% manual channel {channel}"),
            );
            assert_close(
                actual[channel],
                expected[channel],
                &format!("warm {intensity}% oracle channel {channel}"),
            );
        }
    }
    // 200% extrapolates past the usual unit range without clamping.
    let extrapolate_grade = grade_with(|p| {
        p.look = IntegratedColorLook::HighContrast;
        p.look_intensity = 200.0;
    });
    let bright = [0.9_f32, 0.8, 0.7];
    let extrapolated = extrapolate_grade.apply_rgb(bright);
    let graded = ref_look_graded(
        bright.map(f64::from),
        IntegratedColorLook::HighContrast,
        luminance,
    )
    .expect("high contrast graded");
    for channel in 0..3 {
        let manual = 2.0 * graded[channel] - f64::from(bright[channel]);
        assert_close(
            extrapolated[channel],
            manual,
            &format!("high_contrast 200% extrapolation channel {channel}"),
        );
    }
    assert!(
        extrapolated.iter().any(|value| *value > 1.0),
        "200% high contrast must extrapolate past 1 without clamping: {extrapolated:?}"
    );
    assert!(
        extrapolated.iter().all(|value| value.is_finite()),
        "200% extrapolation must stay finite on this pixel"
    );
    // look none ignores intensity completely, including 200.
    let none_200 = grade_with(|p| p.look_intensity = 200.0);
    assert!(none_200.is_identity());
    assert_eq!(
        none_200.apply_rgb(pixel).map(f32::to_bits),
        pixel.map(f32::to_bits)
    );
}

#[test]
fn faded_film_endpoints_midpoint_and_neutral_skip_match_the_oracle() {
    let pixels = vec![
        [0.0_f32, 0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0, 1.0],
        [0.18, 0.18, 0.18, 0.5],
        [0.6, 0.3, 0.1, 1.0],
        [2.0, 0.5, -0.1, 0.25],
        [-0.25, 0.2, 0.4, 1.0],
    ];
    let luminance = WS.luminance_coefficients().map(f64::from);
    // Default zero is an exact skip: no op and bit-equal pixels.
    let neutral = grade_with(|p| p.contrast = 30.0);
    let with_zero_fade = grade_with(|p| {
        p.contrast = 30.0;
        p.faded_film = 0.0;
    });
    assert_eq!(neutral, with_zero_fade);
    let mut neutral_pixels = pixels.clone();
    let mut zero_pixels = pixels.clone();
    assert!(integrated_color_frame_f32(
        &mut neutral_pixels,
        pixels.len(),
        1,
        &neutral
    ));
    assert!(integrated_color_frame_f32(
        &mut zero_pixels,
        pixels.len(),
        1,
        &with_zero_fade
    ));
    assert_eq!(
        zero_pixels.iter().map(|pixel| pixel.map(f32::to_bits)).collect::<Vec<_>>(),
        neutral_pixels.iter().map(|pixel| pixel.map(f32::to_bits)).collect::<Vec<_>>()
    );
    // Full 150 endpoint: f=1, a=0.40, b=0.12, desat scale 0.75. Black lifts to
    // 0.12 and white compresses to 0.72; intermediate points and colored /
    // extended pixels match the independent oracle without clamping.
    let full = grade_with(|p| p.faded_film = 150.0);
    let mut actual_full = pixels.clone();
    assert!(integrated_color_frame_f32(
        &mut actual_full,
        pixels.len(),
        1,
        &full
    ));
    assert_frame_matches_oracle(
        full.parameters(),
        WS,
        &pixels,
        pixels.len(),
        1,
        &actual_full,
        "faded film 150",
    );
    let black_expected = ref_faded_film([0.0; 3], 150.0, luminance).unwrap();
    let white_expected = ref_faded_film([1.0; 3], 150.0, luminance).unwrap();
    for channel in 0..3 {
        assert_close(
            actual_full[0][channel],
            black_expected[channel],
            "faded film black",
        );
        assert_close(
            actual_full[1][channel],
            white_expected[channel],
            "faded film white",
        );
        assert!(
            (f64::from(actual_full[0][channel]) - 0.12).abs() <= 2.0e-4,
            "faded film black lifts to ~0.12: {:?}",
            actual_full[0]
        );
        assert!(
            (f64::from(actual_full[1][channel]) - 0.72).abs() <= 2.0e-4,
            "faded film white compresses to ~0.72: {:?}",
            actual_full[1]
        );
        assert!(
            actual_full[4][channel].is_finite(),
            "extended/negative pixels stay finite"
        );
        assert_eq!(actual_full[0][3].to_bits(), 1.0_f32.to_bits());
        assert_eq!(actual_full[2][3].to_bits(), 0.5_f32.to_bits());
    }
    assert!(actual_full[0][0] > 0.0 && actual_full[1][0] < 1.0);
    // Midpoint 75 matches the formula and lies between identity and 150.
    let mid_grade = grade_with(|p| p.faded_film = 75.0);
    let mid_expected = ref_faded_film([0.18; 3], 75.0, luminance).unwrap();
    let mut mid_actual = vec![[0.18_f32, 0.18, 0.18, 1.0]];
    assert!(integrated_color_frame_f32(
        &mut mid_actual,
        1,
        1,
        &mid_grade
    ));
    for channel in 0..3 {
        assert_close(
            mid_actual[0][channel],
            mid_expected[channel],
            "faded film 75",
        );
    }
    assert!(
        mid_actual[0][0] > 0.18 && mid_actual[0][0] < actual_full[2][0],
        "faded film midpoint lifts dark gray monotonically: {:?} vs {:?}",
        mid_actual[0],
        actual_full[2]
    );
    // Faded film also runs inside a combination after the look mix and before
    // creative sharpen/vibrance/saturation/tint balance.
    let combined = grade_with(|p| {
        p.look = IntegratedColorLook::WarmFilm;
        p.look_intensity = 80.0;
        p.faded_film = 100.0;
        p.creative_sharpen = 40.0;
        p.vibrance = 30.0;
        p.creative_saturation = 110.0;
        p.tint_balance = -20.0;
    });
    let combined_source = mixed_frame(7, 5);
    let combined_out = run_frame(
        &node_from_params(combined.parameters()),
        &combined_source,
        7,
        5,
        tt(0),
    );
    assert_frame_matches_oracle(
        combined.parameters(),
        WS,
        &combined_source,
        7,
        5,
        &combined_out,
        "faded film combined",
    );
}

#[test]
fn creative_sharpen_positive_negative_eligibility_edges_and_isolation_match_oracle() {
    // All eligible 5-pixel row with a bright centre: positive raises the bright
    // pixel and lowers its darker neighbours; negative reverses softening.
    let source = vec![
        [0.2_f32, 0.2, 0.2, 1.0],
        [0.4, 0.4, 0.4, 1.0],
        [0.8, 0.8, 0.8, 1.0],
        [0.4, 0.4, 0.4, 1.0],
        [0.2, 0.2, 0.2, 1.0],
    ];
    let positive = grade_with(|p| p.creative_sharpen = 50.0);
    let negative = grade_with(|p| p.creative_sharpen = -50.0);
    let mut positive_out = source.clone();
    let mut negative_out = source.clone();
    assert!(integrated_color_frame_f32(
        &mut positive_out,
        5,
        1,
        &positive
    ));
    assert!(integrated_color_frame_f32(
        &mut negative_out,
        5,
        1,
        &negative
    ));
    assert_frame_matches_oracle(
        positive.parameters(),
        WS,
        &source,
        5,
        1,
        &positive_out,
        "sharpen +50",
    );
    assert_frame_matches_oracle(
        negative.parameters(),
        WS,
        &source,
        5,
        1,
        &negative_out,
        "sharpen -50",
    );
    assert!(
        positive_out[2][0] > 0.8,
        "positive sharpens the bright centre"
    );
    assert!(positive_out[0][0] < 0.2, "positive darkens the dark edge");
    assert!(
        negative_out[2][0] < 0.8,
        "negative softens the bright centre"
    );
    assert!(negative_out[0][0] > 0.2, "negative lifts the dark edge");
    for (before, after) in source.iter().zip(positive_out.iter()) {
        assert_eq!(after[3].to_bits(), before[3].to_bits());
    }
    // Default 0 skip: no op and bit-equal pixels even when other Stage B
    // controls are active.
    let without_sharpen = grade_with(|p| p.vibrance = 40.0);
    let zero_sharpen = grade_with(|p| {
        p.vibrance = 40.0;
        p.creative_sharpen = 0.0;
    });
    assert_eq!(without_sharpen, zero_sharpen);
    let mut without_out = source.clone();
    let mut zero_out = source.clone();
    assert!(integrated_color_frame_f32(
        &mut without_out,
        5,
        1,
        &without_sharpen
    ));
    assert!(integrated_color_frame_f32(
        &mut zero_out,
        5,
        1,
        &zero_sharpen
    ));
    assert_eq!(without_out, zero_out);
    assert_eq!(
        integrated_op_count(&build(&node_from_params(zero_sharpen.parameters())).unwrap()),
        1
    );

    // 3x3 eligibility and edge handling: ineligible (alpha 0 / non-finite)
    // neighbours neither seed the mean nor change; the in-bounds window uses
    // fewer neighbours at edges; a lone eligible pixel has mean == itself.
    let width = 3usize;
    let height = 3usize;
    let mut grid = vec![[0.4_f32, 0.4, 0.4, 1.0]; width * height];
    grid[4] = [0.9, 0.9, 0.9, 1.0]; // bright eligible centre
    grid[1] = [0.95, 0.95, 0.95, 0.0]; // hidden bright top neighbour
    grid[3] = [f32::NAN, 0.2, 0.2, 1.0]; // non-finite left neighbour
    grid[5] = [0.95, 0.95, 0.95, -0.25]; // negative-alpha right neighbour
    let mut grid_out = grid.clone();
    assert!(integrated_color_frame_f32(
        &mut grid_out,
        width,
        height,
        &positive
    ));
    // The oracle marks non-finite pixels ineligible and returns originals.
    assert_eq!(bits4(grid_out[3]), bits4(grid[3]));
    assert_eq!(bits4(grid_out[1]), bits4(grid[1]));
    assert_eq!(bits4(grid_out[5]), bits4(grid[5]));
    let expected = ref_frame_oracle(positive.parameters(), WS, &grid, width, height);
    for index in [0usize, 2, 4, 6, 7, 8] {
        for channel in 0..3 {
            assert_close(
                grid_out[index][channel],
                expected[index][channel],
                &format!("3x3 sharpen eligible pixel {index} channel {channel}"),
            );
        }
        assert_eq!(grid_out[index][3].to_bits(), grid[index][3].to_bits());
    }
    // The hidden neighbour at index 1, the NaN left pixel and the negative
    // alpha right pixel are all excluded, so the centre mean covers exactly
    // its own 0.9 plus the five eligible 0.4 pixels at indices 0, 2, 6, 7, 8,
    // not a mean polluted by 0.95 or NaN.
    let expected_centre = 0.9_f32 + 0.5 * (0.9 - (0.9 + 5.0 * 0.4) / 6.0);
    assert!((grid_out[4][0] - expected_centre).abs() <= 2.0e-5);
    // Isolated eligible centre: no eligible neighbour except itself, so mean=x
    // and creative sharpen is the identity (not a fabricated brightening).
    let isolated = vec![
        [0.9_f32, 0.2, 0.1, 0.0],
        [0.4, 0.4, 0.4, 1.0],
        [0.9, 0.2, 0.1, f32::NAN],
    ];
    let mut isolated_out = isolated.clone();
    assert!(integrated_color_frame_f32(
        &mut isolated_out,
        3,
        1,
        &positive
    ));
    assert_eq!(bits4(isolated_out[1]), bits4(isolated[1]));
    assert_eq!(bits4(isolated_out[0]), bits4(isolated[0]));
    assert_eq!(bits4(isolated_out[2]), bits4(isolated[2]));
    // Edge pixels use the in-bounds part of the window; compare with a manual
    // 3x1 sharpening on the left edge.
    let edge_source = vec![
        [0.2_f32, 0.2, 0.2, 1.0],
        [0.8, 0.8, 0.8, 1.0],
        [0.2, 0.2, 0.2, 1.0],
    ];
    let mut edge_out = edge_source.clone();
    assert!(integrated_color_frame_f32(&mut edge_out, 3, 1, &positive));
    let left_mean = (0.2_f32 + 0.8) / 2.0;
    assert!((edge_out[0][0] - (0.2_f32 + 0.5 * (0.2 - left_mean))).abs() <= 2.0e-6);
    // A 1x1 frame has only the centre: mean == x, so sharpen is identity.
    let one = vec![[0.6_f32, 0.3, 0.2, 1.0]];
    let mut one_out = one.clone();
    assert!(integrated_color_frame_f32(&mut one_out, 1, 1, &positive));
    assert_eq!(bits4(one_out[0]), bits4(one[0]));
    assert_eq!(bits4(positive.apply_pixel(one[0])), bits4(one[0]));
}

#[test]
fn vibrance_and_creative_saturation_weight_low_saturation_and_match_the_oracle() {
    let pure_red = [1.0_f32, 0.0, 0.0, 1.0];
    let muted = [0.48_f32, 0.42, 0.36, 1.0];
    let colored = [0.6_f32, 0.3, 0.1, 1.0];
    let extended = [1.6_f32, 0.2, -0.05, 0.5];
    let pixels = vec![pure_red, muted, colored, extended];
    // Default vibrance 0 / saturation 100 is an exact skip, including when
    // other Stage B controls are active.
    let other = grade_with(|p| p.faded_film = 20.0);
    let with_defaults = grade_with(|p| {
        p.faded_film = 20.0;
        p.vibrance = 0.0;
        p.creative_saturation = 100.0;
    });
    assert_eq!(other, with_defaults);
    let mut other_out = pixels.clone();
    let mut defaults_out = pixels.clone();
    assert!(integrated_color_frame_f32(
        &mut other_out,
        pixels.len(),
        1,
        &other
    ));
    assert!(integrated_color_frame_f32(
        &mut defaults_out,
        pixels.len(),
        1,
        &with_defaults
    ));
    assert_eq!(other_out, defaults_out);
    let neutral = grade_with(|_| {});
    assert!(neutral.is_identity());
    assert_eq!(bits4(neutral.apply_pixel(pure_red)), bits4(pure_red));

    // Vibrance +100 affects muted (low-HSV-saturation) pixels much more than a
    // fully saturated pure red, whose weight w=(1-s)^2 is zero.
    let vibrance = grade_with(|p| p.vibrance = 100.0);
    let mut vibrance_out = pixels.clone();
    assert!(integrated_color_frame_f32(
        &mut vibrance_out,
        pixels.len(),
        1,
        &vibrance
    ));
    assert_frame_matches_oracle(
        vibrance.parameters(),
        WS,
        &pixels,
        pixels.len(),
        1,
        &vibrance_out,
        "vibrance +100",
    );
    for channel in 0..3 {
        assert_close(
            vibrance_out[0][channel],
            f64::from(pure_red[channel]),
            &format!("vibrance must not move fully saturated pure red channel {channel}"),
        );
    }
    assert_eq!(
        vibrance_out[0].map(f32::to_bits),
        pure_red.map(f32::to_bits),
        "weight zero on full-HSV-saturation red is an exact no-op"
    );
    let muted_before_chroma = f64::from(muted[0]) - f64::from(muted[2]);
    let muted_after_chroma = f64::from(vibrance_out[1][0]) - f64::from(vibrance_out[1][2]);
    assert!(
        muted_after_chroma > muted_before_chroma * 1.2,
        "vibrance must visibly amplify low-saturation chroma: {muted_after_chroma} vs {muted_before_chroma}"
    );
    assert!(
        vibrance_out[1][0] != vibrance_out[1][1],
        "low-saturation colour stays coloured"
    );

    // Saturation 0 -> working-space luminance gray; 100 -> exact neutral; 300
    // -> 3x chroma with no implicit clamp.
    let gray_grade = grade_with(|p| p.creative_saturation = 0.0);
    let mut gray_out = pixels.clone();
    assert!(integrated_color_frame_f32(
        &mut gray_out,
        pixels.len(),
        1,
        &gray_grade
    ));
    assert_frame_matches_oracle(
        gray_grade.parameters(),
        WS,
        &pixels,
        pixels.len(),
        1,
        &gray_out,
        "creative saturation 0",
    );
    for (index, source) in pixels.iter().enumerate() {
        let l = WS.luminance_coefficients().map(f64::from);
        let y =
            f64::from(source[0]) * l[0] + f64::from(source[1]) * l[1] + f64::from(source[2]) * l[2];
        for (channel, actual) in gray_out[index].iter().take(3).enumerate() {
            assert_close(
                *actual,
                y,
                &format!("sat 0 pixel {index} channel {channel} gray"),
            );
        }
    }
    let neutral_sat100 = grade_with(|p| {
        p.vibrance = 0.0;
        p.creative_saturation = 100.0;
    });
    assert!(neutral_sat100.is_identity());
    let triple = grade_with(|p| p.creative_saturation = 300.0);
    let mut triple_out = pixels.clone();
    assert!(integrated_color_frame_f32(
        &mut triple_out,
        pixels.len(),
        1,
        &triple
    ));
    assert_frame_matches_oracle(
        triple.parameters(),
        WS,
        &pixels,
        pixels.len(),
        1,
        &triple_out,
        "creative saturation 300",
    );
    for channel in 0..3 {
        let l = WS.luminance_coefficients().map(f64::from);
        let y = f64::from(colored[0]) * l[0]
            + f64::from(colored[1]) * l[1]
            + f64::from(colored[2]) * l[2];
        assert_close(
            triple_out[2][channel],
            y + (f64::from(colored[channel]) - y) * 3.0,
            &format!("sat 300 colored channel {channel}"),
        );
    }
    assert!(
        triple_out[2][2] < 0.0 && triple_out[2][0] > 1.0,
        "300% chroma is not clamped"
    );
    // Combined vibrance + saturation uses the same weight and multiplier:
    // mult = (1 + vibrance/100 * w) * (creative_saturation/100).
    let combined = grade_with(|p| {
        p.vibrance = 60.0;
        p.creative_saturation = 140.0;
    });
    let mut combined_out = pixels.clone();
    assert!(integrated_color_frame_f32(
        &mut combined_out,
        pixels.len(),
        1,
        &combined
    ));
    assert_frame_matches_oracle(
        combined.parameters(),
        WS,
        &pixels,
        pixels.len(),
        1,
        &combined_out,
        "vibrance+sat combined",
    );
    // Saturation 50 alone halves chroma toward luma.
    let half = grade_with(|p| p.creative_saturation = 50.0);
    let half_out = half.apply_rgb([colored[0], colored[1], colored[2]]);
    let l = WS.luminance_coefficients().map(f64::from);
    let y =
        f64::from(colored[0]) * l[0] + f64::from(colored[1]) * l[1] + f64::from(colored[2]) * l[2];
    for channel in 0..3 {
        assert_close(
            half_out[channel],
            y + (f64::from(colored[channel]) - y) * 0.5,
            "sat 50",
        );
    }
}

#[test]
fn tint_balance_positive_magenta_negative_green_endpoints_and_oracle() {
    let base = [0.5_f32, 0.4, 0.3];
    let default_grade = grade_with(|_| {});
    assert!(default_grade.is_identity());
    assert_eq!(
        default_grade.apply_rgb(base).map(f32::to_bits),
        base.map(f32::to_bits)
    );
    let magenta = grade_with(|p| p.tint_balance = 150.0);
    let green = grade_with(|p| p.tint_balance = -150.0);
    let magenta_out = magenta.apply_rgb(base);
    let green_out = green.apply_rgb(base);
    // +150: u=1 -> r,b * 2^0.25, g * 2^-0.5.
    assert_close(
        magenta_out[0],
        f64::from(base[0]) * 2.0_f64.powf(0.25),
        "tint +150 red",
    );
    assert_close(
        magenta_out[1],
        f64::from(base[1]) * 2.0_f64.powf(-0.5),
        "tint +150 green",
    );
    assert_close(
        magenta_out[2],
        f64::from(base[2]) * 2.0_f64.powf(0.25),
        "tint +150 blue",
    );
    assert!(
        magenta_out[0] > base[0] && magenta_out[2] > base[2] && magenta_out[1] < base[1],
        "positive tint balance is magenta"
    );
    // -150: u=-1 -> r,b * 2^-0.25, g * 2^0.5.
    assert_close(
        green_out[0],
        f64::from(base[0]) * 2.0_f64.powf(-0.25),
        "tint -150 red",
    );
    assert_close(
        green_out[1],
        f64::from(base[1]) * 2.0_f64.powf(0.5),
        "tint -150 green",
    );
    assert_close(
        green_out[2],
        f64::from(base[2]) * 2.0_f64.powf(-0.25),
        "tint -150 blue",
    );
    assert!(
        green_out[0] < base[0] && green_out[2] < base[2] && green_out[1] > base[1],
        "negative tint balance is green"
    );
    // Midpoint 50 and extended/negative inputs follow the same gains and are
    // never clamped.
    let pixels = vec![
        [base[0], base[1], base[2], 1.0],
        [2.0, 0.5, -0.1, 0.25],
        [0.0, 0.0, 0.0, 1.0],
        [0.9, 0.2, 0.8, 0.5],
    ];
    for (name, grade, tint) in [
        ("tint +150", &magenta, 150.0_f64),
        ("tint -150", &green, -150.0_f64),
        ("tint +50", &grade_with(|p| p.tint_balance = 50.0), 50.0_f64),
        (
            "tint -80",
            &grade_with(|p| p.tint_balance = -80.0),
            -80.0_f64,
        ),
    ] {
        let mut frame = pixels.clone();
        assert!(integrated_color_frame_f32(
            &mut frame,
            pixels.len(),
            1,
            grade
        ));
        assert_frame_matches_oracle(
            grade.parameters(),
            WS,
            &pixels,
            pixels.len(),
            1,
            &frame,
            name,
        );
        let u = tint / 150.0;
        let expected = [
            f64::from(base[0]) * 2.0_f64.powf(0.25 * u),
            f64::from(base[1]) * 2.0_f64.powf(-0.5 * u),
            f64::from(base[2]) * 2.0_f64.powf(0.25 * u),
        ];
        if name != "tint +150" && name != "tint -150" {
            let out = grade.apply_rgb(base);
            for channel in 0..3 {
                assert_close(
                    out[channel],
                    expected[channel],
                    &format!("{name} channel {channel}"),
                );
            }
        }
    }
    let extended = magenta.apply_rgb([2.0, 0.5, -0.1]);
    assert!(
        extended[0] > 2.0,
        "positive tint balance does not clamp extended red"
    );
    assert!(
        extended[1] < 0.5 && extended[2] > -0.2,
        "same gains apply to negative blue / low green"
    );
    // Tint balance is last: combining it with vibrance/saturation matches the
    // composite oracle.
    let combined = grade_with(|p| {
        p.vibrance = 40.0;
        p.creative_saturation = 120.0;
        p.tint_balance = 60.0;
    });
    assert_frame_matches_oracle(
        combined.parameters(),
        WS,
        &pixels,
        pixels.len(),
        1,
        &{
            let mut frame = pixels.clone();
            assert!(integrated_color_frame_f32(
                &mut frame,
                pixels.len(),
                1,
                &combined
            ));
            frame
        },
        "tint balance combined with vibrance/saturation",
    );
}

#[test]
fn stage_b_pipeline_order_matches_the_oracle_and_reversed_orders_differ() {
    // 1. Stage A's basic saturation runs before the Look stage. The design
    // order matches the oracle; a look-before-basic-saturation alternative
    // produces a measurably different pixel.
    let pixel = [0.6_f32, 0.3, 0.1];
    let p = parameters_with(|p| {
        p.basic_saturation = 50.0;
        p.look = IntegratedColorLook::WarmFilm;
        p.look_intensity = 100.0;
    });
    let grade = IntegratedColorGrade::new(p, WS).expect("order grade");
    let actual = grade.apply_rgb(pixel);
    let expected = ref_before_sharpen(&p, WS, pixel).expect("design order oracle");
    for channel in 0..3 {
        assert_close(
            actual[channel],
            expected[channel],
            &format!("basic-sat-then-look channel {channel}"),
        );
    }
    let luminance = WS.luminance_coefficients().map(f64::from);
    let look_first = ref_look_graded(
        pixel.map(f64::from),
        IntegratedColorLook::WarmFilm,
        luminance,
    )
    .expect("look-first graded");
    let y_look_first =
        look_first[0] * luminance[0] + look_first[1] * luminance[1] + look_first[2] * luminance[2];
    let look_then_sat = [
        y_look_first + (look_first[0] - y_look_first) * 0.5,
        y_look_first + (look_first[1] - y_look_first) * 0.5,
        y_look_first + (look_first[2] - y_look_first) * 0.5,
    ];
    let difference = (0..3)
        .map(|channel| (f64::from(actual[channel]) - look_then_sat[channel]).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        difference > 1.0e-3,
        "look-before-basic-saturation would differ by {difference}; design order must match the oracle"
    );

    // 2. Creative sharpen runs after faded film and before vibrance +
    // saturation. Compare the design order with an alternative that applies
    // vibrance + saturation before the 3x3 sharpen.
    let p2 = parameters_with(|p| {
        p.creative_sharpen = 100.0;
        p.vibrance = 80.0;
        p.creative_saturation = 160.0;
        p.tint_balance = 30.0;
    });
    let grade2 = IntegratedColorGrade::new(p2, WS).expect("sharpen/vibrance order grade");
    let frame = vec![
        [0.2_f32, 0.1, 0.05, 1.0],
        [0.8, 0.4, 0.2, 1.0],
        [0.3, 0.1, 0.05, 1.0],
    ];
    let mut actual_frame = frame.clone();
    assert!(integrated_color_frame_f32(&mut actual_frame, 3, 1, &grade2));
    assert_frame_matches_oracle(
        &p2,
        WS,
        &frame,
        3,
        1,
        &actual_frame,
        "sharpen-then-vibrance design order",
    );
    let pre: Vec<[f64; 3]> = frame
        .iter()
        .map(|pixel| {
            [
                f64::from(pixel[0]),
                f64::from(pixel[1]),
                f64::from(pixel[2]),
            ]
        })
        .collect();
    let alt_mid: Vec<[f64; 3]> = pre
        .iter()
        .map(|rgb| {
            ref_vibrance_saturation(*rgb, 80.0, 160.0, luminance)
                .expect("alternative vibrance first")
        })
        .collect();
    let alt_mean = [
        (alt_mid[0][0] + alt_mid[1][0] + alt_mid[2][0]) / 3.0,
        (alt_mid[0][1] + alt_mid[1][1] + alt_mid[2][1]) / 3.0,
        (alt_mid[0][2] + alt_mid[1][2] + alt_mid[2][2]) / 3.0,
    ];
    let alt_sharpened = [
        alt_mid[1][0] + (alt_mid[1][0] - alt_mean[0]),
        alt_mid[1][1] + (alt_mid[1][1] - alt_mean[1]),
        alt_mid[1][2] + (alt_mid[1][2] - alt_mean[2]),
    ];
    let alt_tinted = ref_tint_balance(alt_sharpened, 30.0).expect("alternative tint");
    let alternative_difference = (0..3)
        .map(|channel| (f64::from(actual_frame[1][channel]) - alt_tinted[channel]).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        alternative_difference > 1.0e-4,
        "vibrance-before-sharpen would differ by {alternative_difference}; design order must match the oracle"
    );

    // 3. Tint balance is last, after vibrance + saturation (already checked by
    // the combined oracle); the full all-active grade with every stage in the
    // fixed A -> look -> faded -> sharpen -> vibrance/sat -> tint order is
    // covered by `all_controls_combined_follow_the_fixed_pipeline_order...`.
    let full = grade_with(|p| {
        p.look = IntegratedColorLook::TealOrange;
        p.look_intensity = 130.0;
        p.faded_film = 25.0;
        p.creative_sharpen = 45.0;
        p.vibrance = 35.0;
        p.creative_saturation = 115.0;
        p.tint_balance = -20.0;
    });
    assert_frame_matches_oracle(
        full.parameters(),
        WS,
        &frame,
        3,
        1,
        &{
            let mut out = frame.clone();
            assert!(integrated_color_frame_f32(&mut out, 3, 1, &full));
            out
        },
        "all Stage B stages in fixed order",
    );
}

#[test]
fn stage_b_alpha_nonfinite_eligibility_and_intermediate_overflow_fail_closed() {
    // A full Stage B combination exercised through raw Float32 dispatch on a
    // 4x2 frame with zero/negative/non-finite alpha and non-finite RGB.
    let params = parameters_with(|p| {
        p.look = IntegratedColorLook::WarmFilm;
        p.look_intensity = 150.0;
        p.faded_film = 40.0;
        p.creative_sharpen = 60.0;
        p.vibrance = 50.0;
        p.creative_saturation = 150.0;
        p.tint_balance = 50.0;
    });
    let grade = IntegratedColorGrade::new(params, WS).expect("Stage B active grade");
    assert!(grade.uses_spatial_sharpen());
    let const_width = 4usize;
    let const_height = 2usize;
    let frame = vec![
        [0.6_f32, 0.3, 0.1, 1.0],
        [0.5, 0.6, 0.2, 0.000_001],
        [0.8, 0.2, 0.1, 0.0],
        [0.7, 0.4, 0.2, 0.5],
        [f32::NAN, 0.2, 0.3, 1.0],
        [0.2, f32::INFINITY, 0.3, 1.0],
        [0.2, 0.3, f32::NEG_INFINITY, 1.0],
        [0.8, 0.2, 0.1, f32::NAN],
    ];
    let op = EffectRenderOp::IntegratedColor { grade };
    let mut output = frame.clone();
    let supported = crate::adjustment::apply_render_op_f32_controlled(
        &mut output,
        const_width as u32,
        const_height as u32,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut || Ok::<(), &'static str>(()),
    )
    .expect("raw Stage B edge run");
    assert!(supported);
    for index in [2usize, 4, 5, 6, 7] {
        assert_eq!(
            output[index].map(f32::to_bits),
            frame[index].map(f32::to_bits),
            "ineligible/non-finite pixel {index} must be returned bit-for-bit"
        );
    }
    for index in [0usize, 1, 3] {
        assert_eq!(
            output[index][3].to_bits(),
            frame[index][3].to_bits(),
            "alpha {index}"
        );
        assert!(output[index][3] > 0.0);
    }
    assert_ne!(
        output[0].map(f32::to_bits),
        frame[0].map(f32::to_bits),
        "eligible pixel 0 is processed"
    );
    assert_ne!(
        output[1].map(f32::to_bits),
        frame[1].map(f32::to_bits),
        "tiny positive alpha pixel 1 is eligible and processed"
    );
    let expected = ref_frame_oracle(&params, WS, &frame, const_width, const_height);
    for index in [0usize, 1, 3] {
        for channel in 0..3 {
            assert_close(
                output[index][channel],
                expected[index][channel],
                &format!("Stage B eligible edge pixel {index} channel {channel}"),
            );
        }
    }
    // Hidden alpha-0 bright RGB and non-finite neighbours never seed a mean:
    // the full-frame oracle models eligibility identically and matches (the
    // eligible-pixel comparisons above would drift if any hidden value were
    // aggregated).

    // Intermediate overflow in each Stage B primitive restores the original
    // pixel bits (never publishes inf/NaN or a half-processed value).
    let huge = [3.0e38_f32, 2.0e38, 1.0e38];
    let huge_pixel = [huge[0], huge[1], huge[2], 1.0];
    let neighbor = [0.3_f32, 0.2, 0.1, 1.0];
    for (name, grade) in [
        (
            "look 200% overflow",
            grade_with(|p| {
                p.look = IntegratedColorLook::WarmFilm;
                p.look_intensity = 200.0;
            }),
        ),
        (
            "tint balance overflow",
            grade_with(|p| p.tint_balance = 150.0),
        ),
        (
            "creative saturation overflow",
            grade_with(|p| p.creative_saturation = 300.0),
        ),
    ] {
        let mut frame = vec![huge_pixel, neighbor];
        assert!(
            integrated_color_frame_f32(&mut frame, 2, 1, &grade),
            "{name} frame call"
        );
        assert_eq!(
            frame[0].map(f32::to_bits),
            huge_pixel.map(f32::to_bits),
            "{name}: overflowing pixel must keep its original bits, got {:?}",
            frame[0]
        );
        assert!(
            frame[1].iter().all(|value| value.is_finite()),
            "{name}: neighbour stays finite"
        );
    }
    // Non-finite RGB through the point entry is returned bit-for-bit even with
    // every Stage B control active.
    for rgb in [
        [f32::NAN, 0.2, 0.3],
        [0.2, f32::INFINITY, 0.3],
        [0.2, 0.3, f32::NEG_INFINITY],
    ] {
        assert_eq!(
            bits3(grade.apply_rgb(rgb)),
            bits3(rgb),
            "Stage B non-finite RGB"
        );
    }
    // A look at 200% mixed with a huge pixel overflows in the look-graded or
    // mix stage; both restore the original bits rather than clamping.
    let extreme_look = grade_with(|p| {
        p.look = IntegratedColorLook::WarmFilm;
        p.look_intensity = 200.0;
    });
    assert_eq!(
        bits4(extreme_look.apply_pixel(huge_pixel)),
        bits4(huge_pixel),
        "extreme look on a finite huge sample restores all original bits"
    );
}

// ---------------------------------------------------------------------------
// Stage C: HSL Secondary + Vignette
// ---------------------------------------------------------------------------

#[test]
fn stage_c_constants_pin_workbook_ranges_defaults_and_groups() {
    assert_eq!(INTEGRATED_COLOR_GROUP_HSL, "HSL 辅助");
    assert_eq!(INTEGRATED_COLOR_GROUP_VIGNETTE, "晕影");
    assert_eq!(INTEGRATED_COLOR_MIN_HSL_DENOISE, 0.0);
    assert_eq!(INTEGRATED_COLOR_MAX_HSL_DENOISE, 100.0);
    assert_eq!(INTEGRATED_COLOR_MIN_HSL_BLUR, 0.0);
    assert_eq!(INTEGRATED_COLOR_MAX_HSL_BLUR, 1000.0);
    assert_eq!(INTEGRATED_COLOR_MIN_VIGNETTE_AMOUNT, -5.0);
    assert_eq!(INTEGRATED_COLOR_MAX_VIGNETTE_AMOUNT, 5.0);
    assert_eq!(INTEGRATED_COLOR_MIN_VIGNETTE_MIDPOINT, 0.0);
    assert_eq!(INTEGRATED_COLOR_MAX_VIGNETTE_MIDPOINT, 100.0);
    assert_eq!(INTEGRATED_COLOR_DEFAULT_VIGNETTE_MIDPOINT, 50.0);
    assert_eq!(INTEGRATED_COLOR_MIN_VIGNETTE_ROUNDNESS, -100.0);
    assert_eq!(INTEGRATED_COLOR_MAX_VIGNETTE_ROUNDNESS, 100.0);
    assert_eq!(INTEGRATED_COLOR_MIN_VIGNETTE_FEATHER, 0.0);
    assert_eq!(INTEGRATED_COLOR_MAX_VIGNETTE_FEATHER, 100.0);
    assert_eq!(INTEGRATED_COLOR_DEFAULT_VIGNETTE_FEATHER, 50.0);
    let defaults = IntegratedColorParameters::documented_defaults();
    assert_eq!(defaults.hsl_set_color, [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(defaults.hsl_add_color, [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(defaults.hsl_remove_color, [0.0, 0.0, 0.0, 1.0]);
    assert!(!defaults.hsl_show_mask);
    assert!(!defaults.hsl_invert_mask);
    assert_eq!(defaults.hsl_denoise, 0.0);
    assert_eq!(defaults.hsl_blur, 0.0);
    assert_eq!(defaults.hsl_correction_temperature, 0.0);
    assert_eq!(defaults.hsl_correction_tint, 0.0);
    assert_eq!(defaults.hsl_correction_contrast, 0.0);
    assert_eq!(defaults.hsl_correction_sharpen, 0.0);
    assert_eq!(defaults.hsl_correction_saturation, 100.0);
    assert_eq!(defaults.vignette_amount, 0.0);
    assert_eq!(defaults.vignette_midpoint, 50.0);
    assert_eq!(defaults.vignette_roundness, 0.0);
    assert_eq!(defaults.vignette_feather, 50.0);
}

#[test]
fn stage_c_hsl_key_anchors_set_add_remove_show_invert_and_hue_wrap_match_the_oracle() {
    let pixels = [
        [1.0_f32, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [0.0, 0.0, 1.0, 1.0],
        [0.5, 0.5, 0.5, 1.0],
        [0.75, 0.75, 0.75, 0.5],
        [1.0, 0.05, 0.0, 1.0],
        [1.0, 0.0, 0.2, 1.0],
        [0.6, 0.2, 0.1, 0.000_001],
        [0.9, 0.9, 0.2, 1.0],
        [1.5, -0.2, 0.1, 1.0],
    ];
    let cases: [(&str, ControlMutation); 11] = [
        ("show mask with no active anchors", |p| {
            p.hsl_show_mask = true
        }),
        ("set red", |p| {
            p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
            p.hsl_show_mask = true;
        }),
        ("add green", |p| {
            p.hsl_add_color = [0.0, 1.0, 0.0, 1.0];
            p.hsl_show_mask = true;
        }),
        ("set red plus add green", |p| {
            p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
            p.hsl_add_color = [0.0, 1.0, 0.0, 1.0];
            p.hsl_show_mask = true;
        }),
        ("remove blue only", |p| {
            p.hsl_remove_color = [0.0, 0.0, 1.0, 1.0];
            p.hsl_show_mask = true;
        }),
        ("set red plus remove blue", |p| {
            p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
            p.hsl_remove_color = [0.0, 0.0, 1.0, 1.0];
            p.hsl_show_mask = true;
        }),
        ("set red inverted", |p| {
            p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
            p.hsl_show_mask = true;
            p.hsl_invert_mask = true;
        }),
        ("gray anchor uses lightness only", |p| {
            p.hsl_set_color = [0.5, 0.5, 0.5, 1.0];
            p.hsl_show_mask = true;
        }),
        ("add green plus remove red", |p| {
            p.hsl_add_color = [0.0, 1.0, 0.0, 1.0];
            p.hsl_remove_color = [1.0, 0.0, 0.0, 1.0];
            p.hsl_show_mask = true;
        }),
        ("set and add and remove all active", |p| {
            p.hsl_set_color = [0.9, 0.2, 0.1, 1.0];
            p.hsl_add_color = [0.1, 0.8, 0.2, 1.0];
            p.hsl_remove_color = [0.2, 0.1, 0.9, 1.0];
            p.hsl_show_mask = true;
        }),
        ("anchor alpha stored but ignored", |p| {
            p.hsl_set_color = [0.9, 0.2, 0.1, 0.25];
            p.hsl_add_color = [0.1, 0.8, 0.2, 0.5];
            p.hsl_remove_color = [0.2, 0.1, 0.9, 0.75];
            p.hsl_show_mask = true;
        }),
    ];
    for (name, mutate) in cases {
        let grade = grade_with(mutate);
        for pixel in pixels {
            let actual = grade.apply_pixel(pixel);
            assert_eq!(
                actual[3].to_bits(),
                pixel[3].to_bits(),
                "{name}: alpha preserved"
            );
            assert_pixels_match_oracle(
                grade.parameters(),
                WS,
                &[pixel],
                &[actual],
                &format!("{name} {pixel:?}"),
            );
        }
    }

    // Exact pure-colour key anchors: set red selects pure red only; pure neutral
    // pixels are not selected by a chromatic anchor; defaults select all.
    let set_red = grade_with(|p| {
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_show_mask = true;
    });
    assert_eq!(
        bits4(set_red.apply_pixel([1.0, 0.0, 0.0, 0.25])),
        bits4([1.0, 1.0, 1.0, 0.25])
    );
    assert_eq!(
        bits4(set_red.apply_pixel([0.0, 1.0, 0.0, 1.0])),
        bits4([0.0, 0.0, 0.0, 1.0])
    );
    assert_eq!(
        bits4(set_red.apply_pixel([0.0, 0.0, 1.0, 1.0])),
        bits4([0.0, 0.0, 0.0, 1.0])
    );
    assert_eq!(
        bits4(set_red.apply_pixel([0.5, 0.5, 0.5, 1.0])),
        bits4([0.0, 0.0, 0.0, 1.0])
    );
    let show_all = grade_with(|p| p.hsl_show_mask = true);
    for pixel in pixels {
        let actual = show_all.apply_pixel(pixel);
        assert_eq!(
            bits3([actual[0], actual[1], actual[2]]),
            [1.0_f32.to_bits(); 3]
        );
        assert_eq!(actual[3].to_bits(), pixel[3].to_bits());
    }
    let set_add = grade_with(|p| {
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_add_color = [0.0, 1.0, 0.0, 1.0];
        p.hsl_show_mask = true;
    });
    assert_eq!(
        bits4(set_add.apply_pixel([1.0, 0.0, 0.0, 1.0])),
        bits4([1.0, 1.0, 1.0, 1.0])
    );
    assert_eq!(
        bits4(set_add.apply_pixel([0.0, 1.0, 0.0, 1.0])),
        bits4([1.0, 1.0, 1.0, 1.0])
    );
    assert_eq!(
        bits4(set_add.apply_pixel([0.0, 0.0, 1.0, 1.0])),
        bits4([0.0, 0.0, 0.0, 1.0])
    );
    assert_eq!(
        bits4(set_add.apply_pixel([0.5, 0.5, 0.5, 1.0])),
        bits4([0.0, 0.0, 0.0, 1.0])
    );
    let remove_blue = grade_with(|p| {
        p.hsl_remove_color = [0.0, 0.0, 1.0, 1.0];
        p.hsl_show_mask = true;
    });
    assert_eq!(
        bits4(remove_blue.apply_pixel([0.0, 0.0, 1.0, 1.0])),
        bits4([0.0, 0.0, 0.0, 1.0])
    );
    assert_eq!(
        bits4(remove_blue.apply_pixel([1.0, 0.0, 0.0, 1.0])),
        bits4([1.0, 1.0, 1.0, 1.0])
    );
    assert_eq!(
        bits4(remove_blue.apply_pixel([0.0, 1.0, 0.0, 1.0])),
        bits4([1.0, 1.0, 1.0, 1.0])
    );
    assert_eq!(
        bits4(remove_blue.apply_pixel([0.5, 0.5, 0.5, 1.0])),
        bits4([1.0, 1.0, 1.0, 1.0])
    );
    let invert_red = grade_with(|p| {
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_show_mask = true;
        p.hsl_invert_mask = true;
    });
    assert_eq!(
        bits4(invert_red.apply_pixel([1.0, 0.0, 0.0, 1.0])),
        bits4([0.0, 0.0, 0.0, 1.0])
    );
    assert_eq!(
        bits4(invert_red.apply_pixel([0.0, 1.0, 0.0, 1.0])),
        bits4([1.0, 1.0, 1.0, 1.0])
    );
    let gray_anchor = grade_with(|p| {
        p.hsl_set_color = [0.5, 0.5, 0.5, 1.0];
        p.hsl_show_mask = true;
    });
    assert_eq!(
        bits4(gray_anchor.apply_pixel([0.5, 0.5, 0.5, 1.0])),
        bits4([1.0, 1.0, 1.0, 1.0])
    );
    assert_eq!(
        bits4(gray_anchor.apply_pixel([1.0, 1.0, 1.0, 1.0])),
        bits4([0.0, 0.0, 0.0, 1.0])
    );
    assert_eq!(
        bits4(gray_anchor.apply_pixel([0.0, 0.0, 0.0, 1.0])),
        bits4([0.0, 0.0, 0.0, 1.0])
    );
    // A neutral anchor keys by lightness only, so a saturated green with the
    // same lightness as the anchor (0.5) still matches.
    assert_eq!(
        bits4(gray_anchor.apply_pixel([0.0, 1.0, 0.0, 1.0])),
        bits4([1.0, 1.0, 1.0, 1.0])
    );
}

#[test]
fn stage_c_refine_median_box_blur_show_mask_and_invert_match_the_oracle() {
    let frame = vec![
        [0.9_f32, 0.85, 0.2, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [0.35, 0.35, 0.35, 1.0],
        [0.8, 0.1, 0.05, 1.0],
        [0.35, 0.35, 0.35, 1.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.85, 0.2, 0.1, 1.0],
    ];
    fn base_mask(p: &mut IntegratedColorParameters) {
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_show_mask = true;
    }
    let cases: [(&str, ControlMutation); 9] = [
        ("show mask raw", base_mask),
        ("show mask inverted", |p| {
            base_mask(p);
            p.hsl_invert_mask = true;
        }),
        ("denoise 100", |p| {
            base_mask(p);
            p.hsl_denoise = 100.0;
        }),
        ("denoise 35", |p| {
            base_mask(p);
            p.hsl_denoise = 35.0;
        }),
        ("blur 20 (radius 1)", |p| {
            base_mask(p);
            p.hsl_blur = 20.0;
        }),
        ("blur 20.1 (radius 2)", |p| {
            base_mask(p);
            p.hsl_blur = 20.1;
        }),
        ("blur 1000 (radius 50)", |p| {
            base_mask(p);
            p.hsl_blur = 1000.0;
        }),
        ("denoise 100 + blur 40 + invert", |p| {
            base_mask(p);
            p.hsl_denoise = 100.0;
            p.hsl_blur = 40.0;
            p.hsl_invert_mask = true;
        }),
        ("set+add+remove with denoise 50 + blur 60", |p| {
            p.hsl_set_color = [0.9, 0.2, 0.1, 1.0];
            p.hsl_add_color = [0.1, 0.8, 0.2, 1.0];
            p.hsl_remove_color = [0.2, 0.1, 0.9, 1.0];
            p.hsl_show_mask = true;
            p.hsl_denoise = 50.0;
            p.hsl_blur = 60.0;
        }),
    ];
    for (name, mutate) in cases {
        let grade = grade_with(mutate);
        let actual = run_frame(&node_from_params(grade.parameters()), &frame, 7, 1, tt(0));
        assert_frame_matches_oracle(
            grade.parameters(),
            WS,
            &frame,
            7,
            1,
            &actual,
            &format!("refine: {name}"),
        );
    }

    // Median denoise removes an isolated centre spike: raw [0,1,0] -> median 0,
    // so denoise=100 turns the red centre from white mask to black mask while
    // the unchanged raw show mask keeps it 1.
    let salt = vec![
        [0.35_f32, 0.35, 0.35, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [0.35, 0.35, 0.35, 1.0],
    ];
    let raw_show = grade_with(|p| {
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_show_mask = true;
    });
    let denoised = grade_with(|p| {
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_show_mask = true;
        p.hsl_denoise = 100.0;
    });
    let raw_out = run_frame(&node_from_params(raw_show.parameters()), &salt, 3, 1, tt(0));
    assert_eq!(raw_out[1][0], 1.0, "raw isolated red sample masks as 1");
    let den_out = run_frame(&node_from_params(denoised.parameters()), &salt, 3, 1, tt(0));
    assert_eq!(
        den_out[1][0], 0.0,
        "median denoise removes the isolated spike"
    );
    assert_frame_matches_oracle(
        denoised.parameters(),
        WS,
        &salt,
        3,
        1,
        &den_out,
        "salt-and-pepper median",
    );

    // Box-blur radius mapping on a one-row frame with one red sample at index 0:
    // blur 20 -> r=1 spreads to indices 0..=1; blur 20.1 -> r=2 spreads to
    // indices 0..=2. All other samples are neutral and mask 0.
    let mut spread = vec![[0.3_f32, 0.3, 0.3, 1.0]; 7];
    spread[0] = [1.0, 0.0, 0.0, 1.0];
    let blur1 = grade_with(|p| {
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_show_mask = true;
        p.hsl_blur = 20.0;
    });
    let out1 = run_frame(&node_from_params(blur1.parameters()), &spread, 7, 1, tt(0));
    assert!(
        (out1[0][0] - 0.5).abs() <= 1.0e-6,
        "r=1 index0 mean of [1,0]"
    );
    assert!(
        (out1[1][0] - (1.0 / 3.0)).abs() <= 1.0e-6,
        "r=1 index1 mean of [1,0,0]"
    );
    assert_eq!(out1[2][0], 0.0, "r=1 does not reach index 2");
    let blur2 = grade_with(|p| {
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_show_mask = true;
        p.hsl_blur = 20.1;
    });
    let out2 = run_frame(&node_from_params(blur2.parameters()), &spread, 7, 1, tt(0));
    assert!(
        (out2[0][0] - (1.0 / 3.0)).abs() <= 1.0e-6,
        "r=2 index0 mean of [1,0,0]"
    );
    assert!(
        (out2[1][0] - 0.25).abs() <= 1.0e-6,
        "r=2 index1 mean of [1,0,0,0]"
    );
    assert!(
        (out2[2][0] - 0.2).abs() <= 1.0e-6,
        "r=2 index2 mean of [1,0,0,0,0]"
    );
    assert_eq!(out2[3][0], 0.0, "r=2 does not reach index 3");
    assert_frame_matches_oracle(
        blur2.parameters(),
        WS,
        &spread,
        7,
        1,
        &out2,
        "blur radius 2",
    );

    // Ineligible neighbours (alpha 0) never enter the box mean; the eligible
    // centre's window has only itself and stays at its own mask 1, while the
    // hidden red centre is returned bit-for-bit.
    let mixed = vec![
        [1.0_f32, 0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0, 1.0],
    ];
    let eligible_only = grade_with(|p| {
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_show_mask = true;
        p.hsl_blur = 100.0;
    });
    let eligible_out = run_frame(
        &node_from_params(eligible_only.parameters()),
        &mixed,
        3,
        1,
        tt(0),
    );
    assert_eq!(
        eligible_out[0][0], 1.0,
        "left eligible centre keeps its own mask"
    );
    assert_eq!(
        eligible_out[1].map(f32::to_bits),
        mixed[1].map(f32::to_bits)
    );
    assert_eq!(
        eligible_out[2][0], 1.0,
        "right eligible centre keeps its own mask"
    );
    assert_frame_matches_oracle(
        eligible_only.parameters(),
        WS,
        &mixed,
        3,
        1,
        &eligible_out,
        "blur eligibility fallback",
    );

    // Show Mask is terminal: adding a heavy local correction, local sharpen and
    // vignette changes none of the gray-mask bytes.
    let show_only = grade_with(base_mask);
    let show_with_rest = grade_with(|p| {
        base_mask(p);
        p.hsl_correction_temperature = 200.0;
        p.hsl_correction_contrast = 140.0;
        p.hsl_correction_sharpen = 80.0;
        p.hsl_correction_saturation = 0.0;
        p.vignette_amount = -4.0;
        p.vignette_midpoint = 20.0;
        p.vignette_feather = 10.0;
    });
    let only = run_frame(
        &node_from_params(show_only.parameters()),
        &frame,
        7,
        1,
        tt(0),
    );
    let with_rest = run_frame(
        &node_from_params(show_with_rest.parameters()),
        &frame,
        7,
        1,
        tt(0),
    );
    assert_eq!(
        only.iter().map(|pixel| pixel.map(f32::to_bits)).collect::<Vec<_>>(),
        with_rest.iter().map(|pixel| pixel.map(f32::to_bits)).collect::<Vec<_>>(),
        "Show Mask terminates before correction and vignette"
    );
    for pixel in &only {
        assert_eq!(pixel[0].to_bits(), pixel[1].to_bits());
        assert_eq!(pixel[1].to_bits(), pixel[2].to_bits());
    }
    assert_frame_matches_oracle(
        show_with_rest.parameters(),
        WS,
        &frame,
        7,
        1,
        &with_rest,
        "show mask terminal",
    );
}

#[test]
fn stage_c_correction_controls_match_shared_primitives_fixed_order_and_mask_mix() {
    // With no active anchor (default mask = 1) and no other control active, each
    // scalar HSL correction control uses exactly the shared Stage A primitive.
    let pairs: [(&str, ControlMutation, ControlMutation); 4] = [
        (
            "temperature",
            |p| p.temperature = 100.0,
            |p| p.hsl_correction_temperature = 100.0,
        ),
        (
            "tint",
            |p| p.tint = -80.0,
            |p| p.hsl_correction_tint = -80.0,
        ),
        (
            "contrast",
            |p| p.contrast = 90.0,
            |p| p.hsl_correction_contrast = 90.0,
        ),
        (
            "saturation",
            |p| p.basic_saturation = 50.0,
            |p| p.hsl_correction_saturation = 50.0,
        ),
    ];
    for (name, a_mut, c_mut) in pairs {
        let stage_a = grade_with(a_mut);
        let stage_c = grade_with(c_mut);
        for rgb in [
            [0.6_f32, 0.3, 0.1],
            [0.18, 0.18, 0.18],
            [0.9, 0.2, 0.4],
            [0.05, 0.08, 0.12],
        ] {
            let a = stage_a.apply_pixel([rgb[0], rgb[1], rgb[2], 1.0]);
            let c = stage_c.apply_pixel([rgb[0], rgb[1], rgb[2], 1.0]);
            assert_eq!(
                bits3([a[0], a[1], a[2]]),
                bits3([c[0], c[1], c[2]]),
                "{name}: HSL correction must equal the shared Stage A primitive"
            );
            assert_pixels_match_oracle(
                stage_c.parameters(),
                WS,
                &[[rgb[0], rgb[1], rgb[2], 1.0]],
                &[c],
                &format!("{name} oracle"),
            );
        }
    }

    // Selection mixes corrected `c` with `pre`: m=1 publishes c, m=0 publishes
    // the exact pre bytes (including when Stage A/B already changed the pixel).
    let exposure_only = grade_with(|p| p.exposure = 1.0);
    let green = [0.0_f32, 0.5, 0.0, 1.0];
    let green_pre = exposure_only.apply_pixel(green);
    assert_eq!(
        bits3([green_pre[0], green_pre[1], green_pre[2]]),
        bits3([0.0, 1.0, 0.0])
    );
    let masked = grade_with(|p| {
        p.exposure = 1.0;
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_correction_contrast = 120.0;
    });
    let green_out = masked.apply_pixel(green);
    assert_eq!(
        bits4(green_out),
        bits4(green_pre),
        "m=0 must publish exact pre bytes, not x0 and not c"
    );
    let red = [0.6_f32, 0.2, 0.1, 1.0];
    let red_out = masked.apply_pixel(red);
    assert_pixels_match_oracle(
        masked.parameters(),
        WS,
        &[red],
        &[red_out],
        "m=1 correction on red",
    );
    assert_ne!(
        bits3([red_out[0], red_out[1], red_out[2]]),
        bits3([1.2, 0.4, 0.2])
    );

    // The mask is computed from pre, never from the locally corrected pixel:
    // desaturating a selected red and an unselected green in one frame leaves
    // the green untouched (m=0) and turns the red grey.
    let frame = vec![[1.0_f32, 0.0, 0.0, 1.0], [0.1, 0.8, 0.2, 1.0]];
    let selection = grade_with(|p| {
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_correction_saturation = 0.0;
    });
    let output = run_frame(
        &node_from_params(selection.parameters()),
        &frame,
        2,
        1,
        tt(0),
    );
    assert_frame_matches_oracle(
        selection.parameters(),
        WS,
        &frame,
        2,
        1,
        &output,
        "mask from pre selects red only",
    );
    assert_eq!(
        bits4(output[1]),
        bits4(frame[1]),
        "the unselected green pixel is exact pre"
    );
    assert!(
        output[0][0] < frame[0][0],
        "selected pure red is desaturated"
    );
    assert_eq!(output[0][0].to_bits(), output[0][1].to_bits());
    assert_eq!(output[0][1].to_bits(), output[0][2].to_bits());

    // Local sharpen is the 3x3 eligible-neighbour unsharp of q_j: a 3x1 bright
    // centre with sharpen +100 becomes 1.2, edges 0.2 + (0.2-0.5) = -0.1; -100
    // softens the centre to 0.4 and raises the edges to 0.5 (two-value edge
    // window mean is 0.5).
    let sharpen_frame = vec![
        [0.2_f32, 0.2, 0.2, 1.0],
        [0.8, 0.8, 0.8, 1.0],
        [0.2, 0.2, 0.2, 1.0],
    ];
    let positive = grade_with(|p| p.hsl_correction_sharpen = 100.0);
    let negative = grade_with(|p| p.hsl_correction_sharpen = -100.0);
    assert!(positive.uses_spatial_pass());
    assert!(negative.uses_spatial_pass());
    let positive_out = run_frame(
        &node_from_params(positive.parameters()),
        &sharpen_frame,
        3,
        1,
        tt(0),
    );
    let negative_out = run_frame(
        &node_from_params(negative.parameters()),
        &sharpen_frame,
        3,
        1,
        tt(0),
    );
    assert_frame_matches_oracle(
        positive.parameters(),
        WS,
        &sharpen_frame,
        3,
        1,
        &positive_out,
        "local sharpen positive",
    );
    assert_frame_matches_oracle(
        negative.parameters(),
        WS,
        &sharpen_frame,
        3,
        1,
        &negative_out,
        "local sharpen negative",
    );
    assert_close(positive_out[1][0], 1.2, "positive local sharpen centre");
    assert_close(positive_out[0][0], -0.1, "positive local sharpen edge");
    assert_close(negative_out[1][0], 0.4, "negative local sharpen centre");
    assert_close(negative_out[0][0], 0.5, "negative local sharpen edge");
    // 1x1: mean == q, so local sharpen is the identity on apply_pixel.
    let point = positive.apply_pixel([0.4, 0.4, 0.4, 1.0]);
    assert_eq!(
        bits3([point[0], point[1], point[2]]),
        bits3([0.4, 0.4, 0.4])
    );

    // Default anchors with local sharpen and a fixed selection: mask 1 gives the
    // full corrected c; mask 0 keeps pre exactly.
    let sharp_red = grade_with(|p| {
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_correction_sharpen = 100.0;
    });
    let red_green = vec![
        [0.8_f32, 0.1, 0.05, 1.0],
        [0.1, 0.8, 0.2, 1.0],
        [0.8, 0.1, 0.05, 1.0],
    ];
    let mixed_out = run_frame(
        &node_from_params(sharp_red.parameters()),
        &red_green,
        3,
        1,
        tt(0),
    );
    assert_frame_matches_oracle(
        sharp_red.parameters(),
        WS,
        &red_green,
        3,
        1,
        &mixed_out,
        "selected local sharpen mix",
    );
    assert_eq!(
        bits4(mixed_out[1]),
        bits4(red_green[1]),
        "the green m=0 centre keeps pre exactly even under local sharpen"
    );
}

#[test]
fn stage_c_vignette_amount_midpoint_roundness_feather_and_last_order_match_the_oracle() {
    let width = 7usize;
    let height = 3usize;
    let frame: Vec<[f32; 4]> = (0..width * height)
        .map(|index| {
            let alpha = if index % 5 == 0 { 0.5 } else { 1.0 };
            [0.4, 0.3, 0.2, alpha]
        })
        .collect();
    let cases: [(&str, ControlMutation); 11] = [
        ("amount -5", |p| p.vignette_amount = -5.0),
        ("amount +5", |p| p.vignette_amount = 5.0),
        ("midpoint 0", |p| {
            p.vignette_amount = -2.0;
            p.vignette_midpoint = 0.0;
        }),
        ("midpoint 100", |p| {
            p.vignette_amount = -2.0;
            p.vignette_midpoint = 100.0;
        }),
        ("roundness -100", |p| {
            p.vignette_amount = -2.0;
            p.vignette_midpoint = 60.0;
            p.vignette_feather = 0.0;
            p.vignette_roundness = -100.0;
        }),
        ("roundness +100", |p| {
            p.vignette_amount = -2.0;
            p.vignette_midpoint = 60.0;
            p.vignette_feather = 0.0;
            p.vignette_roundness = 100.0;
        }),
        ("feather 0 hard edge", |p| {
            p.vignette_amount = -2.0;
            p.vignette_midpoint = 60.0;
            p.vignette_feather = 0.0;
        }),
        ("feather 100 soft", |p| {
            p.vignette_amount = -2.0;
            p.vignette_midpoint = 60.0;
            p.vignette_feather = 100.0;
        }),
        ("amount 0.01 midpoint 50 feather 50", |p| {
            p.vignette_amount = 0.01
        }),
        ("amount -0.01 midpoint 100 roundness 100", |p| {
            p.vignette_amount = -0.01;
            p.vignette_midpoint = 100.0;
            p.vignette_roundness = 100.0;
        }),
        ("vignette with local correction and sharpen", |p| {
            p.vignette_amount = 1.5;
            p.vignette_midpoint = 45.0;
            p.vignette_roundness = -20.0;
            p.vignette_feather = 30.0;
            p.hsl_correction_contrast = 100.0;
            p.hsl_correction_sharpen = 50.0;
        }),
    ];
    for (name, mutate) in cases {
        let grade = grade_with(mutate);
        let actual = run_frame(
            &node_from_params(grade.parameters()),
            &frame,
            width as u32,
            height as u32,
            tt(0),
        );
        assert_frame_matches_oracle(
            grade.parameters(),
            WS,
            &frame,
            width,
            height,
            &actual,
            &format!("vignette: {name}"),
        );
    }

    // Hard-edged 3x3 corner: amount 1, midpoint 50, feather 0 -> corner multiplier
    // exp2(0.5) and the centre (d = 0) is exactly unchanged.
    let hard = grade_with(|p| {
        p.vignette_amount = 1.0;
        p.vignette_feather = 0.0;
    });
    let uniform3x3 = vec![[0.4_f32, 0.3, 0.2, 1.0]; 9];
    let hard_out = run_frame(
        &node_from_params(hard.parameters()),
        &uniform3x3,
        3,
        3,
        tt(0),
    );
    assert_close(
        hard_out[0][0],
        0.4 * 2.0_f64.powf(0.5),
        "hard corner multiplier",
    );
    assert_eq!(bits4(hard_out[4]), bits4(uniform3x3[4]), "centre untouched");

    // 1x1 frame sits at d = 0: default midpoint 50 / feather 50 leaves the pixel
    // unchanged even though the grade is non-identity and emits an op.
    let center_grade = grade_with(|p| p.vignette_amount = 2.0);
    assert!(!center_grade.is_identity());
    assert_eq!(
        bits4(center_grade.apply_pixel([0.4, 0.3, 0.2, 0.5])),
        bits4([0.4, 0.3, 0.2, 0.5]),
        "1x1 centre is outside the default midpoint"
    );
    // Midpoint 0 makes d = 0 >= r0 so the 1x1 pixel is fully vignetted.
    let edge_grade = grade_with(|p| {
        p.vignette_amount = 2.0;
        p.vignette_midpoint = 0.0;
        p.vignette_feather = 0.0;
    });
    let edge_out = edge_grade.apply_pixel([0.4, 0.3, 0.2, 0.5]);
    assert_close(
        edge_out[0],
        0.4 * 2.0_f64.powf(1.0),
        "midpoint 0 full vignette",
    );
    assert_eq!(edge_out[3].to_bits(), 0.5_f32.to_bits());

    // Roundness sign at a row-edge pixel of a 7x1 frame (u = 6/7*2-1 = 0.857,
    // v = 0): r_r = 0.857, r_c = 0.606. With midpoint 70, feather 0, amount -2,
    // roundness -100 uses r_r >= 0.7 (full) while +100 uses r_c < 0.7 (none).
    let rectangular = grade_with(|p| {
        p.vignette_amount = -2.0;
        p.vignette_midpoint = 70.0;
        p.vignette_feather = 0.0;
        p.vignette_roundness = -100.0;
    });
    let circular = grade_with(|p| {
        p.vignette_amount = -2.0;
        p.vignette_midpoint = 70.0;
        p.vignette_feather = 0.0;
        p.vignette_roundness = 100.0;
    });
    let row = vec![[0.5_f32, 0.5, 0.5, 1.0]; 7];
    let rect_out = run_frame(
        &node_from_params(rectangular.parameters()),
        &row,
        7,
        1,
        tt(0),
    );
    let circ_out = run_frame(&node_from_params(circular.parameters()), &row, 7, 1, tt(0));
    assert_close(rect_out[6][0], 0.25, "roundness -100 reaches the row edge");
    assert_close(
        circ_out[6][0],
        0.5,
        "roundness +100 keeps the row edge outside",
    );
    assert_eq!(bits4(rect_out[3]), bits4(row[3]), "row centre untouched");

    // Feather softens the boundary: same pixel (roundness 0, midpoint 60, amount
    // -2, d = 0.606) is fully vignetted at feather 0 and partially at feather 100.
    let feather0 = grade_with(|p| {
        p.vignette_amount = -2.0;
        p.vignette_midpoint = 60.0;
        p.vignette_feather = 0.0;
    });
    let feather100 = grade_with(|p| {
        p.vignette_amount = -2.0;
        p.vignette_midpoint = 60.0;
        p.vignette_feather = 100.0;
    });
    let f0 = run_frame(&node_from_params(feather0.parameters()), &row, 7, 1, tt(0));
    let f100 = run_frame(
        &node_from_params(feather100.parameters()),
        &row,
        7,
        1,
        tt(0),
    );
    assert!(f0[6][0] < f100[6][0] && f100[6][0] < 0.5);
    assert_frame_matches_oracle(
        feather100.parameters(),
        WS,
        &row,
        7,
        1,
        &f100,
        "feather 100 soft edge",
    );

    // Pipeline order: vignette is last, after the local correction. Compare the
    // design output with the reversed (vignette-first) alternative for a 3x1
    // frame at the left edge, where the multiplier is exp2(0.5) ~= 1.414.
    let ordered = grade_with(|p| {
        p.hsl_correction_contrast = 120.0;
        p.vignette_amount = 1.0;
        p.vignette_midpoint = 50.0;
        p.vignette_feather = 0.0;
    });
    let order_frame = vec![[0.4_f32, 0.3, 0.2, 1.0]; 3];
    let actual = run_frame(
        &node_from_params(ordered.parameters()),
        &order_frame,
        3,
        1,
        tt(0),
    );
    assert_frame_matches_oracle(
        ordered.parameters(),
        WS,
        &order_frame,
        3,
        1,
        &actual,
        "correction then vignette",
    );
    let x0 = [0.4_f64, 0.3, 0.2];
    let vignetted_first = ref_vignette(ordered.parameters(), x0, 0, 0, 3, 1).expect("vignette");
    let reversed_pre =
        ref_local_pre(ordered.parameters(), WS, vignetted_first).expect("reversed local pre");
    let reversed = ref_local_after(ordered.parameters(), WS, reversed_pre, reversed_pre)
        .expect("reversed local after");
    assert!(
        (f64::from(actual[0][0]) - reversed[0]).abs() > 1.0e-4,
        "vignette-before-correction alternative would give {reversed:?}, design order gave {:?}",
        actual[0]
    );
}

#[test]
fn stage_c_alpha_nonfinite_overflow_spatial_poll_cadence_and_checkpoints_fail_closed() {
    let params = parameters_with(|p| {
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_add_color = [0.0, 1.0, 0.0, 1.0];
        p.hsl_remove_color = [0.0, 0.0, 1.0, 1.0];
        p.hsl_denoise = 60.0;
        p.hsl_blur = 35.0;
        p.hsl_correction_contrast = 80.0;
        p.hsl_correction_sharpen = 40.0;
        p.hsl_correction_saturation = 80.0;
        p.vignette_amount = -1.25;
        p.vignette_midpoint = 40.0;
        p.vignette_feather = 30.0;
    });
    let grade = IntegratedColorGrade::new(params, WS).expect("Stage C active grade");
    assert!(grade.uses_spatial_pass());
    let frame = vec![
        [0.8_f32, 0.2, 0.1, 1.0],
        [0.5, 0.6, 0.2, 0.000_001],
        [0.8, 0.2, 0.1, 0.0],
        [0.7, 0.4, 0.2, 0.5],
        [f32::NAN, 0.2, 0.3, 1.0],
        [0.2, f32::INFINITY, 0.3, 1.0],
        [0.2, 0.3, f32::NEG_INFINITY, 1.0],
        [0.8, 0.2, 0.1, f32::NAN],
    ];
    let op = EffectRenderOp::IntegratedColor { grade };
    let mut output = frame.clone();
    let supported = crate::adjustment::apply_render_op_f32_controlled(
        &mut output,
        4,
        2,
        ImageSampling::UNIT_SQUARE,
        &op,
        0,
        &mut || Ok::<(), &'static str>(()),
    )
    .expect("raw Stage C edge run");
    assert!(supported);
    for index in [2usize, 4, 5, 6, 7] {
        assert_eq!(
            output[index].map(f32::to_bits),
            frame[index].map(f32::to_bits),
            "ineligible/non-finite pixel {index} must be returned bit-for-bit"
        );
    }
    for index in [0usize, 1, 3] {
        assert_eq!(output[index][3].to_bits(), frame[index][3].to_bits());
    }
    let expected = ref_frame_oracle(&params, WS, &frame, 4, 2);
    for index in [0usize, 1, 3] {
        for channel in 0..3 {
            assert_close(
                output[index][channel],
                expected[index][channel],
                &format!("Stage C eligible edge pixel {index} channel {channel}"),
            );
        }
    }
    assert_ne!(
        output[0].map(f32::to_bits),
        frame[0].map(f32::to_bits),
        "eligible pixel 0 is processed"
    );
    assert_ne!(
        output[1].map(f32::to_bits),
        frame[1].map(f32::to_bits),
        "tiny positive alpha pixel 1 is eligible and processed"
    );

    // A Show Mask grade with median + blur over a frame containing hidden
    // (alpha 0 / non-finite) pixels never lets those samples seed the refine.
    let show_params = parameters_with(|p| {
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_show_mask = true;
        p.hsl_denoise = 100.0;
        p.hsl_blur = 20.0;
    });
    let show_grade = IntegratedColorGrade::new(show_params, WS).expect("show mask spatial grade");
    let show_frame = vec![
        [1.0_f32, 0.0, 0.0, 1.0],
        [0.3, 0.3, 0.3, 1.0],
        [1.0, 0.0, 0.0, 0.0],
        [f32::NAN, 0.2, 0.3, 1.0],
        [0.8, 0.1, 0.05, 0.5],
        [0.3, 0.3, 0.3, 1.0],
    ];
    let show_op = EffectRenderOp::IntegratedColor { grade: show_grade };
    let mut show_out = show_frame.clone();
    let supported = crate::adjustment::apply_render_op_f32_controlled(
        &mut show_out,
        6,
        1,
        ImageSampling::UNIT_SQUARE,
        &show_op,
        0,
        &mut || Ok::<(), &'static str>(()),
    )
    .expect("show mask edge run");
    assert!(supported);
    let show_expected = ref_frame_oracle(&show_params, WS, &show_frame, 6, 1);
    for index in [0usize, 1, 4, 5] {
        for channel in 0..3 {
            assert_close(
                show_out[index][channel],
                show_expected[index][channel],
                &format!("show mask eligible pixel {index} channel {channel}"),
            );
        }
    }
    for index in [2usize, 3] {
        assert_eq!(
            show_out[index].map(f32::to_bits),
            show_frame[index].map(f32::to_bits)
        );
    }

    // Vignette overflow: amount 5 at a 3x1 edge has multiplier exp2(2.5) ~= 5.66;
    // a finite huge pixel overflows and restores its original bits (alpha kept),
    // while the centre (d = 0) remains exact.
    let vignette = grade_with(|p| {
        p.vignette_amount = 5.0;
        p.vignette_feather = 0.0;
    });
    let huge = [3.0e38_f32, 2.0e38, 1.0e38, 1.0];
    let huge_half_alpha = [3.0e38_f32, 2.0e38, 1.0e38, 0.5];
    let normal = [0.3_f32, 0.2, 0.1, 1.0];
    let mut overflow_frame = vec![huge, normal, huge_half_alpha];
    assert!(integrated_color_frame_f32(
        &mut overflow_frame,
        3,
        1,
        &vignette
    ));
    assert_eq!(bits4(overflow_frame[0]), bits4(huge));
    assert_eq!(bits4(overflow_frame[1]), bits4(normal));
    assert_eq!(bits4(overflow_frame[2]), bits4(huge_half_alpha));
    let overflow_expected = ref_frame_oracle(
        vignette.parameters(),
        WS,
        &[huge, normal, huge_half_alpha],
        3,
        1,
    );
    assert_eq!(overflow_expected[0][0], f64::from(huge[0]));
    assert_eq!(overflow_expected[1][0], f64::from(normal[0]));
    assert_eq!(overflow_expected[2][3], 0.5);

    // Local-correction contrast overflow on the same huge pixel also falls back
    // to the original bits rather than publishing an infinity.
    let contrast = grade_with(|p| p.hsl_correction_contrast = 150.0);
    let mut contrast_frame = vec![huge, normal];
    assert!(integrated_color_frame_f32(
        &mut contrast_frame,
        2,
        1,
        &contrast
    ));
    assert_eq!(bits4(contrast_frame[0]), bits4(huge));
    assert!(contrast_frame[1].iter().all(|value| value.is_finite()));

    // Spatial checkpoint cadence: Show Mask + denoise + blur over 5000 pixels
    // runs the pre fill plus raw mask, median, blur h, blur v and show output
    // passes = entry + 6 two-chunk passes + final = 14 polls. Point-only Stage C
    // correction (anchors active, no refine/sharpen) keeps the 4-poll cadence.
    let show_spatial = grade_with(|p| {
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_show_mask = true;
        p.hsl_denoise = 50.0;
        p.hsl_blur = 40.0;
    });
    assert!(show_spatial.uses_spatial_pass());
    let large = vec![[0.8_f32, 0.2, 0.1, 1.0]; 5_000];
    let mut controlled = large.clone();
    let mut calls = 0usize;
    apply_integrated_color_rgba_f32_controlled(
        &mut controlled,
        100,
        50,
        &show_spatial,
        &mut || {
            calls += 1;
            Ok::<(), &'static str>(())
        },
    )
    .expect("show-mask controlled run");
    assert_eq!(
        calls, 14,
        "entry + B0 fill + raw + median + blur h + blur v + show output chunks + final"
    );
    let mut helper = large.clone();
    assert!(integrated_color_frame_f32(
        &mut helper,
        100,
        50,
        &show_spatial
    ));
    assert_eq!(controlled, helper);
    // Cancelling at the third poll aborts during the B0 fill's second chunk.
    let mut cancelled = large.clone();
    let mut cancel_calls = 0usize;
    let result = apply_integrated_color_rgba_f32_controlled(
        &mut cancelled,
        100,
        50,
        &show_spatial,
        &mut || {
            cancel_calls += 1;
            if cancel_calls >= 3 {
                Err("cancel C")
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(
        result,
        Err(IntegratedColorExecutionError::Checkpoint("cancel C"))
    );
    assert_eq!(cancel_calls, 3);

    let point_c = grade_with(|p| {
        p.hsl_set_color = [1.0, 0.0, 0.0, 1.0];
        p.hsl_correction_contrast = 20.0;
    });
    assert!(!point_c.uses_spatial_pass());
    let mut point_buffer = large.clone();
    let mut point_calls = 0usize;
    apply_integrated_color_rgba_f32_controlled(&mut point_buffer, 100, 50, &point_c, &mut || {
        point_calls += 1;
        Ok::<(), &'static str>(())
    })
    .expect("point-only C controlled run");
    assert_eq!(
        point_calls, 4,
        "point-only C keeps entry + 2 chunks + final"
    );

    // Non-finite RGB through the scalar entry stays bit-exact even with Stage C
    // active; a finite extended pixel is processed without clamping.
    for rgb in [
        [f32::NAN, 0.2, 0.3],
        [0.2, f32::INFINITY, 0.3],
        [0.2, 0.3, f32::NEG_INFINITY],
    ] {
        assert_eq!(
            bits3(grade.apply_rgb(rgb)),
            bits3(rgb),
            "Stage C non-finite RGB"
        );
    }
    let extended = [2.0_f32, -0.1, 0.5, 1.0];
    let extended_out = grade.apply_pixel(extended);
    assert_eq!(extended_out[3].to_bits(), 1.0_f32.to_bits());
}

#[test]
fn integrated_color_secondary_curves_run_between_creative_and_selective_stages() {
    let pixels = [
        [0.8, 0.33, 0.21, 1.],
        [0.14, 0.2, 0.75, 0.35],
        [0.1, 0.4, 0.7, 0.],
    ];
    let t = tt(0);
    let a = ("exposure", float(-0.6));
    let b = ("vignette_amount", float(-2.));
    let before = run_frame(&fresh_node(std::slice::from_ref(&a)), &pixels, 3, 1, t);
    let mut keys = std::collections::HashSet::new();
    for key in [
        "hue_vs_saturation",
        "hue_vs_hue",
        "hue_vs_luma",
        "luma_vs_saturation",
        "saturation_vs_saturation",
    ] {
        let curve = (
            key,
            PropertyValue::Curve(mondrian_core::NormalizedCurve::flat(0.63).unwrap()),
        );
        let effect = fresh_node(&[a.clone(), curve.clone(), b.clone()]);
        let graph = compile_clip_effect_graph(std::slice::from_ref(&effect), &[], t, WS).unwrap();
        assert!(keys.insert(graph.signature_hash()));
        let mid = run_frame(&fresh_node(&[curve]), &before, 3, 1, t);
        assert_ne!(mid, before, "{key}");
        let expected = run_frame(&fresh_node(std::slice::from_ref(&b)), &mid, 3, 1, t);
        let actual = run_frame(&effect, &pixels, 3, 1, t);
        assert_eq!(actual, expected, "{key}");
        assert_eq!(actual[1][3], pixels[1][3]);
    }
}

#[test]
fn face_priority_metering_freezes_the_selected_model_in_the_working_space() {
    use crate::face_detection::{FaceModel, FaceProfile};
    let unmetered = fresh_node(&[("auto_balance", PropertyValue::Bool(true))]);
    let mut metered = unmetered.clone();
    metered
        .set_static_value_by_parameter(&id("face_detection"), PropertyValue::Bool(true))
        .unwrap();
    for parameter in ["face_detection", "face_model"] {
        let row = metered.properties.property(&path(parameter)).unwrap();
        assert!(!row.descriptor.schema.is_animatable);
        assert_eq!(
            row.descriptor.schema.cache_impact,
            mondrian_core::automation::ParameterCacheImpact::Topology
        );
    }
    let mut signatures = BTreeSet::new();
    for space in WORKING_SPACES {
        let compiled = compile_clip_effect_graph(std::slice::from_ref(&metered), &[], tt(0), space)
            .expect("compile face-aware levels");
        let mut measured = compiled.graph().nodes.iter().filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::AutoCorrect { grade }, ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::AutoCorrect { grade }, ..
            } => Some(grade),
            _ => None,
        });
        assert_eq!(
            measured.next().unwrap().face_metering(),
            Some(FaceProfile::new(FaceModel::YuNet2023, space))
        );
        assert!(measured.next().is_none());
        assert_ne!(
            compiled.signature_hash(),
            signature_in(&unmetered, tt(0), space)
        );
        assert!(signatures.insert(compiled.signature_hash()));
    }

    let reopened: EffectNode =
        serde_json::from_slice(&serde_json::to_vec(&metered).unwrap()).unwrap();
    assert_eq!(signature(&reopened), signature(&metered));
    for (key, value) in [
        ("auto_balance", PropertyValue::Bool(false)),
        ("basic_enabled", PropertyValue::Bool(false)),
        ("auto_balance_strength", float(0.)),
    ] {
        let mut bypass = metered.clone();
        bypass.set_static_value_by_parameter(&id(key), value).unwrap();
        assert_eq!(signature(&bypass), signature(&fresh_node(&[])), "{key}");
    }
}

#[test]
fn face_metering_rejects_corrupt_fields_even_when_auto_levels_are_off() {
    let disabled = fresh_node(&[]);
    for (key, value) in [
        ("face_detection", serde_json::json!({"Float": 1.0})),
        (
            "face_model",
            serde_json::json!({"Enum": "unknown_detector"}),
        ),
    ] {
        let malformed = replace(&disabled, key, value);
        invalid(&validate_prepared(&malformed).unwrap_err(), key);
        invalid(&build(&malformed).unwrap_err(), key);
    }
}

#[test]
fn integrated_auto_balance_reuses_the_histogram_before_the_manual_grade() {
    let mut effect = instantiate_effect_node(EffectType::IntegratedColor).unwrap();
    effect.set_static_value_by_parameter(&id("exposure"), float(0.75)).unwrap();
    let manual = signature(&effect);
    effect
        .set_static_value_by_parameter(&id("auto_balance"), PropertyValue::Bool(true))
        .unwrap();
    assert_ne!(signature(&effect), manual);
    let pixels = mixed_frame(13, 9);
    let actual = run_frame(&effect, &pixels, 13, 9, tt(0));
    effect
        .set_static_value_by_parameter(&id("auto_balance"), PropertyValue::Bool(false))
        .unwrap();
    let mut auto = instantiate_effect_node(EffectType::AutoCorrect).unwrap();
    auto.set_static_value_by_parameter(
        &EffectType::AutoCorrect.parameter_id("blend_with_original").unwrap(),
        float(50.),
    )
    .unwrap();
    let measured = run_frame(&auto, &pixels, 13, 9, tt(0));
    let expected = run_frame(&effect, &measured, 13, 9, tt(0));
    assert_ne!(measured, pixels);
    assert_eq!(actual, expected);
}

#[test]
fn independent_section_switches_remove_processing_without_erasing_author_values() {
    let pixels = mixed_frame(13, 9);
    let choices = [
        ("basic_enabled", "exposure", float(0.75)),
        ("creative_enabled", "faded_film", float(30.)),
        (
            "curves_enabled",
            "hue_vs_saturation",
            PropertyValue::Curve(mondrian_core::NormalizedCurve::flat(0.8).unwrap()),
        ),
        ("wheels_enabled", "midtone_exposure", float(0.75)),
        ("hsl_enabled", "hsl_show_mask", PropertyValue::Bool(true)),
        ("vignette_enabled", "vignette_amount", float(-2.5)),
    ];
    let base = fresh_node(&[]);
    for (section, key, value) in choices {
        let mut effect = fresh_node(&[(key, value)]);
        if section == "basic_enabled" {
            effect
                .set_static_value_by_parameter(&id("auto_balance"), PropertyValue::Bool(true))
                .unwrap();
        }
        let active = run_frame(&effect, &pixels, 13, 9, tt(0));
        assert_ne!(active, pixels, "{section}");
        effect
            .set_static_value_by_parameter(&id(section), PropertyValue::Bool(false))
            .unwrap();
        assert_eq!(signature(&base), signature(&effect), "{section}");
        assert_eq!(
            run_frame(&effect, &pixels, 13, 9, tt(0)),
            pixels,
            "{section}"
        );
        effect
            .set_static_value_by_parameter(&id(section), PropertyValue::Bool(true))
            .unwrap();
        assert_eq!(
            run_frame(&effect, &pixels, 13, 9, tt(0)),
            active,
            "{section}"
        );
    }
}

#[test]
fn auto_levels_strength_removes_zero_histograms_and_preserves_manual_edits() {
    let manual = fresh_node(&[("exposure", float(-0.5))]);
    let mut node = manual.clone();
    node.set_static_value_by_parameter(&id("auto_balance"), PropertyValue::Bool(true))
        .unwrap();
    let pixels = mixed_frame(13, 9);
    for strength in [0.0, 26.5, 100.0] {
        node.set_static_value_by_parameter(&id("auto_balance_strength"), float(strength))
            .unwrap();
        if strength == 0.0 {
            assert_eq!(signature(&manual), signature(&node));
        }
        let mut auto = instantiate_effect_node(EffectType::AutoCorrect).unwrap();
        auto.set_static_value_by_parameter(
            &EffectType::AutoCorrect.parameter_id("blend_with_original").unwrap(),
            float(100.0 - strength),
        )
        .unwrap();
        let levels = run_frame(&auto, &pixels, 13, 9, tt(0));
        let expected = run_frame(&manual, &levels, 13, 9, tt(0));
        assert_eq!(run_frame(&node, &pixels, 13, 9, tt(0)), expected);
    }
}
