//! COL-14 Shadow/Highlight Stage B bounded temporal smoothing + scene detection:
//! schema/tag/requirements, kernel oracle, exact first/middle/last/subframe/
//! NTSC windows, upstream keyframes, budget, partial ROI, refusal and animated
//! control presence.
//!
//! The clean-room Stage-B contract is documented in `shadow_highlight.rs`.
//! These tests pin the independent per-frame auto-amount oracle, run averaging,
//! scene-cut run rule, current-frame-only pixel stages, and the reuse of the
//! COL-18 bounded `TemporalReads::Window` executor contract.

use std::collections::HashMap;
use std::hash::Hasher;

use crate::{
    apply_compiled_effect_graph_rgba_f32, collect_temporal_frame_demands, effect_library_types,
    prepare_temporal_frame_execution, AutoCorrectTemporalPlan, EffectColorDomain,
    EffectDeterminism, EffectExecutionContinuity, EffectExecutionModes, EffectExecutionSession,
    EffectExecutionSessionConfig, EffectFloatFrameView, EffectFrameContext, EffectFrameExtent,
    EffectGraphBuildError, EffectGraphNodeId, EffectGraphNodeKind, EffectNode, EffectNodeExt,
    EffectPixelRoi, EffectProjectGeometry, EffectRenderOp, EffectRoiPropagation,
    EffectTemporalExecutionError, EffectTemporalExecutionRequest, EffectTemporalFrameProvider,
    EffectTemporalFrameProviderError, EffectTemporalFrameRequest, EffectTemporalGpuPlanBlocker,
    EffectTemporalInputExtent, EffectTemporalSourceIdentity, EffectTemporalSpan, EffectType,
    EffectValueFormat, EffectWorkingPrecision, LutPreparationCache, PreparedEffectProgram,
    PreparedEffectTemporalExecution, ShadowHighlightError, ShadowHighlightGrade,
    ShadowHighlightParameters,
};
use mondrian_core::{
    automation::{InterpolationType, Keyframe, PropertyValue},
    ColorFrameAlpha, ExecutionCancellationToken, ImageSampling, Rational, SampleAspectRatio,
    TimelineTime, TimelineTimeRange, WorkingColorSpace,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;
const COEFFS: [f32; 3] = [0.2126, 0.7152, 0.0722];
const WIDTH: usize = 8;
const HEIGHT: usize = 4;
const FRAME_BYTES: usize = WIDTH * HEIGHT * std::mem::size_of::<[f32; 4]>();
const FPS_25: Rational = Rational::FPS_25;

fn tt(numerator: i64, denominator: i64) -> TimelineTime {
    TimelineTime::new(numerator, denominator).expect("exact test time")
}

fn extent() -> EffectFrameExtent {
    EffectFrameExtent::new(WIDTH as u32, HEIGHT as u32)
}

fn property_id(name: &str) -> mondrian_core::ParameterId {
    EffectType::HighlightRecovery
        .parameter_id(name)
        .expect("Highlight Recovery parameter id")
}

fn float(value: f32) -> PropertyValue {
    PropertyValue::Float(value)
}

fn boolean(value: bool) -> PropertyValue {
    PropertyValue::Bool(value)
}

fn frame_context_with(
    fps: Rational,
    start: TimelineTime,
    duration: TimelineTime,
) -> EffectFrameContext {
    EffectFrameContext::new(
        fps,
        EffectProjectGeometry::new(WIDTH as u32, HEIGHT as u32, SampleAspectRatio::SQUARE)
            .expect("test geometry"),
        TimelineTimeRange::new(start, duration).expect("test range"),
    )
    .expect("test frame context")
}

fn prepare_program_with_fps(
    effects: &[EffectNode],
    fps: Rational,
    start: TimelineTime,
    duration: TimelineTime,
) -> PreparedEffectProgram {
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        effects,
        &[],
        &[],
        &[],
        WS,
        frame_context_with(fps, start, duration),
        &LutPreparationCache::uncached(),
    )
    .expect("prepare Shadow/Highlight program")
}

fn prepare_program(
    effects: &[EffectNode],
    start: TimelineTime,
    duration: TimelineTime,
) -> PreparedEffectProgram {
    prepare_program_with_fps(effects, FPS_25, start, duration)
}

fn shadow_effect(values: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::HighlightRecovery);
    for (name, value) in values {
        effect
            .set_static_value_by_parameter(&property_id(name), value.clone())
            .unwrap_or_else(|error| panic!("author highlight_recovery.{name}: {error:?}"));
    }
    effect
}

fn temporal_effect(smoothing: f32, extra: &[(&str, PropertyValue)]) -> EffectNode {
    let mut values = vec![
        ("auto_amounts", boolean(true)),
        ("temporal_smoothing", float(smoothing)),
    ];
    values.extend(extra.iter().cloned());
    shadow_effect(&values)
}

fn animate_float(effect: &mut EffectNode, name: &str, keyframes: &[(TimelineTime, f32)]) {
    let path = EffectType::HighlightRecovery.property_path(name);
    for (time, value) in keyframes {
        effect
            .properties
            .set_keyframe(&path, Keyframe::linear(*time, float(*value)))
            .unwrap_or_else(|error| panic!("keyframe highlight_recovery.{name}: {error:?}"));
    }
}

fn animate_bool(effect: &mut EffectNode, name: &str, keyframes: &[(TimelineTime, bool)]) {
    let path = EffectType::HighlightRecovery.property_path(name);
    for (time, value) in keyframes {
        effect
            .properties
            .set_keyframe(
                &path,
                Keyframe::from_preset(*time, boolean(*value), InterpolationType::Hold),
            )
            .unwrap_or_else(|error| panic!("bool keyframe highlight_recovery.{name}: {error:?}"));
    }
}

fn static_nodes(
    graph: &crate::CompiledEffectGraph,
) -> Vec<(EffectGraphNodeId, ShadowHighlightGrade)> {
    graph
        .graph()
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::ShadowHighlight { grade },
                ..
            } => Some((node.id, *grade)),
            _ => None,
        })
        .collect()
}

fn temporal_nodes(
    graph: &crate::CompiledEffectGraph,
) -> Vec<(
    EffectGraphNodeId,
    ShadowHighlightGrade,
    AutoCorrectTemporalPlan,
)> {
    graph
        .graph()
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::ShadowHighlightTemporal { grade, plan },
                ..
            } => Some((node.id, *grade, *plan)),
            _ => None,
        })
        .collect()
}

fn stage_contract(graph: &crate::CompiledEffectGraph) -> crate::EffectExecutionContract {
    graph.stage_bindings().first().expect("one effect stage").contract()
}

fn shape_tag(op: &EffectRenderOp) -> u8 {
    crate::heterogeneous_execution::effect_operation_shape_tag(op)
}

/// Records every byte written through `Hasher`, so the leading semantic tag and
/// payload widths can be asserted independently of the hasher's final value.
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

fn recording_hash_bytes(op: &EffectRenderOp) -> Vec<u8> {
    let mut hasher = RecordingHasher::default();
    op.hash_signature(&mut hasher);
    hasher.bytes
}

fn op_hash_tag(op: &EffectRenderOp) -> u8 {
    *recording_hash_bytes(op).first().expect("semantic hash tag byte")
}

fn full_hash(op: &EffectRenderOp) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut hasher);
    hasher.finish()
}

fn bits_of_slice(pixels: &[[f32; 4]]) -> Vec<[u32; 4]> {
    pixels.iter().map(|pixel| pixel.map(f32::to_bits)).collect()
}

fn assert_bits_equal(actual: &[[f32; 4]], expected: &[[f32; 4]], label: &str) {
    assert_eq!(actual.len(), expected.len(), "{label}: pixel count");
    for (index, (left, right)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(
            left.map(f32::to_bits),
            right.map(f32::to_bits),
            "{label}: pixel {index} bits differ"
        );
    }
}

// ---------------------------------------------------------------------------
// Independent clean-room oracle
// ---------------------------------------------------------------------------

fn oracle_luma(pixel: &[f32; 4]) -> Option<f32> {
    if !pixel.iter().all(|value| value.is_finite()) || pixel[3] <= 0.0 {
        return None;
    }
    let y = pixel[0] * COEFFS[0] + pixel[1] * COEFFS[1] + pixel[2] * COEFFS[2];
    (y.is_finite() && y > 0.0).then_some(y)
}

fn oracle_quantize(tone: f32) -> u8 {
    (tone.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn oracle_trim_bins(
    histogram: &[u64; 256],
    count: u64,
    trim_black: f32,
    trim_white: f32,
) -> (u8, u8) {
    let lower = if trim_black == 0.0 {
        histogram.iter().position(|sample_count| *sample_count > 0).unwrap_or(0) as u8
    } else {
        let target = f64::from(trim_black) / 100.0 * count as f64;
        let mut cumulative = 0_u64;
        let mut selected = 255_usize;
        for (bin, sample_count) in histogram.iter().enumerate() {
            cumulative += *sample_count;
            if cumulative as f64 >= target {
                selected = bin;
                break;
            }
        }
        selected as u8
    };
    let upper = if trim_white == 0.0 {
        histogram.iter().rposition(|sample_count| *sample_count > 0).unwrap_or(255) as u8
    } else {
        let target = f64::from(trim_white) / 100.0 * count as f64;
        let mut tail = 0_u64;
        let mut selected = 0_usize;
        for (bin, sample_count) in histogram.iter().enumerate().rev() {
            tail += *sample_count;
            if tail as f64 >= target {
                selected = bin;
                break;
            }
        }
        selected as u8
    };
    (lower, upper)
}

/// Per-frame §5.4 auto-amount oracle: own eligible-luma histogram, own whole-bin
/// clip anchors, own post-clip tone histogram, own `(As, Ah)`.
fn oracle_frame_auto_amounts(
    frame: &[[f32; 4]],
    black_clip: f32,
    white_clip: f32,
) -> Option<(f32, f32)> {
    let mut raw = [0_u64; 256];
    let mut count = 0_u64;
    for pixel in frame {
        let Some(y) = oracle_luma(pixel) else {
            continue;
        };
        let yc = y.clamp(0.0, 1.0);
        raw[usize::from(oracle_quantize(yc))] += 1;
        count += 1;
    }
    if count == 0 {
        return None;
    }
    let (lo_bin, hi_bin) = oracle_trim_bins(&raw, count, black_clip, white_clip);
    let lo = f32::from(lo_bin) / 255.0;
    let hi = f32::from(hi_bin) / 255.0;
    let mut tone_histogram = [0_u64; 256];
    for pixel in frame {
        let Some(y) = oracle_luma(pixel) else {
            continue;
        };
        let yc = y.clamp(0.0, 1.0);
        let stretched = if hi > lo {
            ((yc - lo) / (hi - lo)).clamp(0.0, 1.0)
        } else {
            yc
        };
        tone_histogram[usize::from(oracle_quantize(stretched))] += 1;
    }
    let mut dark = 0_u64;
    let mut bright = 0_u64;
    for (bin, sample_count) in tone_histogram.iter().enumerate() {
        let bin_tone = bin as f32 / 255.0;
        if bin_tone < 0.25 {
            dark += *sample_count;
        }
        if bin_tone > 0.75 {
            bright += *sample_count;
        }
    }
    let denominator = count as f32;
    let shadow = (100.0 * (dark as f32 / denominator) / 0.50).clamp(0.0, 100.0);
    let highlight = (100.0 * (bright as f32 / denominator) / 0.50).clamp(0.0, 100.0);
    Some((shadow, highlight))
}

fn oracle_scene_histogram(frame: &[[f32; 4]]) -> ([[u64; 256]; 3], u64) {
    let mut rgb = [[0_u64; 256]; 3];
    let mut eligible = 0_u64;
    for pixel in frame {
        if oracle_luma(pixel).is_none() {
            continue;
        }
        eligible += 1;
        for (channel, histogram) in rgb.iter_mut().enumerate() {
            histogram[usize::from(oracle_quantize(pixel[channel]))] += 1;
        }
    }
    (rgb, eligible)
}

fn oracle_scene_score(
    first: &([[u64; 256]; 3], u64),
    second: &([[u64; 256]; 3], u64),
) -> Option<f64> {
    if first.1 == 0 || second.1 == 0 {
        return None;
    }
    let mut total = 0.0_f64;
    for channel in 0..3 {
        let mut first_cumulative = 0_u64;
        let mut second_cumulative = 0_u64;
        for bin in 0..255 {
            first_cumulative += first.0[channel][bin];
            second_cumulative += second.0[channel][bin];
            let first_fraction = first_cumulative as f64 / first.1 as f64;
            let second_fraction = second_cumulative as f64 / second.1 as f64;
            total += (first_fraction - second_fraction).abs();
        }
    }
    Some((total / (3.0 * 255.0)).clamp(0.0, 1.0))
}

fn oracle_cut(
    first: &([[u64; 256]; 3], u64),
    second: &([[u64; 256]; 3], u64),
    threshold: f32,
) -> bool {
    if threshold == 0.0 {
        return false;
    }
    match oracle_scene_score(first, second) {
        None => true,
        Some(score) => score >= f64::from(threshold),
    }
}

fn oracle_contributing_run(
    frames: &[&Vec<[f32; 4]>],
    current_index: usize,
    scene_detection: f32,
) -> (usize, usize) {
    if scene_detection == 0.0 {
        return (0, frames.len() - 1);
    }
    let histograms = frames.iter().map(|frame| oracle_scene_histogram(frame)).collect::<Vec<_>>();
    let mut start = current_index;
    while start > 0 && !oracle_cut(&histograms[start - 1], &histograms[start], scene_detection) {
        start -= 1;
    }
    let mut end = current_index;
    while end + 1 < frames.len()
        && !oracle_cut(&histograms[end], &histograms[end + 1], scene_detection)
    {
        end += 1;
    }
    (start, end)
}

/// Oracle for the run-averaged automatic amounts, or the manual pair.
fn oracle_amounts(
    frames: &[&Vec<[f32; 4]>],
    current_index: usize,
    parameters: &ShadowHighlightParameters,
) -> (f32, f32) {
    if !parameters.auto_amounts {
        return (parameters.shadow_amount, parameters.highlight_amount);
    }
    let (start, end) = oracle_contributing_run(frames, current_index, parameters.scene_detection);
    let mut shadow_sum = 0.0_f64;
    let mut highlight_sum = 0.0_f64;
    let mut samples = 0_u64;
    for frame in &frames[start..=end] {
        if let Some((shadow, highlight)) =
            oracle_frame_auto_amounts(frame, parameters.black_clip, parameters.white_clip)
        {
            shadow_sum += f64::from(shadow);
            highlight_sum += f64::from(highlight);
            samples += 1;
        }
    }
    assert!(
        samples > 0,
        "current frame contributes at least one amount sample"
    );
    (
        (shadow_sum / samples as f64) as f32,
        (highlight_sum / samples as f64) as f32,
    )
}

/// Oracle temporal output: independently pooled auto amounts fed as the manual
/// amounts to the already-oracle-tested Stage-A current-frame kernel. Black/
/// white clip anchors, box means, midtone contrast and blend stay current-frame.
fn oracle_temporal_output(
    frames: &[&Vec<[f32; 4]>],
    current_index: usize,
    parameters: &ShadowHighlightParameters,
) -> Vec<[f32; 4]> {
    let (shadow, highlight) = oracle_amounts(frames, current_index, parameters);
    let mut manual = *parameters;
    manual.auto_amounts = false;
    manual.shadow_amount = shadow;
    manual.highlight_amount = highlight;
    manual.temporal_smoothing = 0.0;
    manual.scene_detection = 0.0;
    let grade = ShadowHighlightGrade::new(manual, WS).expect("manual oracle grade");
    let mut pixels = frames[current_index].clone();
    crate::shadow_highlight_frame_f32(&mut pixels, WIDTH, HEIGHT, &grade).expect("static oracle");
    pixels
}

fn static_current_only(current: &[[f32; 4]], grade: &ShadowHighlightGrade) -> Vec<[f32; 4]> {
    let mut pixels = current.to_vec();
    let static_grade = ShadowHighlightGrade::new(
        ShadowHighlightParameters {
            temporal_smoothing: 0.0,
            scene_detection: 0.0,
            ..*grade.parameters()
        },
        WS,
    )
    .expect("static equivalent grade");
    crate::shadow_highlight_frame_f32(&mut pixels, WIDTH, HEIGHT, &static_grade)
        .expect("static equivalent kernel");
    pixels
}

fn static_manual_only(
    current: &[[f32; 4]],
    grade: &ShadowHighlightGrade,
    shadow: f32,
    highlight: f32,
) -> Vec<[f32; 4]> {
    let mut pixels = current.to_vec();
    let manual = ShadowHighlightGrade::new(
        ShadowHighlightParameters {
            auto_amounts: false,
            shadow_amount: shadow,
            highlight_amount: highlight,
            temporal_smoothing: 0.0,
            scene_detection: 0.0,
            ..*grade.parameters()
        },
        WS,
    )
    .expect("manual equivalent grade");
    crate::shadow_highlight_frame_f32(&mut pixels, WIDTH, HEIGHT, &manual)
        .expect("manual equivalent kernel");
    pixels
}

// ---------------------------------------------------------------------------
// Deterministic test frames with distinct auto-amount evidence
// ---------------------------------------------------------------------------

/// Mostly-dark frame: high shadow mass, low highlight mass.
fn dark_frame() -> Vec<[f32; 4]> {
    let mut frame = vec![[0.08_f32, 0.07, 0.09, 1.0]; WIDTH * HEIGHT];
    frame[3] = [0.9, 0.9, 0.9, 1.0];
    frame[11] = [0.2, 0.18, 0.16, 1.0];
    frame
}

/// Mixed frame: spread across shadow/mid/highlight tones.
fn mixed_frame() -> Vec<[f32; 4]> {
    let mut frame = Vec::with_capacity(WIDTH * HEIGHT);
    for index in 0..WIDTH * HEIGHT {
        let value = 0.06 + 0.90 * (index as f32) / ((WIDTH * HEIGHT - 1) as f32);
        let tint = (index % 5) as f32 * 0.01;
        frame.push([value, (value + tint).min(1.0), (value - tint).max(0.0), 1.0]);
    }
    frame
}

/// Mostly-bright frame: high highlight mass, low shadow mass.
fn bright_frame() -> Vec<[f32; 4]> {
    let mut frame = vec![[0.84_f32, 0.86, 0.88, 1.0]; WIDTH * HEIGHT];
    frame[4] = [0.1, 0.09, 0.08, 0.0];
    frame[13] = [0.2, 0.3, 0.4, 1.0];
    frame
}

/// High-key narrow scene variation that must NOT cut at 0.3.
fn high_scene_a() -> Vec<[f32; 4]> {
    (0..WIDTH * HEIGHT)
        .map(|index| {
            let v = 0.72 + 0.04 * (index % 4) as f32;
            [v, v, v, 1.0]
        })
        .collect()
}

fn high_scene_b() -> Vec<[f32; 4]> {
    (0..WIDTH * HEIGHT)
        .map(|index| {
            let v = 0.76 + 0.04 * (index % 4) as f32;
            [v, v, v, 1.0]
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Schema counts, tags, cost/scratch/requirements and single-frame refusals
// ---------------------------------------------------------------------------

#[test]
fn b01_schema_counts_tags_cost_scratch_requirements_and_single_frame_refusals() {
    let builtins = effect_library_types()
        .into_iter()
        .filter(|effect| !matches!(effect, EffectType::External(_)))
        .count();
    assert_eq!(
        builtins,
        crate::EXPECTED_BUILTIN_COUNT,
        "COL-14 Stage B adds no EffectType; CMT-07 adds the 190th; COL-01 the 191st"
    );
    let fresh = EffectNode::with_defaults(EffectType::HighlightRecovery);
    assert_eq!(fresh.properties.iter().count(), 17);
    let fresh_grade = crate::shadow_highlight_grade_from_node(&fresh, TimelineTime::ZERO, WS)
        .expect("fresh grade")
        .expect("v2 dialect");
    assert!(!fresh_grade.parameters().auto_amounts);
    assert_eq!(fresh_grade.temporal_smoothing_seconds(), 0.0);
    assert_eq!(fresh_grade.scene_detection(), 0.0);

    // Stage-A op remains tag/shape 198 and its 58-byte hash payload.
    let static_op = EffectRenderOp::ShadowHighlight { grade: fresh_grade };
    assert_eq!(op_hash_tag(&static_op), 198);
    assert_eq!(shape_tag(&static_op), 198);
    assert_eq!(recording_hash_bytes(&static_op).len(), 58);
    assert_eq!(static_op.estimated_cost(), 8);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&static_op),
        2
    );
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&static_op),
        2
    );

    let temporal_grade = ShadowHighlightGrade::new(
        ShadowHighlightParameters {
            auto_amounts: true,
            temporal_smoothing: 0.1,
            scene_detection: 0.25,
            blend_with_original: 35.0,
            ..Default::default()
        },
        WS,
    )
    .expect("temporal grade");
    let plan = AutoCorrectTemporalPlan::new(
        [
            tt(-1, 25),
            TimelineTime::ZERO,
            tt(1, 25),
            TimelineTime::ZERO,
            TimelineTime::ZERO,
        ],
        3,
    )
    .expect("plan");
    let temporal_op = EffectRenderOp::ShadowHighlightTemporal { grade: temporal_grade, plan };
    assert_eq!(op_hash_tag(&temporal_op), 200);
    assert_eq!(shape_tag(&temporal_op), 200);
    assert_eq!(temporal_op.estimated_cost(), 10, "8 + (N - 1) for N = 3");
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&temporal_op),
        2
    );
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frame_upper_bound(&temporal_op),
        2
    );
    assert!(crate::gpu_pipeline::spatial_pass_for(&temporal_op).is_none());
    assert_eq!(
        temporal_op.cache_policy(),
        crate::EffectCachePolicy::Deterministic
    );

    let requirements = crate::graph::render_op_requirements(&temporal_op);
    assert_eq!(requirements.execution_modes, EffectExecutionModes::CPU_F32);
    assert_eq!(
        requirements.roi_from_effect_input,
        EffectRoiPropagation::FullFrame
    );
    assert_eq!(requirements.determinism, EffectDeterminism::Deterministic);
    assert_eq!(
        requirements.resource_lifetime,
        crate::EffectResourceLifetime::Frame
    );
    assert_eq!(
        requirements.temporal_input,
        EffectTemporalInputExtent {
            past: EffectTemporalSpan::Finite(tt(1, 25)),
            future: EffectTemporalSpan::Finite(tt(1, 25)),
        }
    );
    let one = AutoCorrectTemporalPlan::new([TimelineTime::ZERO; 5], 1).expect("one sample");
    let one_op = EffectRenderOp::ShadowHighlightTemporal { grade: temporal_grade, plan: one };
    assert_eq!(one_op.estimated_cost(), 8);
    assert_eq!(
        crate::graph::render_op_requirements(&one_op).temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );

    // Operation names exist in all diagnostics registries.
    assert_eq!(
        crate::execution::effect_render_op_name(&temporal_op),
        "shadow_highlight_temporal"
    );
    assert_eq!(
        crate::gpu_plan::operation_name(&temporal_op),
        "shadow_highlight_temporal"
    );
    assert_eq!(
        crate::temporal_execution::render_op_name(&temporal_op),
        "shadow_highlight_temporal"
    );
    assert_eq!(shape_tag(&temporal_op), 200);
    assert_ne!(op_hash_tag(&temporal_op), op_hash_tag(&static_op));

    // U8 dispatch refuses the temporal op typed without mutating pixels.
    let mut u8_pixels = vec![0_u8; WIDTH * HEIGHT * 4];
    let error = crate::adjustment::apply_render_op(
        &mut u8_pixels,
        WIDTH as u32,
        HEIGHT as u32,
        &temporal_op,
        0,
    )
    .expect_err("u8 dispatch must refuse temporal Shadow/Highlight");
    assert!(matches!(
        error,
        crate::EffectExecutionError::InvalidRenderParameter {
            op: "shadow_highlight_temporal",
            parameter: "requires_float32"
        }
    ));

    // Single-frame Float32 dispatch (full and partial) refuses typed before
    // touching pixels: only the temporal executor may run this op.
    let mut pixels = vec![[0.2_f32, 0.4, 0.6, 1.0]; WIDTH * HEIGHT];
    let original = bits_of_slice(&pixels);
    let error = crate::adjustment::apply_render_op_f32_controlled(
        &mut pixels,
        WIDTH as u32,
        HEIGHT as u32,
        ImageSampling::UNIT_SQUARE,
        &temporal_op,
        0,
        &mut || Ok::<(), ()>(()),
    )
    .expect_err("single-frame Float32 dispatch must refuse the temporal op");
    assert!(matches!(
        error,
        crate::adjustment::ControlledRenderOpF32Error::ShadowHighlight(
            ShadowHighlightError::TemporalWindowRequired
        )
    ));
    assert_eq!(bits_of_slice(&pixels), original);
    let mut partial = vec![[0.2_f32, 0.4, 0.6, 1.0]; 4];
    let partial_original = bits_of_slice(&partial);
    let error = crate::adjustment::apply_render_op_f32_region_controlled(
        &mut partial,
        crate::adjustment::EffectRasterRegion::new(WIDTH as u32, HEIGHT as u32, 2, 1, 4, 2),
        ImageSampling::UNIT_SQUARE,
        &temporal_op,
        0,
        &mut || Ok::<(), ()>(()),
    )
    .expect_err("partial single-frame dispatch must refuse the temporal op");
    assert!(matches!(
        error,
        crate::adjustment::ControlledRenderOpF32Error::ShadowHighlight(
            ShadowHighlightError::TemporalWindowRequired
        )
    ));
    assert_eq!(bits_of_slice(&partial), partial_original);
}

// ---------------------------------------------------------------------------
// Dialect, builder node-presence rule, prepared contract and placement
// ---------------------------------------------------------------------------

#[test]
fn b02_dialect_builder_node_presence_and_prepared_temporal_contract() {
    let duration = tt(1, 1);
    let expected_finite = EffectTemporalInputExtent {
        past: EffectTemporalSpan::Finite(duration),
        future: EffectTemporalSpan::Finite(duration),
    };

    // Fresh Stage-B default: 17 keys, but Auto Amounts is off and smoothing is
    // zero, so it stays on the static Stage-A op/current-frame contract.
    let fresh = EffectNode::with_defaults(EffectType::HighlightRecovery);
    assert_eq!(
        crate::shadow_highlight_dialect(&fresh),
        Ok(crate::ShadowHighlightDialect::ShadowHighlightTemporal)
    );
    let program = prepare_program(std::slice::from_ref(&fresh), TimelineTime::ZERO, duration);
    let default_graph = program.evaluate(tt(10, 25)).expect("default graph");
    assert_eq!(static_nodes(&default_graph).len(), 1);
    assert!(temporal_nodes(&default_graph).is_empty());
    assert_eq!(
        stage_contract(&default_graph).temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert!(!default_graph.requires_primary_temporal_execution());

    // A valid Stage-A 15-key bag compiles to the unchanged Stage-A op and
    // current-frame contract: temporal-off by structural omission.
    let mut stage_a = fresh.clone();
    for parameter in crate::SHADOW_HIGHLIGHT_TEMPORAL_PARAMETER_IDS {
        let stored = stage_a
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.parameter_id() == &property_id(parameter))
            .map(|(path, _)| path.to_owned())
            .expect("fresh temporal path");
        assert!(stage_a.properties.remove_property(&stored).is_some());
    }
    assert_eq!(stage_a.properties.iter().count(), 15);
    assert_eq!(
        crate::shadow_highlight_dialect(&stage_a),
        Ok(crate::ShadowHighlightDialect::ShadowHighlight)
    );
    let stage_a_program =
        prepare_program(std::slice::from_ref(&stage_a), TimelineTime::ZERO, duration);
    let stage_a_graph = stage_a_program.evaluate(tt(10, 25)).expect("Stage-A graph");
    assert_eq!(static_nodes(&stage_a_graph).len(), 1);
    assert!(temporal_nodes(&stage_a_graph).is_empty());
    assert_eq!(
        stage_contract(&stage_a_graph).temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert!(!stage_a_graph.requires_primary_temporal_execution());

    // Static nonzero smoothing + Auto Amounts off: the temporal keys are valid
    // but inert, so the builder still emits the Stage-A op, current contract.
    let inert = shadow_effect(&[
        ("auto_amounts", boolean(false)),
        ("temporal_smoothing", float(2.0)),
        ("scene_detection", float(0.75)),
    ]);
    let inert_program = prepare_program(std::slice::from_ref(&inert), TimelineTime::ZERO, duration);
    let inert_graph = inert_program.evaluate(tt(10, 25)).expect("inert graph");
    assert_eq!(static_nodes(&inert_graph).len(), 1);
    assert!(temporal_nodes(&inert_graph).is_empty());
    assert_eq!(
        stage_contract(&inert_graph).temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );

    // Auto Amounts on but smoothing zero (scene-only / threshold-only): scene
    // detection is inert without smoothing, so static Stage-A op and contract.
    let scene_only = shadow_effect(&[
        ("auto_amounts", boolean(true)),
        ("temporal_smoothing", float(0.0)),
        ("scene_detection", float(0.8)),
    ]);
    let scene_only_program = prepare_program(
        std::slice::from_ref(&scene_only),
        TimelineTime::ZERO,
        duration,
    );
    let scene_only_graph = scene_only_program.evaluate(tt(10, 25)).expect("scene-only graph");
    assert_eq!(static_nodes(&scene_only_graph).len(), 1);
    assert!(temporal_nodes(&scene_only_graph).is_empty());
    assert_eq!(
        stage_contract(&scene_only_graph).temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );

    // Static auto + nonzero smoothing emits the temporal op at every owner
    // instant with exact shifts and the finite symmetric per-instance contract.
    let active = temporal_effect(
        0.5,
        &[
            ("shadow_amount", float(60.0)),
            ("shadow_radius", float(2.0)),
            ("highlight_tonal_width", float(70.0)),
            ("blend_with_original", float(35.0)),
            ("scene_detection", float(0.25)),
        ],
    );
    let active_program =
        prepare_program(std::slice::from_ref(&active), TimelineTime::ZERO, duration);
    for (time, expected_shifts) in [
        (
            tt(10, 25),
            vec![
                tt(-6, 25),
                tt(-1, 25),
                TimelineTime::ZERO,
                tt(1, 25),
                tt(6, 25),
            ],
        ),
        (
            TimelineTime::ZERO,
            vec![TimelineTime::ZERO, tt(1, 25), tt(6, 25)],
        ),
        (tt(24, 25), vec![tt(-6, 25), tt(-1, 25), TimelineTime::ZERO]),
    ] {
        let graph = active_program.evaluate(time).expect("temporal graph");
        let nodes = temporal_nodes(&graph);
        assert_eq!(nodes.len(), 1);
        assert!(static_nodes(&graph).is_empty());
        assert_eq!(nodes[0].2.shifts(), expected_shifts.as_slice());
        assert_eq!(nodes[0].1.temporal_smoothing_seconds(), 0.5);
        assert_eq!(nodes[0].1.scene_detection(), 0.25);
        assert_eq!(nodes[0].1.parameters().shadow_amount, 60.0);
        let contract = stage_contract(&graph);
        assert_eq!(contract.temporal_input, expected_finite);
        assert_eq!(contract.execution_modes, EffectExecutionModes::CPU_F32);
        assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
        assert!(graph.requires_primary_temporal_execution());
        assert_eq!(
            graph.primary_temporal_input_extent().expect("extent"),
            expected_finite
        );
        assert_eq!(
            graph.execution_envelope().aggregate().temporal_input,
            expected_finite
        );
    }

    // A statically 100% blend is the universal identity: no node and no
    // temporal capability even with auto on and nonzero smoothing.
    let identity = temporal_effect(2.0, &[("blend_with_original", float(100.0))]);
    let identity_program = prepare_program(
        std::slice::from_ref(&identity),
        TimelineTime::ZERO,
        duration,
    );
    let identity_graph = identity_program.evaluate(tt(10, 25)).expect("identity graph");
    assert!(identity_graph.graph().is_identity());
    assert!(temporal_nodes(&identity_graph).is_empty());
    assert!(static_nodes(&identity_graph).is_empty());
    assert_eq!(
        identity_graph.primary_temporal_input_extent().expect("extent"),
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert!(!identity_graph.requires_primary_temporal_execution());

    // Animated smoothing owns the temporal node at W == 0 with a one-sample
    // plan, while the instance contract stays finite symmetric.
    let mut animated = temporal_effect(0.0, &[("shadow_amount", float(60.0))]);
    animate_float(
        &mut animated,
        "temporal_smoothing",
        &[(TimelineTime::ZERO, 0.0), (tt(2, 25), 0.1)],
    );
    let animated_program = prepare_program(
        std::slice::from_ref(&animated),
        TimelineTime::ZERO,
        duration,
    );
    let zero_graph = animated_program.evaluate(TimelineTime::ZERO).expect("animated zero");
    let zero_nodes = temporal_nodes(&zero_graph);
    assert_eq!(
        zero_nodes.len(),
        1,
        "animated smoothing always owns the temporal node"
    );
    assert_eq!(zero_nodes[0].2.shifts(), &[TimelineTime::ZERO]);
    assert_eq!(stage_contract(&zero_graph).temporal_input, expected_finite);
    assert!(zero_graph.requires_primary_temporal_execution());
    let two_graph = animated_program.evaluate(tt(2, 25)).expect("animated nonzero");
    let two_nodes = temporal_nodes(&two_graph);
    assert_eq!(two_nodes.len(), 1);
    assert_eq!(
        two_nodes[0].2.shifts(),
        &[tt(-1, 25), TimelineTime::ZERO, tt(1, 25)]
    );

    // Animated auto_amounts with static smoothing: at an auto=false instant the
    // node remains present (stable presence) but its plan collapses to the
    // one-sample current window, so no neighbour is read and the manual path
    // is inert; at auto=true the full window resolves.
    let mut animated_auto = temporal_effect(0.5, &[("shadow_amount", float(60.0))]);
    animate_bool(
        &mut animated_auto,
        "auto_amounts",
        &[(TimelineTime::ZERO, false), (tt(2, 25), true)],
    );
    let animated_auto_program = prepare_program(
        std::slice::from_ref(&animated_auto),
        TimelineTime::ZERO,
        duration,
    );
    let auto_off_graph = animated_auto_program
        .evaluate(TimelineTime::ZERO)
        .expect("auto-off temporal graph");
    let auto_off_nodes = temporal_nodes(&auto_off_graph);
    assert_eq!(
        auto_off_nodes.len(),
        1,
        "animated auto keeps the temporal node"
    );
    assert!(!auto_off_nodes[0].1.parameters().auto_amounts);
    assert_eq!(auto_off_nodes[0].2.shifts(), &[TimelineTime::ZERO]);
    assert_eq!(
        stage_contract(&auto_off_graph).temporal_input,
        expected_finite
    );
    assert!(auto_off_graph.requires_primary_temporal_execution());
    let auto_on_graph = animated_auto_program.evaluate(tt(2, 25)).expect("auto-on graph");
    let auto_on_nodes = temporal_nodes(&auto_on_graph);
    assert_eq!(auto_on_nodes.len(), 1);
    assert!(auto_on_nodes[0].1.parameters().auto_amounts);
    assert_eq!(
        auto_on_nodes[0].2.shifts(),
        &[
            tt(-2, 25),
            tt(-1, 25),
            TimelineTime::ZERO,
            tt(1, 25),
            tt(6, 25)
        ]
    );

    // Animated smoothing with static auto=false never becomes temporal: the
    // temporal capability is gated by Auto Amounts.
    let mut never = shadow_effect(&[
        ("auto_amounts", boolean(false)),
        ("temporal_smoothing", float(0.0)),
    ]);
    animate_float(
        &mut never,
        "temporal_smoothing",
        &[(TimelineTime::ZERO, 0.0), (tt(2, 25), 0.5)],
    );
    let never_program = prepare_program(std::slice::from_ref(&never), TimelineTime::ZERO, duration);
    for time in [TimelineTime::ZERO, tt(2, 25), tt(10, 25)] {
        let graph = never_program.evaluate(time).expect("never temporal graph");
        assert_eq!(static_nodes(&graph).len(), 1);
        assert!(temporal_nodes(&graph).is_empty());
        assert_eq!(
            stage_contract(&graph).temporal_input,
            EffectTemporalInputExtent::CURRENT_FRAME
        );
        assert!(!graph.requires_primary_temporal_execution());
    }

    // An animated blend resolving to 100 at this instant keeps the temporal
    // node for a temporal-capable instance (no silent node disappearance).
    let mut animated_blend = temporal_effect(0.5, &[("shadow_amount", float(60.0))]);
    animate_float(
        &mut animated_blend,
        "blend_with_original",
        &[(TimelineTime::ZERO, 100.0), (tt(2, 25), 35.0)],
    );
    let blend_program = prepare_program(
        std::slice::from_ref(&animated_blend),
        TimelineTime::ZERO,
        duration,
    );
    let blend_identity = blend_program.evaluate(TimelineTime::ZERO).expect("blend identity");
    let nodes = temporal_nodes(&blend_identity);
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].1.parameters().blend_with_original, 100.0);
    assert_eq!(
        stage_contract(&blend_identity).temporal_input,
        expected_finite
    );

    // Animated scene_detection only matters with active smoothing; it is
    // resolved at the output time and hashed into the temporal grade.
    let mut animated_scene = temporal_effect(0.1, &[("shadow_amount", float(60.0))]);
    animate_float(
        &mut animated_scene,
        "scene_detection",
        &[(TimelineTime::ZERO, 0.0), (tt(2, 25), 0.5)],
    );
    let scene_program = prepare_program(
        std::slice::from_ref(&animated_scene),
        TimelineTime::ZERO,
        duration,
    );
    let scene0 = temporal_nodes(&scene_program.evaluate(TimelineTime::ZERO).expect("scene 0"));
    let scene2 = temporal_nodes(&scene_program.evaluate(tt(2, 25)).expect("scene 2"));
    assert_eq!(scene0.len(), 1);
    assert_eq!(scene2.len(), 1);
    assert_eq!(scene0[0].1.scene_detection(), 0.0);
    assert_eq!(scene2[0].1.scene_detection(), 0.5);

    // Owner time must be inside the half-open frame range for a temporal
    // instance; the builder fails closed rather than clamping.
    for time in [tt(1, 1), tt(25, 25), tt(-1, 25)] {
        let error = match active_program.evaluate(time) {
            Ok(_) => panic!("out-of-range output time unexpectedly compiled"),
            Err(error) => error,
        };
        assert!(
            matches!(
                error,
                EffectGraphBuildError::InvalidAuthorState { ref reason, .. }
                    if reason.contains("shadow/highlight temporal window")
            ),
            "{error:?}"
        );
    }

    // Namespaced placement keeps the temporal dialect, grade and plan intact;
    // editing by definition-stable parameter id reaches the temporal op.
    let mut placed = temporal_effect(0.5, &[("shadow_amount", float(60.0))]);
    placed.instantiate_for_clip("高光恢复".to_owned());
    assert!(placed
        .properties
        .iter()
        .all(|(stored, _)| stored.contains("highlight_recovery")));
    assert_eq!(
        crate::shadow_highlight_dialect(&placed),
        Ok(crate::ShadowHighlightDialect::ShadowHighlightTemporal)
    );
    placed
        .set_static_value_by_parameter(&property_id("scene_detection"), float(0.4))
        .expect("set placed scene_detection");
    let placed_program =
        prepare_program(std::slice::from_ref(&placed), TimelineTime::ZERO, duration);
    let placed_graph = placed_program.evaluate(tt(10, 25)).expect("placed graph");
    let placed_nodes = temporal_nodes(&placed_graph);
    assert_eq!(placed_nodes.len(), 1);
    assert_eq!(placed_nodes[0].1.scene_detection(), 0.4);
    assert_eq!(placed_nodes[0].1.parameters().shadow_amount, 60.0);
    assert_eq!(
        crate::shadow_highlight_grade_from_node(&placed, tt(10, 25), WS)
            .expect("placed grade")
            .expect("placed v2")
            .scene_detection(),
        0.4
    );
}

// ---------------------------------------------------------------------------
// Hash and shape sensitivity
// ---------------------------------------------------------------------------

#[test]
fn b03_temporal_hash_covers_all_controls_scene_and_exact_plan_ignores_trailing() {
    let plan = AutoCorrectTemporalPlan::new(
        [
            tt(-1, 25),
            TimelineTime::ZERO,
            tt(1, 25),
            TimelineTime::ZERO,
            TimelineTime::ZERO,
        ],
        3,
    )
    .expect("plan");
    let base_parameters = ShadowHighlightParameters {
        auto_amounts: true,
        temporal_smoothing: 0.5,
        scene_detection: 0.25,
        blend_with_original: 35.0,
        shadow_amount: 60.0,
        highlight_amount: 20.0,
        ..Default::default()
    };
    let grade = ShadowHighlightGrade::new(base_parameters, WS).expect("grade");
    let base = EffectRenderOp::ShadowHighlightTemporal { grade, plan };
    let base_bytes = recording_hash_bytes(&base);
    assert_eq!(base_bytes[0], 200, "Stage-B hash tag is 200");
    assert_eq!(
        base_bytes.len(),
        1 + 1 + 13 * 4 + 3 * 4 + 1 + 3 * 16,
        "tag + bool + 13 floats + 3 coefficients + plan len + 3 exact shifts"
    );
    assert_eq!(
        shape_tag(&base),
        200,
        "Stage-B shape tag is 200 is next free 201"
    );
    assert_eq!(base.estimated_cost(), 10);
    let base_hash = full_hash(&base);

    // Every one of the 14 controls changes the temporal identity: 1 Bool and
    // 13 Floats (eleven Stage-A + temporal_smoothing + scene_detection).
    let mut changed: Vec<(&str, ShadowHighlightParameters)> = vec![(
        "auto_amounts",
        ShadowHighlightParameters { auto_amounts: false, ..base_parameters },
    )];
    for (name, parameters) in [
        (
            "shadow_amount",
            ShadowHighlightParameters { shadow_amount: 61.0, ..base_parameters },
        ),
        (
            "highlight_amount",
            ShadowHighlightParameters { highlight_amount: 21.0, ..base_parameters },
        ),
        (
            "shadow_tonal_width",
            ShadowHighlightParameters { shadow_tonal_width: 51.0, ..base_parameters },
        ),
        (
            "shadow_radius",
            ShadowHighlightParameters { shadow_radius: 31.0, ..base_parameters },
        ),
        (
            "highlight_tonal_width",
            ShadowHighlightParameters { highlight_tonal_width: 51.0, ..base_parameters },
        ),
        (
            "highlight_radius",
            ShadowHighlightParameters { highlight_radius: 31.0, ..base_parameters },
        ),
        (
            "color_correction",
            ShadowHighlightParameters { color_correction: 21.0, ..base_parameters },
        ),
        (
            "midtone_contrast",
            ShadowHighlightParameters { midtone_contrast: 1.0, ..base_parameters },
        ),
        (
            "black_clip",
            ShadowHighlightParameters { black_clip: 0.02, ..base_parameters },
        ),
        (
            "white_clip",
            ShadowHighlightParameters { white_clip: 0.02, ..base_parameters },
        ),
        (
            "blend_with_original",
            ShadowHighlightParameters { blend_with_original: 36.0, ..base_parameters },
        ),
        (
            "temporal_smoothing",
            ShadowHighlightParameters { temporal_smoothing: 0.6, ..base_parameters },
        ),
        (
            "scene_detection",
            ShadowHighlightParameters { scene_detection: 0.3, ..base_parameters },
        ),
    ] {
        changed.push((name, parameters));
    }
    assert_eq!(changed.len(), 14, "one Bool + thirteen Floats");
    for (name, parameters) in &changed {
        let changed_grade = ShadowHighlightGrade::new(*parameters, WS).expect("changed grade");
        assert_ne!(changed_grade, grade, "{name} changes the grade");
        let changed_op = EffectRenderOp::ShadowHighlightTemporal { grade: changed_grade, plan };
        let changed_bytes = recording_hash_bytes(&changed_op);
        assert_ne!(
            changed_bytes, base_bytes,
            "{name} changes the temporal hash"
        );
        assert_eq!(changed_bytes[0], 200, "{name} keeps tag 200");
        assert_eq!(shape_tag(&changed_op), 200);
        assert_ne!(full_hash(&changed_op), base_hash, "{name} full hash");
        // The temporal-off Stage-A hash deliberately excludes the two temporal
        // controls, so it is shared by every temporal setting.
        let static_a = EffectRenderOp::ShadowHighlight {
            grade: ShadowHighlightGrade::new(base_parameters, WS).expect("static grade"),
        };
        let static_b = EffectRenderOp::ShadowHighlight {
            grade: ShadowHighlightGrade::new(*parameters, WS).expect("static changed"),
        };
        if matches!(*name, "temporal_smoothing" | "scene_detection") {
            assert_eq!(
                recording_hash_bytes(&static_a),
                recording_hash_bytes(&static_b),
                "{name} is inert in the temporal-off Stage-A hash"
            );
        }
    }

    // Plan shifts, length and clamping all change the temporal identity.
    for changed_plan in [
        AutoCorrectTemporalPlan::new(
            [
                tt(-2, 25),
                TimelineTime::ZERO,
                tt(2, 25),
                TimelineTime::ZERO,
                TimelineTime::ZERO,
            ],
            3,
        )
        .expect("outer shifts"),
        AutoCorrectTemporalPlan::new(
            [
                tt(-1, 25),
                TimelineTime::ZERO,
                tt(1, 25),
                TimelineTime::ZERO,
                TimelineTime::ZERO,
            ],
            2,
        )
        .expect("shorter prefix"),
        AutoCorrectTemporalPlan::new([TimelineTime::ZERO; 5], 1).expect("one sample"),
        AutoCorrectTemporalPlan::new(
            [
                TimelineTime::ZERO,
                tt(1, 25),
                tt(6, 25),
                TimelineTime::ZERO,
                TimelineTime::ZERO,
            ],
            3,
        )
        .expect("clamped first-frame"),
        AutoCorrectTemporalPlan::new(
            [
                tt(-3, 25),
                tt(-1, 25),
                TimelineTime::ZERO,
                tt(1, 25),
                tt(3, 25),
            ],
            5,
        )
        .expect("five samples"),
    ] {
        let op = EffectRenderOp::ShadowHighlightTemporal { grade, plan: changed_plan };
        assert_ne!(
            full_hash(&op),
            base_hash,
            "plan {changed_plan:?} must change identity"
        );
        assert_eq!(recording_hash_bytes(&op)[0], 200);
        assert_eq!(shape_tag(&op), 200);
        assert_eq!(op.estimated_cost(), 8 + u32::from(changed_plan.len()) - 1);
        assert_eq!(
            recording_hash_bytes(&op).len(),
            66 + 1 + usize::from(changed_plan.len()) * 16
        );
    }

    // Trailing slots beyond `len` are unused by equality, hash, shape and cost.
    let trailing_a = AutoCorrectTemporalPlan::new(
        [
            tt(-1, 25),
            TimelineTime::ZERO,
            tt(1, 25),
            TimelineTime::ZERO,
            TimelineTime::ZERO,
        ],
        3,
    )
    .expect("plan a");
    let trailing_b = AutoCorrectTemporalPlan::new(
        [
            tt(-1, 25),
            TimelineTime::ZERO,
            tt(1, 25),
            tt(7, 25),
            tt(9, 25),
        ],
        3,
    )
    .expect("plan b with arbitrary trailing slots");
    assert_eq!(trailing_a, trailing_b);
    assert_eq!(
        full_hash(&EffectRenderOp::ShadowHighlightTemporal { grade, plan: trailing_a }),
        full_hash(&EffectRenderOp::ShadowHighlightTemporal { grade, plan: trailing_b })
    );
}

// ---------------------------------------------------------------------------
// Temporal kernel oracle: pooled averages, scene cuts, inert auto=false, N=1
// ---------------------------------------------------------------------------

fn kernel_temporal(
    current: &[[f32; 4]],
    window: &[Vec<[f32; 4]>],
    current_index: usize,
    grade: &ShadowHighlightGrade,
) -> Vec<[f32; 4]> {
    let mut current = current.to_vec();
    let mut refs: Vec<Option<&[[f32; 4]]>> = Vec::with_capacity(window.len());
    for (index, sample) in window.iter().enumerate() {
        if index == current_index {
            refs.push(None);
        } else {
            refs.push(Some(sample.as_slice()));
        }
    }
    let mut checkpoint = || Ok::<(), ()>(());
    crate::shadow_highlight::apply_shadow_highlight_temporal_f32_controlled(
        &mut current,
        WIDTH,
        HEIGHT,
        &refs,
        current_index,
        grade,
        &mut checkpoint,
    )
    .expect("temporal kernel");
    current
}

#[test]
fn b04_kernel_pools_frame_auto_amounts_averages_the_contributing_run_and_keeps_clip_current() {
    // Three-sample middle window with distinct auto-amount evidence and
    // scene_detection=0: every signalled sample contributes. No scene logic
    // may drop any of them.
    let window = vec![dark_frame(), mixed_frame(), bright_frame()];
    let current_index = 1;
    let parameters = ShadowHighlightParameters {
        auto_amounts: true,
        shadow_amount: 0.0,
        highlight_amount: 0.0,
        shadow_tonal_width: 60.0,
        shadow_radius: 2.0,
        highlight_tonal_width: 60.0,
        highlight_radius: 3.0,
        color_correction: 45.0,
        midtone_contrast: 20.0,
        black_clip: 0.5,
        white_clip: 1.5,
        blend_with_original: 10.0,
        temporal_smoothing: 0.1,
        scene_detection: 0.0,
    };
    let grade = ShadowHighlightGrade::new(parameters, WS).expect("grade");
    let frame_refs: Vec<&Vec<[f32; 4]>> = window.iter().collect();
    let (as_avg, ah_avg) = oracle_amounts(&frame_refs, current_index, &parameters);
    let current_only = oracle_frame_auto_amounts(&mixed_frame(), 0.5, 1.5).expect("current auto");
    assert!(
        (as_avg - current_only.0).abs() > 1.0 || (ah_avg - current_only.1).abs() > 1.0,
        "the neighbours must actually change the averaged amounts: avg=({as_avg}, {ah_avg}) current={current_only:?}"
    );
    let expected = oracle_temporal_output(&frame_refs, current_index, &parameters);
    let expected_static = static_current_only(&mixed_frame(), &grade);
    let expected_manual = static_manual_only(&mixed_frame(), &grade, as_avg, ah_avg);
    assert_bits_equal(&expected, &expected_manual, "oracle manual equivalence");
    assert_ne!(
        bits_of_slice(&expected),
        bits_of_slice(&expected_static),
        "pooled amounts must differ from the current-frame-only auto path"
    );

    let actual = kernel_temporal(&mixed_frame(), &window, current_index, &grade);
    assert_bits_equal(&actual, &expected, "kernel vs independent pooling oracle");

    // Equal neighbour evidence (identical frames): every frame yields the same
    // per-frame auto amounts, so the run average equals the static auto result
    // and the output is bit-identical to Stage A.
    let identical = vec![mixed_frame(), mixed_frame(), mixed_frame()];
    let identical_grade = ShadowHighlightGrade::new(
        ShadowHighlightParameters {
            auto_amounts: true,
            temporal_smoothing: 0.1,
            scene_detection: 0.5,
            ..parameters
        },
        WS,
    )
    .expect("identical grade");
    let identical_actual = kernel_temporal(&mixed_frame(), &identical, 1, &identical_grade);
    let identical_static = static_current_only(&mixed_frame(), &identical_grade);
    assert_bits_equal(
        &identical_actual,
        &identical_static,
        "equal per-frame amounts reproduce Stage-A auto bit-for-bit",
    );

    // Scene cut BEFORE current (dark past vs high-key current/future at
    // threshold 0.3): the past frame is excluded, remaining {current, future}
    // average exactly; scene_detection=0 keeps all three and differs.
    let cut_before_window = vec![dark_frame(), high_scene_a(), high_scene_b()];
    let cut_before = ShadowHighlightGrade::new(
        ShadowHighlightParameters { scene_detection: 0.3, ..parameters },
        WS,
    )
    .expect("cut grade");
    let refs_before: Vec<&Vec<[f32; 4]>> = cut_before_window.iter().collect();
    let (run_start, run_end) = oracle_contributing_run(&refs_before, 1, 0.3);
    assert_eq!(
        (run_start, run_end),
        (1, 2),
        "dark past is a cut; future is same scene"
    );
    let expected_cut_before = oracle_temporal_output(&refs_before, 1, cut_before.parameters());
    let actual_cut_before = kernel_temporal(&high_scene_a(), &cut_before_window, 1, &cut_before);
    assert_bits_equal(
        &actual_cut_before,
        &expected_cut_before,
        "cut-before kernel vs oracle",
    );
    let no_cut = ShadowHighlightGrade::new(
        ShadowHighlightParameters { scene_detection: 0.0, ..parameters },
        WS,
    )
    .expect("no-cut grade");
    let all_expected = oracle_temporal_output(&refs_before, 1, &parameters);
    let all_actual = kernel_temporal(&high_scene_a(), &cut_before_window, 1, &no_cut);
    assert_bits_equal(&all_actual, &all_expected, "scene=0 pools all frames");
    assert_ne!(
        bits_of_slice(&actual_cut_before),
        bits_of_slice(&all_actual),
        "excluding the dark past must change the averaged amounts and output"
    );

    // Scene cut AFTER current (same-scene past/current, dark future): only the
    // past and current contribute; the future is excluded.
    let cut_after_window = vec![high_scene_a(), high_scene_b(), dark_frame()];
    let refs_after: Vec<&Vec<[f32; 4]>> = cut_after_window.iter().collect();
    let (run_start, run_end) = oracle_contributing_run(&refs_after, 1, 0.3);
    assert_eq!(
        (run_start, run_end),
        (0, 1),
        "dark future is a cut; past is same scene"
    );
    let expected_cut_after = oracle_temporal_output(&refs_after, 1, cut_before.parameters());
    let actual_cut_after = kernel_temporal(&high_scene_b(), &cut_after_window, 1, &cut_before);
    assert_bits_equal(
        &actual_cut_after,
        &expected_cut_after,
        "cut-after kernel vs oracle",
    );

    // Cut on both sides: the run is only the current frame, so the output is
    // exactly the Stage-A current-frame auto result despite a 3-sample plan.
    let isolated_window = vec![dark_frame(), high_scene_a(), dark_frame()];
    let isolated = kernel_temporal(&high_scene_a(), &isolated_window, 1, &cut_before);
    let isolated_static = static_current_only(&high_scene_a(), &cut_before);
    assert_bits_equal(
        &isolated,
        &isolated_static,
        "current-only contribution run equals static auto bit-for-bit",
    );
}

#[test]
fn b05_smoothing_inert_without_auto_amounts_and_scene_detection_only_modifies_active_smoothing() {
    let parameters = ShadowHighlightParameters {
        auto_amounts: false,
        shadow_amount: 70.0,
        highlight_amount: 30.0,
        shadow_tonal_width: 70.0,
        shadow_radius: 2.0,
        highlight_tonal_width: 70.0,
        highlight_radius: 2.0,
        color_correction: 20.0,
        midtone_contrast: 10.0,
        black_clip: 0.2,
        white_clip: 0.4,
        blend_with_original: 15.0,
        temporal_smoothing: 2.0,
        scene_detection: 0.75,
    };
    let grade = ShadowHighlightGrade::new(parameters, WS).expect("manual grade");
    let current = mixed_frame();
    let static_manual = static_current_only(&current, &grade);
    assert_bits_equal(
        &static_manual,
        &static_manual_only(&current, &grade, 70.0, 30.0),
        "manual static path",
    );
    // auto_amounts=false makes the whole temporal window inert: arbitrary
    // neighbour content and any scene threshold change neither pixels nor the
    // current-only result.
    let mut other_parameters = parameters;
    other_parameters.scene_detection = 0.0;
    let other_grade = ShadowHighlightGrade::new(other_parameters, WS).expect("other grade");
    for window in [
        vec![dark_frame(), mixed_frame(), bright_frame()],
        vec![bright_frame(), mixed_frame(), bright_frame()],
        vec![mixed_frame(), mixed_frame(), mixed_frame()],
    ] {
        let actual = kernel_temporal(&current, &window, 1, &grade);
        assert_bits_equal(
            &actual,
            &static_manual,
            "auto=false temporal kernel is inert",
        );
        let other = kernel_temporal(&current, &window, 1, &other_grade);
        assert_bits_equal(
            &other,
            &static_manual,
            "scene threshold irrelevant when auto=false",
        );
    }

    // A one-sample window with auto on and scene detection set is the current
    // frame only: identical to static auto.
    let auto_parameters = ShadowHighlightParameters {
        auto_amounts: true,
        temporal_smoothing: 0.1,
        scene_detection: 1.0,
        ..parameters
    };
    let auto_grade = ShadowHighlightGrade::new(auto_parameters, WS).expect("auto grade");
    let single_window = vec![current.clone()];
    let single_actual = kernel_temporal(&current, &single_window, 0, &auto_grade);
    let single_static = static_current_only(&current, &auto_grade);
    assert_bits_equal(&single_actual, &single_static, "N=1 equals static auto");

    // The same is true when an animated instance resolves smoothing to zero:
    // the temporal op still owns the node but the plan len is one.
    let zero_auto = ShadowHighlightGrade::new(
        ShadowHighlightParameters {
            temporal_smoothing: 0.0,
            scene_detection: 0.9,
            ..auto_parameters
        },
        WS,
    )
    .expect("zero smoothing grade");
    let zero_actual = kernel_temporal(&current, &single_window, 0, &zero_auto);
    assert_bits_equal(&zero_actual, &single_static, "W=0 equals static auto");
}

#[test]
fn b06_temporal_kernel_rejects_malformed_windows_and_keeps_neighbours_unmodified() {
    let grade = ShadowHighlightGrade::new(
        ShadowHighlightParameters {
            auto_amounts: true,
            temporal_smoothing: 0.1,
            ..Default::default()
        },
        WS,
    )
    .expect("grade");
    let current = mixed_frame();
    let neighbour = dark_frame();
    let neighbour_before = neighbour.clone();

    // Malformed shapes fail typed before touching the current raster.
    let mut current_copy = current.clone();
    let mut checkpoint = || Ok::<(), ()>(());
    let error = crate::shadow_highlight::apply_shadow_highlight_temporal_f32_controlled(
        &mut current_copy,
        WIDTH,
        HEIGHT,
        &[],
        0,
        &grade,
        &mut checkpoint,
    )
    .expect_err("empty window");
    assert!(matches!(
        error,
        crate::shadow_highlight::ShadowHighlightTemporalControlledError::InvalidWindow(_)
    ));
    assert_bits_equal(
        &current_copy,
        &current,
        "empty window leaves current untouched",
    );

    // Current slot must be None.
    let bad_window = [
        Some(current.as_slice()),
        Some(neighbour.as_slice()),
        None,
        None,
        None,
    ];
    let error = crate::shadow_highlight::apply_shadow_highlight_temporal_f32_controlled(
        &mut current_copy,
        WIDTH,
        HEIGHT,
        &bad_window[..2],
        0,
        &grade,
        &mut checkpoint,
    )
    .expect_err("non-None current slot");
    assert!(matches!(
        error,
        crate::shadow_highlight::ShadowHighlightTemporalControlledError::InvalidWindow(_)
    ));
    assert_bits_equal(
        &current_copy,
        &current,
        "malformed window leaves current untouched",
    );

    // Missing non-current slot / current index outside window / wrong length.
    let missing_window = [None, None, None, None, None];
    assert!(matches!(
        crate::shadow_highlight::apply_shadow_highlight_temporal_f32_controlled(
            &mut current_copy,
            WIDTH,
            HEIGHT,
            &missing_window[..2],
            0,
            &grade,
            &mut checkpoint,
        ),
        Err(crate::shadow_highlight::ShadowHighlightTemporalControlledError::InvalidWindow(_))
    ));
    assert!(matches!(
        crate::shadow_highlight::apply_shadow_highlight_temporal_f32_controlled(
            &mut current_copy,
            WIDTH,
            HEIGHT,
            &bad_window[..2],
            5,
            &grade,
            &mut checkpoint,
        ),
        Err(crate::shadow_highlight::ShadowHighlightTemporalControlledError::InvalidWindow(_))
    ));

    // Neighbour length mismatch.
    let short = vec![[0.2_f32; 4]; 3];
    let mismatch_window = [None, Some(short.as_slice()), None, None, None];
    let error = crate::shadow_highlight::apply_shadow_highlight_temporal_f32_controlled(
        &mut current_copy,
        WIDTH,
        HEIGHT,
        &mismatch_window[..2],
        0,
        &grade,
        &mut checkpoint,
    )
    .expect_err("extent mismatch");
    assert!(matches!(
        error,
        crate::shadow_highlight::ShadowHighlightTemporalControlledError::ExtentMismatch {
            expected,
            actual
        } if expected == WIDTH * HEIGHT && actual == 3
    ));

    // Raster dimension mismatch.
    let valid_refs = [None, Some(neighbour.as_slice())];
    let error = crate::shadow_highlight::apply_shadow_highlight_temporal_f32_controlled(
        &mut current_copy,
        WIDTH + 1,
        HEIGHT,
        &valid_refs,
        0,
        &grade,
        &mut checkpoint,
    )
    .expect_err("raster mismatch");
    assert!(matches!(
        error,
        crate::shadow_highlight::ShadowHighlightTemporalControlledError::InvalidRaster
    ));

    // A valid run does not modify the neighbour and returns bit-identical
    // current pixels on a second run (determinism).
    let mut first = current.clone();
    let refs = [None, Some(neighbour.as_slice()), None, None, None];
    let outcome = crate::shadow_highlight::apply_shadow_highlight_temporal_f32_controlled(
        &mut first,
        WIDTH,
        HEIGHT,
        &refs[..2],
        0,
        &grade,
        &mut checkpoint,
    )
    .expect("valid window");
    assert!(outcome);
    assert_bits_equal(
        &neighbour,
        &neighbour_before,
        "neighbour raster is read-only",
    );
    let mut second = current.clone();
    crate::shadow_highlight::apply_shadow_highlight_temporal_f32_controlled(
        &mut second,
        WIDTH,
        HEIGHT,
        &refs[..2],
        0,
        &grade,
        &mut checkpoint,
    )
    .expect("second valid window");
    assert_bits_equal(&first, &second, "deterministic repeat");
}

// ---------------------------------------------------------------------------
// Scalar executor harness
// ---------------------------------------------------------------------------

struct ShadowProvider {
    extent: EffectFrameExtent,
    identity: EffectTemporalSourceIdentity,
    frames: HashMap<TimelineTime, Vec<[f32; 4]>>,
    requests: Vec<EffectTemporalFrameRequest>,
    retained: usize,
    cancel_after_reads: Option<(usize, ExecutionCancellationToken)>,
}

impl ShadowProvider {
    fn new(frames: impl IntoIterator<Item = (TimelineTime, Vec<[f32; 4]>)>) -> Self {
        Self {
            extent: extent(),
            identity: EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([19; 32]),
            frames: frames.into_iter().collect(),
            requests: Vec::new(),
            retained: 0,
            cancel_after_reads: None,
        }
    }

    fn frames_for_grid(fps: Rational, start: TimelineTime, count: i64) -> Self {
        Self::new((0..count).map(|frame| {
            let time = start
                .checked_add(
                    TimelineTime::from_frame_position(mondrian_core::FramePosition::new(
                        frame,
                        Rational::new(fps.den, fps.num),
                    ))
                    .expect("frame time"),
                )
                .expect("frame time");
            (time, executor_frame(frame as usize))
        }))
    }

    fn with_retained(mut self, retained: usize) -> Self {
        self.retained = retained;
        self
    }

    fn cancel_after(mut self, reads: usize, token: ExecutionCancellationToken) -> Self {
        self.cancel_after_reads = Some((reads, token));
        self
    }
}

/// Deterministic frame with varied shadow/highlight evidence per frame seed.
fn executor_frame(seed: usize) -> Vec<[f32; 4]> {
    let mut frame = Vec::with_capacity(WIDTH * HEIGHT);
    for pixel in 0..WIDTH * HEIGHT {
        let phase = ((pixel + seed * 3) % 11) as f32 / 10.0;
        let red = ((pixel * 13 + seed * 17) % 100) as f32 / 100.0;
        let green = (0.15 + 0.75 * phase).clamp(0.0, 1.0);
        let blue = ((pixel * 3 + seed * 43) % 100) as f32 / 100.0;
        let alpha = if pixel % 9 == 0 { 0.0 } else { 1.0 };
        frame.push([red, green, blue, alpha]);
    }
    frame
}

impl EffectTemporalFrameProvider for ShadowProvider {
    fn source_identity(
        &self,
    ) -> Result<EffectTemporalSourceIdentity, EffectTemporalFrameProviderError> {
        Ok(self.identity)
    }

    fn retained_coverage_bytes(&self) -> usize {
        self.retained
    }

    fn copy_frame(
        &mut self,
        request: EffectTemporalFrameRequest,
        cancellation: &ExecutionCancellationToken,
        destination: &mut Vec<[f32; 4]>,
    ) -> Result<(), EffectTemporalFrameProviderError> {
        if cancellation.is_canceled() {
            return Err(EffectTemporalFrameProviderError::Canceled);
        }
        let pixels = self.frames.get(&request.time()).ok_or_else(|| {
            EffectTemporalFrameProviderError::Unavailable {
                reason: format!("no frozen frame at {:?}", request.time()),
            }
        })?;
        if request.input_roi().region() != self.extent.full_frame_roi() {
            return Err(EffectTemporalFrameProviderError::InvalidTile {
                reason: "shadow/highlight temporal requires the complete input frame".to_owned(),
            });
        }
        destination.extend_from_slice(pixels);
        self.requests.push(request);
        if let Some((reads, token)) = &self.cancel_after_reads
            && self.requests.len() == *reads
        {
            token.cancel();
        }
        Ok(())
    }
}

fn temporal_request(
    time: TimelineTime,
    generation: u64,
    output_roi: EffectPixelRoi,
    cancellation: ExecutionCancellationToken,
) -> EffectTemporalExecutionRequest {
    EffectTemporalExecutionRequest::new(
        generation,
        EffectExecutionContinuity::Discontinuous,
        time,
        extent(),
        ImageSampling::UNIT_SQUARE,
        output_roi,
        cancellation,
    )
}

fn prepare_temporal(
    program: &PreparedEffectProgram,
    request: &EffectTemporalExecutionRequest,
) -> Result<PreparedEffectTemporalExecution, EffectTemporalExecutionError> {
    prepare_temporal_frame_execution(program, request, |_| Ok(1))
}

fn run_temporal(
    execution: &PreparedEffectTemporalExecution,
    provider: &mut ShadowProvider,
    budget: usize,
) -> Result<crate::EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
    let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(budget));
    session.execute_prepared_temporal_f32(execution, provider)
}

fn expected_sample_times(time: TimelineTime, plan: &AutoCorrectTemporalPlan) -> Vec<TimelineTime> {
    let mut times = plan
        .shifts()
        .iter()
        .map(|shift| time.checked_add(*shift).expect("in-range sample time"))
        .collect::<Vec<_>>();
    times.sort();
    times
}

fn sorted_request_times(requests: &[EffectTemporalFrameRequest]) -> Vec<TimelineTime> {
    let mut times = requests.iter().map(|request| request.time()).collect::<Vec<_>>();
    times.sort();
    times
}

fn assert_full_frame_requests(requests: &[EffectTemporalFrameRequest]) {
    assert!(requests
        .iter()
        .all(|request| request.input_roi().region() == extent().full_frame_roi()));
}

/// Direct kernel call from the resolved plan and frozen sample frames.
fn direct_temporal(
    time: TimelineTime,
    current: &[[f32; 4]],
    frames: &HashMap<TimelineTime, Vec<[f32; 4]>>,
    plan: &AutoCorrectTemporalPlan,
    grade: &ShadowHighlightGrade,
) -> Vec<[f32; 4]> {
    let mut pixels = current.to_vec();
    let mut window: Vec<Option<&[[f32; 4]]>> = Vec::with_capacity(plan.len() as usize);
    for shift in plan.shifts() {
        if shift.is_zero() {
            window.push(None);
        } else {
            let sample_time = time.checked_add(*shift).expect("sample time");
            window.push(Some(
                frames.get(&sample_time).expect("neighbour frame").as_slice(),
            ));
        }
    }
    let current_index = plan.current_index().expect("current slot");
    let mut checkpoint = || Ok::<(), ()>(());
    crate::shadow_highlight::apply_shadow_highlight_temporal_f32_controlled(
        &mut pixels,
        WIDTH,
        HEIGHT,
        &window,
        current_index,
        grade,
        &mut checkpoint,
    )
    .expect("direct temporal kernel");
    pixels
}

fn evaluate_prefix(
    program: &PreparedEffectProgram,
    time: TimelineTime,
    raw: &[[f32; 4]],
) -> Vec<[f32; 4]> {
    let graph = program.evaluate(time).expect("prefix graph");
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let view = EffectFloatFrameView::new(extent(), format, ImageSampling::UNIT_SQUARE, raw);
    apply_compiled_effect_graph_rgba_f32(view, &graph, 0)
        .expect("prefix apply")
        .pixels()
        .to_vec()
}

fn validate_prefix_with_crop(
    expected_full: &[[f32; 4]],
    actual: &[[f32; 4]],
    roi: EffectPixelRoi,
) -> bool {
    if actual.len() != (roi.width() * roi.height()) as usize {
        return false;
    }
    let mut index = 0_usize;
    for y in roi.y()..roi.y() + roi.height() {
        for x in roi.x()..roi.x() + roi.width() {
            let expected = expected_full[(y * WIDTH as u32 + x) as usize].map(f32::to_bits);
            if actual[index].map(f32::to_bits) != expected {
                return false;
            }
            index += 1;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Exact executor windows: first/middle/last/subframe
// ---------------------------------------------------------------------------

#[test]
fn b07_executor_reads_exact_first_middle_last_and_subframe_windows() {
    let duration = tt(1, 1);
    let smoothing = temporal_effect(
        0.5,
        &[
            ("shadow_amount", float(60.0)),
            ("highlight_tonal_width", float(70.0)),
            ("color_correction", float(40.0)),
            ("midtone_contrast", float(15.0)),
            ("blend_with_original", float(35.0)),
        ],
    );
    let program = prepare_program(
        std::slice::from_ref(&smoothing),
        TimelineTime::ZERO,
        duration,
    );
    let source = ShadowProvider::frames_for_grid(FPS_25, TimelineTime::ZERO, 25);

    // Middle frame 10: five exact samples around it.
    let middle_time = tt(10, 25);
    let middle_request = temporal_request(
        middle_time,
        1,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let middle_execution = prepare_temporal(&program, &middle_request).expect("middle execution");
    let middle_nodes = temporal_nodes(middle_execution.graph());
    assert_eq!(middle_nodes.len(), 1);
    let middle_grade = middle_nodes[0].1;
    let middle_plan = middle_nodes[0].2;
    assert_eq!(
        middle_plan.shifts(),
        &[
            tt(-6, 25),
            tt(-1, 25),
            TimelineTime::ZERO,
            tt(1, 25),
            tt(6, 25)
        ]
    );
    let expected_times = expected_sample_times(middle_time, &middle_plan);
    assert_eq!(
        expected_times,
        [tt(4, 25), tt(9, 25), middle_time, tt(11, 25), tt(16, 25)]
    );
    let mut middle_provider = ShadowProvider::new(
        expected_times
            .iter()
            .map(|sample| (*sample, source.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let middle_output =
        run_temporal(&middle_execution, &mut middle_provider, 64 * 1024).expect("middle run");
    assert_eq!(
        sorted_request_times(&middle_provider.requests),
        expected_times
    );
    assert_eq!(
        middle_provider.requests.len(),
        5,
        "current + four distinct neighbours"
    );
    assert_full_frame_requests(&middle_provider.requests);
    assert_eq!(middle_output.provider_requests(), 5);
    let expected = direct_temporal(
        middle_time,
        &source.frames[&middle_time],
        &source.frames,
        &middle_plan,
        &middle_grade,
    );
    assert_bits_equal(
        middle_output.tile().pixels(),
        &expected,
        "middle direct kernel",
    );
    let window = expected_times
        .iter()
        .map(|sample| source.frames[sample].clone())
        .collect::<Vec<_>>();
    let window_refs = window.iter().collect::<Vec<_>>();
    let oracle = oracle_temporal_output(
        &window_refs,
        middle_plan.current_index().expect("current index"),
        middle_grade.parameters(),
    );
    assert_bits_equal(
        middle_output.tile().pixels(),
        &oracle,
        "middle independent oracle",
    );
    assert_ne!(
        bits_of_slice(middle_output.tile().pixels()),
        bits_of_slice(&static_current_only(
            &source.frames[&middle_time],
            &middle_grade
        )),
        "pooled neighbours must change the result relative to current-only"
    );

    // Stage-zero demand collection reports the same five full-frame samples.
    let demands = collect_temporal_frame_demands(middle_execution.graph(), &middle_request)
        .expect("stage-zero demands");
    assert_eq!(sorted_request_times(demands.requests()), expected_times);
    assert_full_frame_requests(demands.requests());

    // First frame 0: clamped window keeps three distinct targets.
    let first_request = temporal_request(
        TimelineTime::ZERO,
        2,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let first_execution = prepare_temporal(&program, &first_request).expect("first execution");
    let first_nodes = temporal_nodes(first_execution.graph());
    assert_eq!(
        first_nodes[0].2.shifts(),
        &[TimelineTime::ZERO, tt(1, 25), tt(6, 25)]
    );
    let first_times = expected_sample_times(TimelineTime::ZERO, &first_nodes[0].2);
    assert_eq!(first_times, [TimelineTime::ZERO, tt(1, 25), tt(6, 25)]);
    let mut first_provider = ShadowProvider::new(
        first_times
            .iter()
            .map(|sample| (*sample, source.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let first_output =
        run_temporal(&first_execution, &mut first_provider, 64 * 1024).expect("first run");
    assert_eq!(sorted_request_times(&first_provider.requests), first_times);
    assert_full_frame_requests(&first_provider.requests);
    assert_bits_equal(
        first_output.tile().pixels(),
        &direct_temporal(
            TimelineTime::ZERO,
            &source.frames[&TimelineTime::ZERO],
            &source.frames,
            &first_nodes[0].2,
            &first_nodes[0].1,
        ),
        "first-frame clamped window",
    );

    // Last frame 24: clamped window keeps three distinct targets.
    let last_time = tt(24, 25);
    let last_request = temporal_request(
        last_time,
        3,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let last_execution = prepare_temporal(&program, &last_request).expect("last execution");
    let last_nodes = temporal_nodes(last_execution.graph());
    assert_eq!(
        last_nodes[0].2.shifts(),
        &[tt(-6, 25), tt(-1, 25), TimelineTime::ZERO]
    );
    let last_times = expected_sample_times(last_time, &last_nodes[0].2);
    assert_eq!(last_times, [tt(18, 25), tt(23, 25), last_time]);
    let mut last_provider = ShadowProvider::new(
        last_times
            .iter()
            .map(|sample| (*sample, source.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let last_output =
        run_temporal(&last_execution, &mut last_provider, 64 * 1024).expect("last run");
    assert_eq!(sorted_request_times(&last_provider.requests), last_times);
    assert_bits_equal(
        last_output.tile().pixels(),
        &direct_temporal(
            last_time,
            &source.frames[&last_time],
            &source.frames,
            &last_nodes[0].2,
            &last_nodes[0].1,
        ),
        "last-frame clamped window",
    );

    // Subframe output: current sample stays at t; neighbours are exact ticks.
    let subframe_time = tt(52, 125);
    let subframe_effect = temporal_effect(0.1, &[("shadow_amount", float(60.0))]);
    let subframe_program = prepare_program(
        std::slice::from_ref(&subframe_effect),
        TimelineTime::ZERO,
        duration,
    );
    let subframe_request = temporal_request(
        subframe_time,
        4,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let subframe_execution =
        prepare_temporal(&subframe_program, &subframe_request).expect("subframe execution");
    let subframe_nodes = temporal_nodes(subframe_execution.graph());
    let subframe_plan = subframe_nodes[0].2;
    assert_eq!(
        subframe_plan.shifts(),
        &[tt(-7, 125), TimelineTime::ZERO, tt(3, 125)]
    );
    let subframe_times = expected_sample_times(subframe_time, &subframe_plan);
    assert_eq!(subframe_times, [tt(9, 25), subframe_time, tt(11, 25)]);
    let subframe_frames: HashMap<TimelineTime, Vec<[f32; 4]>> = [
        (tt(9, 25), executor_frame(9)),
        (subframe_time, executor_frame(90)),
        (tt(11, 25), executor_frame(11)),
    ]
    .into_iter()
    .collect();
    let mut subframe_provider = ShadowProvider::new(
        subframe_times
            .iter()
            .map(|sample| (*sample, subframe_frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let subframe_output =
        run_temporal(&subframe_execution, &mut subframe_provider, 64 * 1024).expect("subframe run");
    assert_eq!(
        sorted_request_times(&subframe_provider.requests),
        subframe_times,
        "subframe neighbours are requested at exact grid instants"
    );
    assert_bits_equal(
        subframe_output.tile().pixels(),
        &direct_temporal(
            subframe_time,
            &subframe_frames[&subframe_time],
            &subframe_frames,
            &subframe_plan,
            &subframe_nodes[0].1,
        ),
        "subframe window",
    );

    // Random access / discontinuous replay: asking for the middle frame again
    // after first/last/subframe executions returns bit-identical pixels.
    let mut replay_provider = ShadowProvider::new(
        expected_times
            .iter()
            .map(|sample| (*sample, source.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let replay_execution =
        prepare_temporal(&program, &middle_request).expect("replay middle execution");
    let replay_output =
        run_temporal(&replay_execution, &mut replay_provider, 64 * 1024).expect("replay middle");
    assert_eq!(
        bits_of_slice(replay_output.tile().pixels()),
        bits_of_slice(middle_output.tile().pixels()),
        "random-access middle replay is bit-identical"
    );
}

// ---------------------------------------------------------------------------
// Owner-origin anchoring, NTSC exact grid, one-frame owner
// ---------------------------------------------------------------------------

#[test]
fn b08_executor_is_anchored_at_owner_start_handles_ntsc_and_one_frame_owners() {
    // Nonzero available_range.start: grid anchored at 4 s, not 0.
    let start = tt(4, 1);
    let duration = tt(1, 1);
    let effect = temporal_effect(
        0.5,
        &[
            ("shadow_amount", float(60.0)),
            ("highlight_tonal_width", float(70.0)),
            ("blend_with_original", float(35.0)),
        ],
    );
    let program = prepare_program_with_fps(std::slice::from_ref(&effect), FPS_25, start, duration);
    let time = tt(110, 25);
    let execution = prepare_temporal(
        &program,
        &temporal_request(
            time,
            11,
            extent().full_frame_roi(),
            ExecutionCancellationToken::new(),
        ),
    )
    .expect("origin-anchored execution");
    let nodes = temporal_nodes(execution.graph());
    assert_eq!(
        nodes[0].2.shifts(),
        &[
            tt(-6, 25),
            tt(-1, 25),
            TimelineTime::ZERO,
            tt(1, 25),
            tt(6, 25)
        ]
    );
    let expected_times = expected_sample_times(time, &nodes[0].2);
    assert_eq!(
        expected_times,
        [tt(104, 25), tt(109, 25), time, tt(111, 25), tt(116, 25)]
    );
    let frozen = ShadowProvider::frames_for_grid(FPS_25, start, 25);
    let mut provider = ShadowProvider::new(
        expected_times
            .iter()
            .map(|sample| (*sample, frozen.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let output = run_temporal(&execution, &mut provider, 64 * 1024).expect("origin run");
    assert_eq!(sorted_request_times(&provider.requests), expected_times);
    assert_full_frame_requests(&provider.requests);
    assert!(provider
        .requests
        .iter()
        .all(|request| request.time() >= start && request.time() < tt(5, 1)));
    assert_bits_equal(
        output.tile().pixels(),
        &direct_temporal(
            time,
            &frozen.frames[&time],
            &frozen.frames,
            &nodes[0].2,
            &nodes[0].1,
        ),
        "origin-anchored exact samples",
    );

    // NTSC 30000/1001, W = 2 s: radius 29 resolves to exact frame ticks.
    let ntsc = Rational::new(30000, 1001);
    let ntsc_duration = tt(6, 1);
    let ntsc_effect = temporal_effect(2.0, &[("shadow_amount", float(60.0))]);
    let ntsc_program = prepare_program_with_fps(
        std::slice::from_ref(&ntsc_effect),
        ntsc,
        TimelineTime::ZERO,
        ntsc_duration,
    );
    let ntsc_time = tt(149 * 1001, 30000);
    let ntsc_execution = prepare_temporal(
        &ntsc_program,
        &temporal_request(
            ntsc_time,
            12,
            extent().full_frame_roi(),
            ExecutionCancellationToken::new(),
        ),
    )
    .expect("NTSC execution");
    let ntsc_nodes = temporal_nodes(ntsc_execution.graph());
    let ntsc_plan = ntsc_nodes[0].2;
    assert_eq!(
        ntsc_plan.shifts(),
        &[
            tt(-29029, 30000),
            tt(-1001, 30000),
            TimelineTime::ZERO,
            tt(1001, 30000),
            tt(29029, 30000),
        ]
    );
    let ntsc_expected = expected_sample_times(ntsc_time, &ntsc_plan);
    assert_eq!(
        ntsc_expected,
        [120, 148, 149, 150, 178]
            .into_iter()
            .map(|frame| tt(frame * 1001, 30000))
            .collect::<Vec<_>>()
    );
    let ntsc_frozen = ShadowProvider::frames_for_grid(ntsc, TimelineTime::ZERO, 180);
    let mut ntsc_provider = ShadowProvider::new(
        ntsc_expected
            .iter()
            .map(|sample| (*sample, ntsc_frozen.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let ntsc_output =
        run_temporal(&ntsc_execution, &mut ntsc_provider, 64 * 1024).expect("NTSC run");
    assert_eq!(sorted_request_times(&ntsc_provider.requests), ntsc_expected);
    assert_eq!(ntsc_provider.requests.len(), 5);
    assert_bits_equal(
        ntsc_output.tile().pixels(),
        &direct_temporal(
            ntsc_time,
            &ntsc_frozen.frames[&ntsc_time],
            &ntsc_frozen.frames,
            &ntsc_plan,
            &ntsc_nodes[0].1,
        ),
        "NTSC exact samples",
    );

    // One-frame owner: every target clamps to the current frame, plan length
    // one; the temporal node still exists and owns only the current read.
    let one_duration = tt(1, 25);
    let one_program = prepare_program(
        std::slice::from_ref(&effect),
        TimelineTime::ZERO,
        one_duration,
    );
    let one_execution = prepare_temporal(
        &one_program,
        &temporal_request(
            TimelineTime::ZERO,
            13,
            extent().full_frame_roi(),
            ExecutionCancellationToken::new(),
        ),
    )
    .expect("one-frame execution");
    let one_nodes = temporal_nodes(one_execution.graph());
    assert_eq!(one_nodes.len(), 1);
    assert_eq!(one_nodes[0].2.len(), 1);
    assert_eq!(one_nodes[0].2.shifts(), &[TimelineTime::ZERO]);
    assert_eq!(
        stage_contract(one_execution.graph()).temporal_input,
        EffectTemporalInputExtent {
            past: EffectTemporalSpan::Finite(one_duration),
            future: EffectTemporalSpan::Finite(one_duration),
        }
    );
    let one_frozen = executor_frame(0);
    let mut one_provider = ShadowProvider::new([(TimelineTime::ZERO, one_frozen.clone())]);
    let one_output =
        run_temporal(&one_execution, &mut one_provider, 64 * 1024).expect("one-frame run");
    assert_eq!(
        sorted_request_times(&one_provider.requests),
        [TimelineTime::ZERO]
    );
    assert_bits_equal(
        one_output.tile().pixels(),
        &static_current_only(&one_frozen, &one_nodes[0].1),
        "one-frame owner equals Stage A auto",
    );
}

// ---------------------------------------------------------------------------
// Upstream keyframed effect at exact neighbour times, nested temporal stacks
// ---------------------------------------------------------------------------

#[test]
fn b09_upstream_keyframed_effect_is_evaluated_at_each_exact_neighbour_time() {
    let start = TimelineTime::ZERO;
    let duration = tt(1, 1);
    let time = tt(10, 25);
    let mut prefix = EffectNode::with_defaults(EffectType::BrightnessContrast);
    let brightness_path = EffectType::BrightnessContrast.property_path("brightness");
    prefix
        .properties
        .set_keyframe(&brightness_path, Keyframe::linear(start, float(0.25)))
        .expect("prefix first keyframe");
    prefix
        .properties
        .set_keyframe(&brightness_path, Keyframe::linear(tt(2, 25), float(0.75)))
        .expect("prefix second keyframe");

    // shadow_amount is also animated and must resolve at the output time for
    // the whole window; temporal smoothing comes from the instance controls.
    let mut correct = temporal_effect(
        0.5,
        &[
            ("shadow_amount", float(20.0)),
            ("highlight_tonal_width", float(60.0)),
            ("color_correction", float(30.0)),
            ("blend_with_original", float(35.0)),
        ],
    );
    animate_float(
        &mut correct,
        "shadow_amount",
        &[(TimelineTime::ZERO, 20.0), (time, 60.0)],
    );

    let prefix_program = prepare_program(std::slice::from_ref(&prefix), start, duration);
    let combined = prepare_program(&[prefix, correct], start, duration);
    let root_graph = combined.evaluate(time).expect("root graph");
    let nodes = temporal_nodes(&root_graph);
    assert_eq!(nodes.len(), 1);
    let grade = nodes[0].1;
    let plan = nodes[0].2;
    assert_eq!(
        plan.shifts(),
        &[
            tt(-6, 25),
            tt(-1, 25),
            TimelineTime::ZERO,
            tt(1, 25),
            tt(6, 25)
        ]
    );
    assert_eq!(
        grade.parameters().shadow_amount,
        60.0,
        "controls resolved at output time"
    );
    assert_eq!(grade.parameters().highlight_tonal_width, 60.0);

    let sample_times = expected_sample_times(time, &plan);
    assert_eq!(
        sample_times,
        [tt(4, 25), tt(9, 25), time, tt(11, 25), tt(16, 25)]
    );
    let raw: HashMap<TimelineTime, Vec<[f32; 4]>> = (0..25_i64)
        .map(|frame| (tt(frame, 25), executor_frame(frame as usize)))
        .collect();
    let upstream: HashMap<TimelineTime, Vec<[f32; 4]>> = sample_times
        .iter()
        .map(|sample| {
            (
                *sample,
                evaluate_prefix(&prefix_program, *sample, &raw[sample]),
            )
        })
        .collect();
    assert_ne!(
        upstream[&time], raw[&time],
        "keyframed prefix changes current frame"
    );
    for sample in &sample_times {
        assert_ne!(
            upstream[sample], raw[sample],
            "keyframed prefix changes neighbour {sample:?} at its exact time"
        );
    }

    let request = temporal_request(
        time,
        21,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&combined, &request).expect("upstream execution");
    let mut provider = ShadowProvider::new(
        sample_times
            .iter()
            .map(|sample| (*sample, raw[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let output = run_temporal(&execution, &mut provider, 64 * 1024).expect("upstream run");
    assert_eq!(sorted_request_times(&provider.requests), sample_times);
    assert_eq!(provider.requests.len(), 5);
    assert_full_frame_requests(&provider.requests);
    let expected = direct_temporal(time, &upstream[&time], &upstream, &plan, &grade);
    assert_bits_equal(
        output.tile().pixels(),
        &expected,
        "upstream exact-time result",
    );
    let raw_expected = direct_temporal(time, &raw[&time], &raw, &plan, &grade);
    assert_ne!(
        bits_of_slice(output.tile().pixels()),
        bits_of_slice(&raw_expected),
        "neighbour pixels are the upstream-evaluated values, not raw frames"
    );

    // Demand-only collection has no exact-time graph evaluator; an upstream
    // Effect under a temporal node must fail closed.
    let error = collect_temporal_frame_demands(&root_graph, &request)
        .expect_err("demand-only upstream temporal node must fail closed");
    match error {
        EffectTemporalExecutionError::UnsupportedTemporalShape { reason } => assert!(
            reason.contains("upstream Effects") || reason.contains("exact-time graph evaluator"),
            "{reason}"
        ),
        other => panic!("expected UnsupportedTemporalShape, got {other:?}"),
    }
}

#[test]
fn b10_stacked_temporal_nodes_expand_nested_windows_and_deduplicate_source_reads() {
    let duration = tt(1, 1);
    let time = tt(10, 25);
    let first = temporal_effect(
        0.1,
        &[
            ("shadow_amount", float(60.0)),
            ("blend_with_original", float(35.0)),
        ],
    );
    let second = temporal_effect(
        0.1,
        &[
            ("highlight_amount", float(40.0)),
            ("highlight_tonal_width", float(70.0)),
            ("blend_with_original", float(50.0)),
        ],
    );
    let program = prepare_program(&[first, second], TimelineTime::ZERO, duration);
    let request = temporal_request(
        time,
        31,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&program, &request).expect("stacked execution");
    let nodes = temporal_nodes(execution.graph());
    assert_eq!(
        nodes.len(),
        2,
        "two stacked temporal Shadow/Highlight nodes"
    );
    let first_grade = nodes[0].1;
    let second_grade = nodes[1].1;
    let root_plan = nodes[1].2;
    assert_eq!(
        root_plan.shifts(),
        &[tt(-1, 25), TimelineTime::ZERO, tt(1, 25)]
    );
    assert_eq!(
        nodes[0].2.shifts(),
        root_plan.shifts(),
        "both nodes resolve plans at output time"
    );
    assert_eq!(first_grade.parameters().shadow_amount, 60.0);
    assert_eq!(second_grade.parameters().highlight_amount, 40.0);

    // Root reads 9,10,11; each upstream temporal node there reads its own
    // ±1 neighbour, so raw source demands are contiguous 8..=12 (five reads).
    let expected_source_times: Vec<TimelineTime> = (8..=12).map(|frame| tt(frame, 25)).collect();
    let raw: HashMap<TimelineTime, Vec<[f32; 4]>> = (0..25_i64)
        .map(|frame| (tt(frame, 25), executor_frame(frame as usize)))
        .collect();
    let upstream_times = [tt(9, 25), time, tt(11, 25)];
    let upstream: HashMap<TimelineTime, Vec<[f32; 4]>> = upstream_times
        .iter()
        .map(|sample| {
            (
                *sample,
                direct_temporal(*sample, &raw[sample], &raw, &nodes[0].2, &first_grade),
            )
        })
        .collect();
    let expected = direct_temporal(time, &upstream[&time], &upstream, &root_plan, &second_grade);

    let mut provider = ShadowProvider::new(
        expected_source_times
            .iter()
            .map(|sample| (*sample, raw[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let output = run_temporal(&execution, &mut provider, 512 * 1024).expect("stacked run");
    assert_eq!(
        sorted_request_times(&provider.requests),
        expected_source_times
    );
    assert_eq!(
        provider.requests.len(),
        5,
        "nested windows deduplicate source reads"
    );
    assert_full_frame_requests(&provider.requests);
    assert_bits_equal(output.tile().pixels(), &expected, "stacked nested oracle");
    assert_ne!(
        bits_of_slice(output.tile().pixels()),
        bits_of_slice(&raw[&time]),
        "stacked corrections must change current pixels"
    );
}

// ---------------------------------------------------------------------------
// Working-set budget: exact scalar peak and one-byte-short typed refusal
// ---------------------------------------------------------------------------

#[test]
fn b11_working_set_budget_is_exact_and_refuses_one_byte_short_before_pixel_work() {
    let duration = tt(1, 1);
    for (smoothing, time, window_len, label) in [
        (0.1, tt(10, 25), 3_usize, "N=3 middle"),
        (0.5, tt(10, 25), 5_usize, "N=5 middle"),
        (0.5, TimelineTime::ZERO, 3_usize, "N=3 clamped first"),
    ] {
        let effect = temporal_effect(
            smoothing,
            &[
                ("shadow_amount", float(60.0)),
                ("blend_with_original", float(35.0)),
            ],
        );
        let program = prepare_program(std::slice::from_ref(&effect), TimelineTime::ZERO, duration);
        let request = temporal_request(
            time,
            30 + window_len as u64,
            extent().full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let execution = prepare_temporal(&program, &request).expect("budget execution");
        let nodes = temporal_nodes(execution.graph());
        let plan = nodes[0].2;
        assert_eq!(plan.len() as usize, window_len, "{label}");
        let sample_times = expected_sample_times(time, &plan);
        let frozen = ShadowProvider::frames_for_grid(FPS_25, TimelineTime::ZERO, 25);
        let expected = direct_temporal(
            time,
            &frozen.frames[&time],
            &frozen.frames,
            &plan,
            &nodes[0].1,
        );

        // Honest peak: all N window rasters resident + two declared scratch
        // frame equivalents for the five-plane current-frame mapping core.
        let scalar_only_required = (window_len + 2) * FRAME_BYTES;
        let mut provider = ShadowProvider::new(
            sample_times
                .iter()
                .map(|sample| (*sample, frozen.frames[sample].clone()))
                .collect::<Vec<_>>(),
        );
        let output = run_temporal(&execution, &mut provider, scalar_only_required)
            .expect("exact scalar-only budget");
        assert_eq!(output.peak_working_bytes(), scalar_only_required, "{label}");
        assert_eq!(output.provider_requests(), window_len, "{label}");
        assert_bits_equal(output.tile().pixels(), &expected, label);

        let mut short = ShadowProvider::new(
            sample_times
                .iter()
                .map(|sample| (*sample, frozen.frames[sample].clone()))
                .collect::<Vec<_>>(),
        );
        let error = run_temporal(&execution, &mut short, scalar_only_required - 1)
            .expect_err("one byte short");
        match error {
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes,
                budget_bytes,
            } => {
                assert_eq!(budget_bytes, scalar_only_required - 1, "{label}");
                assert!(
                    required_bytes > budget_bytes,
                    "{label}: {required_bytes} > {budget_bytes}"
                );
            }
            other => panic!("expected typed working-set refusal, got {other:?}"),
        }
        assert!(
            short.requests.is_empty(),
            "{label}: refusal precedes provider pixel work"
        );

        // Production-like provider retaining N full frames: +N*F reported
        // coverage, so the exact total is N*F + (N + 2)*F = (2N + 2)*F.
        let retained_bytes = window_len * FRAME_BYTES;
        let production_required = scalar_only_required + retained_bytes;
        let mut production = ShadowProvider::new(
            sample_times
                .iter()
                .map(|sample| (*sample, frozen.frames[sample].clone()))
                .collect::<Vec<_>>(),
        )
        .with_retained(retained_bytes);
        let output = run_temporal(&execution, &mut production, production_required)
            .expect("exact provider-retained budget");
        assert_eq!(output.peak_working_bytes(), production_required, "{label}");
        let mut short = ShadowProvider::new(
            sample_times
                .iter()
                .map(|sample| (*sample, frozen.frames[sample].clone()))
                .collect::<Vec<_>>(),
        )
        .with_retained(retained_bytes);
        assert!(matches!(
            run_temporal(&execution, &mut short, production_required - 1),
            Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded { .. })
        ));
        assert!(short.requests.is_empty());
    }

    // N == 1: current only + output assembly + two scratch frames = 3F scalar;
    // a provider retaining the current frame reports 4F total.
    let one_duration = tt(1, 25);
    let one_effect = temporal_effect(0.5, &[("shadow_amount", float(60.0))]);
    let one_program = prepare_program(
        std::slice::from_ref(&one_effect),
        TimelineTime::ZERO,
        one_duration,
    );
    let one_request = temporal_request(
        TimelineTime::ZERO,
        39,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let one_execution = prepare_temporal(&one_program, &one_request).expect("one-sample execution");
    let one_nodes = temporal_nodes(one_execution.graph());
    assert_eq!(one_nodes[0].2.len(), 1);
    let frozen = executor_frame(3);
    for (retained, expected_peak) in [(0_usize, 3 * FRAME_BYTES), (FRAME_BYTES, 4 * FRAME_BYTES)] {
        let mut provider =
            ShadowProvider::new([(TimelineTime::ZERO, frozen.clone())]).with_retained(retained);
        let output =
            run_temporal(&one_execution, &mut provider, expected_peak).expect("exact N=1 budget");
        assert_eq!(output.peak_working_bytes(), expected_peak);
        assert_eq!(output.provider_requests(), 1);
        let mut short =
            ShadowProvider::new([(TimelineTime::ZERO, frozen.clone())]).with_retained(retained);
        assert!(matches!(
            run_temporal(&one_execution, &mut short, expected_peak - 1),
            Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded { .. })
        ));
        assert!(short.requests.is_empty());
    }
}

// ---------------------------------------------------------------------------
// Partial output ROI, typed GPU refusal and cancellation / missing frames
// ---------------------------------------------------------------------------

#[test]
fn b12_partial_roi_full_frame_reads_gpu_refusal_cancel_and_missing_frames() {
    let duration = tt(1, 1);
    let effect = temporal_effect(
        0.1,
        &[
            ("shadow_amount", float(60.0)),
            ("highlight_tonal_width", float(70.0)),
            ("blend_with_original", float(35.0)),
        ],
    );
    let program = prepare_program(std::slice::from_ref(&effect), TimelineTime::ZERO, duration);
    let time = tt(10, 25);
    let roi = EffectPixelRoi::new(2, 1, 4, 2);
    let request = temporal_request(time, 41, roi, ExecutionCancellationToken::new());
    let execution = prepare_temporal(&program, &request).expect("partial output execution");
    assert_eq!(execution.request().output_roi(), roi);
    let nodes = temporal_nodes(execution.graph());
    let plan = nodes[0].2;
    assert_eq!(plan.len(), 3);
    let sample_times = expected_sample_times(time, &plan);
    assert_eq!(sample_times, [tt(9, 25), time, tt(11, 25)]);
    let frozen = ShadowProvider::frames_for_grid(FPS_25, TimelineTime::ZERO, 25);
    let mut provider = ShadowProvider::new(
        sample_times
            .iter()
            .map(|sample| (*sample, frozen.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let output = run_temporal(&execution, &mut provider, 64 * 1024).expect("partial run");
    assert_eq!(output.tile().roi(), roi);
    assert_eq!(output.tile().pixels().len(), 4 * 2);
    assert_eq!(provider.requests.len(), 3);
    assert_full_frame_requests(&provider.requests);
    let expected = direct_temporal(
        time,
        &frozen.frames[&time],
        &frozen.frames,
        &plan,
        &nodes[0].1,
    );
    assert!(
        validate_prefix_with_crop(&expected, output.tile().pixels(), roi),
        "partial output ROI is an exact prefix crop of the full-frame result"
    );

    // Temporal GPU planner rejects CPU-only Shadow/Highlight typed; no device
    // schedule is published. Single-frame GPU lowering also refuses typed.
    // (The partial-ROI request above is refused even earlier as PartialRoi;
    // this full-frame request reaches node admission.)
    let gpu_execution = prepare_temporal(
        &program,
        &temporal_request(
            time,
            42,
            extent().full_frame_roi(),
            ExecutionCancellationToken::new(),
        ),
    )
    .expect("full-frame GPU-refusal execution");
    let node_id = temporal_nodes(gpu_execution.graph())[0].0;
    let error = gpu_execution
        .plan_gpu_execution()
        .expect_err("CPU-only temporal Shadow/Highlight must not get a device schedule");
    match error {
        EffectTemporalGpuPlanBlocker::NodeNotAdmitted { node_id: refused, reason } => {
            assert_eq!(refused, node_id);
            assert!(reason.contains("GPU"), "{reason}");
        }
        other => panic!("expected NodeNotAdmitted, got {other:?}"),
    }
    let error = crate::lower_effect_graph_to_gpu_plan(gpu_execution.graph())
        .expect_err("temporal Shadow/Highlight must not enter the single-frame GPU plan");
    let admitted_refusal = match error {
        crate::EffectGpuPlanBlocker::ExecutionContract(
            crate::EffectExecutionAdmissionError::ExecutionModeNotAdmitted {
                backend,
                precision,
                admitted,
                ..
            },
        ) => {
            assert_eq!(backend, crate::EffectProcessingBackend::Gpu);
            assert_eq!(precision, EffectWorkingPrecision::Float32);
            assert_eq!(admitted, EffectExecutionModes::CPU_F32);
            true
        }
        crate::EffectGpuPlanBlocker::ExecutionContract(
            crate::EffectExecutionAdmissionError::TemporalInputRequired { extent },
        ) => {
            assert_eq!(
                extent,
                EffectTemporalInputExtent {
                    past: EffectTemporalSpan::Finite(tt(1, 1)),
                    future: EffectTemporalSpan::Finite(tt(1, 1)),
                }
            );
            true
        }
        crate::EffectGpuPlanBlocker::NodeExecutionModeNotAdmitted { admitted, .. } => {
            assert_eq!(admitted, EffectExecutionModes::CPU_F32);
            true
        }
        other => panic!("unexpected typed GPU refusal: {other:?}"),
    };
    assert!(admitted_refusal);

    // A pre-canceled request fails before expansion or provider work.
    let canceled = ExecutionCancellationToken::new();
    canceled.cancel();
    let canceled_request = temporal_request(time, 52, extent().full_frame_roi(), canceled);
    assert!(matches!(
        prepare_temporal(&program, &canceled_request),
        Err(EffectTemporalExecutionError::Canceled)
    ));

    // Five-sample middle window harness for cancellation and missing frames.
    let five_effect = temporal_effect(
        0.5,
        &[
            ("shadow_amount", float(60.0)),
            ("highlight_tonal_width", float(70.0)),
            ("blend_with_original", float(35.0)),
        ],
    );
    let five_program = prepare_program(
        std::slice::from_ref(&five_effect),
        TimelineTime::ZERO,
        duration,
    );
    let five_request = temporal_request(
        time,
        60,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let five_execution = prepare_temporal(&five_program, &five_request).expect("five execution");
    let five_times = expected_sample_times(time, &temporal_nodes(five_execution.graph())[0].2);
    assert_eq!(five_times.len(), 5);

    // Missing provider frame fails closed as the existing typed provider error;
    // no synthetic or edge frame is substituted.
    let mut missing = ShadowProvider::new(
        five_times
            .iter()
            .filter(|sample| **sample != five_times[2])
            .map(|sample| (*sample, frozen.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    assert!(matches!(
        run_temporal(&five_execution, &mut missing, 512 * 1024),
        Err(EffectTemporalExecutionError::Provider(
            EffectTemporalFrameProviderError::Unavailable { .. }
        ))
    ));

    // A provider cancelling the shared token after N reads stops at the next
    // bounded checkpoint with a typed cancellation; no output is published.
    for cancel_after in [1_usize, 2, 3] {
        let token = ExecutionCancellationToken::new();
        let request = temporal_request(
            time,
            80 + cancel_after as u64,
            extent().full_frame_roi(),
            token.clone(),
        );
        let execution = prepare_temporal(&five_program, &request).expect("cancel execution");
        let mut provider = ShadowProvider::new(
            five_times
                .iter()
                .map(|sample| (*sample, frozen.frames[sample].clone()))
                .collect::<Vec<_>>(),
        )
        .cancel_after(cancel_after, token.clone());
        assert!(
            matches!(
                run_temporal(&execution, &mut provider, 512 * 1024),
                Err(EffectTemporalExecutionError::Canceled)
            ),
            "cancellation after {cancel_after} reads must be typed"
        );
        assert_eq!(provider.requests.len(), cancel_after);
        assert!(token.is_canceled());
    }
}

// ---------------------------------------------------------------------------
// Animated controls: stable node presence, exact reads at resolved values
// ---------------------------------------------------------------------------

#[test]
fn b13_animated_controls_keep_temporal_presence_and_resolve_reads_per_output_time() {
    let duration = tt(1, 1);
    let frozen = ShadowProvider::frames_for_grid(FPS_25, TimelineTime::ZERO, 25);

    // Animated smoothing: at W == 0 the temporal node owns a one-sample current
    // read and is bit-equal to Stage A auto; at t=2/25 the window expands.
    let mut animated = temporal_effect(0.0, &[("shadow_amount", float(60.0))]);
    animate_float(
        &mut animated,
        "temporal_smoothing",
        &[(TimelineTime::ZERO, 0.0), (tt(2, 25), 0.5)],
    );
    let program = prepare_program(
        std::slice::from_ref(&animated),
        TimelineTime::ZERO,
        duration,
    );
    let zero_request = temporal_request(
        TimelineTime::ZERO,
        70,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let zero_execution = prepare_temporal(&program, &zero_request).expect("animated zero");
    let zero_nodes = temporal_nodes(zero_execution.graph());
    assert_eq!(zero_nodes.len(), 1);
    assert_eq!(zero_nodes[0].2.len(), 1);
    assert_eq!(zero_nodes[0].2.shifts(), &[TimelineTime::ZERO]);
    let mut zero_provider = ShadowProvider::new([(
        TimelineTime::ZERO,
        frozen.frames[&TimelineTime::ZERO].clone(),
    )]);
    let zero_output =
        run_temporal(&zero_execution, &mut zero_provider, 512 * 1024).expect("zero run");
    assert_eq!(
        sorted_request_times(&zero_provider.requests),
        [TimelineTime::ZERO]
    );
    assert_bits_equal(
        zero_output.tile().pixels(),
        &static_current_only(&frozen.frames[&TimelineTime::ZERO], &zero_nodes[0].1),
        "W == 0 temporal op equals Stage A auto",
    );
    let zero_demands = collect_temporal_frame_demands(zero_execution.graph(), &zero_request)
        .expect("zero demands");
    assert_eq!(
        sorted_request_times(zero_demands.requests()),
        [TimelineTime::ZERO]
    );
    assert_full_frame_requests(zero_demands.requests());

    let two_time = tt(2, 25);
    let two_request = temporal_request(
        two_time,
        72,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let two_execution = prepare_temporal(&program, &two_request).expect("animated nonzero");
    let two_nodes = temporal_nodes(two_execution.graph());
    assert_eq!(
        two_nodes[0].2.shifts(),
        &[
            tt(-2, 25),
            tt(-1, 25),
            TimelineTime::ZERO,
            tt(1, 25),
            tt(6, 25)
        ]
    );
    let two_times = expected_sample_times(two_time, &two_nodes[0].2);
    let mut two_provider = ShadowProvider::new(
        two_times
            .iter()
            .map(|sample| (*sample, frozen.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let two_output =
        run_temporal(&two_execution, &mut two_provider, 512 * 1024).expect("animated nonzero run");
    assert_eq!(sorted_request_times(&two_provider.requests), two_times);
    assert_bits_equal(
        two_output.tile().pixels(),
        &direct_temporal(
            two_time,
            &frozen.frames[&two_time],
            &frozen.frames,
            &two_nodes[0].2,
            &two_nodes[0].1,
        ),
        "animated nonzero window",
    );
    let two_demands =
        collect_temporal_frame_demands(two_execution.graph(), &two_request).expect("two demands");
    assert_eq!(sorted_request_times(two_demands.requests()), two_times);
    assert_full_frame_requests(two_demands.requests());

    // Animated auto_amounts: at auto=false the node remains (stable presence)
    // with a one-sample plan, no neighbour read, and the manual Stage-A result;
    // at auto=true the full five-sample window is resolved.
    let mut animated_auto = temporal_effect(0.5, &[("shadow_amount", float(60.0))]);
    animate_bool(
        &mut animated_auto,
        "auto_amounts",
        &[(TimelineTime::ZERO, false), (tt(2, 25), true)],
    );
    let auto_program = prepare_program(
        std::slice::from_ref(&animated_auto),
        TimelineTime::ZERO,
        duration,
    );
    let off_execution = prepare_temporal(
        &auto_program,
        &temporal_request(
            TimelineTime::ZERO,
            73,
            extent().full_frame_roi(),
            ExecutionCancellationToken::new(),
        ),
    )
    .expect("animated auto-off execution");
    let off_nodes = temporal_nodes(off_execution.graph());
    assert_eq!(off_nodes.len(), 1);
    assert!(!off_nodes[0].1.parameters().auto_amounts);
    assert_eq!(off_nodes[0].2.shifts(), &[TimelineTime::ZERO]);
    let mut off_provider = ShadowProvider::new([(
        TimelineTime::ZERO,
        frozen.frames[&TimelineTime::ZERO].clone(),
    )]);
    let off_output =
        run_temporal(&off_execution, &mut off_provider, 512 * 1024).expect("auto-off run");
    assert_eq!(
        sorted_request_times(&off_provider.requests),
        [TimelineTime::ZERO]
    );
    assert_eq!(
        off_output.provider_requests(),
        1,
        "auto=false reads no neighbour"
    );
    assert_bits_equal(
        off_output.tile().pixels(),
        &static_manual_only(
            &frozen.frames[&TimelineTime::ZERO],
            &off_nodes[0].1,
            60.0,
            0.0,
        ),
        "auto=false temporal node is inert and equals manual Stage A",
    );
    let on_execution = prepare_temporal(
        &auto_program,
        &temporal_request(
            tt(2, 25),
            74,
            extent().full_frame_roi(),
            ExecutionCancellationToken::new(),
        ),
    )
    .expect("animated auto-on execution");
    let on_nodes = temporal_nodes(on_execution.graph());
    assert_eq!(on_nodes.len(), 1);
    assert!(on_nodes[0].1.parameters().auto_amounts);
    assert_eq!(
        on_nodes[0].2.shifts(),
        &[
            tt(-2, 25),
            tt(-1, 25),
            TimelineTime::ZERO,
            tt(1, 25),
            tt(6, 25)
        ]
    );
    let on_times = expected_sample_times(tt(2, 25), &on_nodes[0].2);
    let mut on_provider = ShadowProvider::new(
        on_times
            .iter()
            .map(|sample| (*sample, frozen.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let on_output = run_temporal(&on_execution, &mut on_provider, 512 * 1024).expect("auto-on run");
    assert_eq!(sorted_request_times(&on_provider.requests), on_times);
    assert_bits_equal(
        on_output.tile().pixels(),
        &direct_temporal(
            tt(2, 25),
            &frozen.frames[&tt(2, 25)],
            &frozen.frames,
            &on_nodes[0].2,
            &on_nodes[0].1,
        ),
        "auto=true window",
    );

    // An animated blend resolving to 100 at this instant keeps the temporal
    // node, consumes its planned reads and returns input bits unchanged.
    let mut animated_blend = temporal_effect(
        0.5,
        &[
            ("shadow_amount", float(60.0)),
            ("blend_with_original", float(100.0)),
        ],
    );
    animate_float(
        &mut animated_blend,
        "blend_with_original",
        &[(TimelineTime::ZERO, 100.0), (tt(2, 25), 35.0)],
    );
    let blend_program = prepare_program(
        std::slice::from_ref(&animated_blend),
        TimelineTime::ZERO,
        duration,
    );
    let identity_execution = prepare_temporal(
        &blend_program,
        &temporal_request(
            TimelineTime::ZERO,
            75,
            extent().full_frame_roi(),
            ExecutionCancellationToken::new(),
        ),
    )
    .expect("animated blend identity execution");
    let identity_nodes = temporal_nodes(identity_execution.graph());
    assert_eq!(
        identity_nodes.len(),
        1,
        "blend 100 must not drop the temporal node"
    );
    assert_eq!(identity_nodes[0].1.parameters().blend_with_original, 100.0);
    assert_eq!(
        identity_nodes[0].2.shifts(),
        &[TimelineTime::ZERO, tt(1, 25), tt(6, 25)]
    );
    let identity_times = expected_sample_times(TimelineTime::ZERO, &identity_nodes[0].2);
    let mut identity_provider = ShadowProvider::new(
        identity_times
            .iter()
            .map(|sample| (*sample, frozen.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let identity_output = run_temporal(&identity_execution, &mut identity_provider, 512 * 1024)
        .expect("animated blend identity run");
    assert_eq!(
        sorted_request_times(&identity_provider.requests),
        identity_times
    );
    assert_eq!(identity_output.provider_requests(), 3);
    assert_bits_equal(
        identity_output.tile().pixels(),
        &frozen.frames[&TimelineTime::ZERO],
        "blend 100 is bit-identical even at the temporal node",
    );
}

// ---------------------------------------------------------------------------
// Scene cut through the executor: contributing run excludes both sides
// ---------------------------------------------------------------------------

#[test]
fn b14_executor_scene_cut_excludes_before_and_after_and_scene_zero_pools_all() {
    let duration = tt(1, 1);
    let time = tt(10, 25);
    let effect = temporal_effect(
        0.1,
        &[
            ("shadow_amount", float(60.0)),
            ("highlight_tonal_width", float(70.0)),
            ("scene_detection", float(0.3)),
        ],
    );
    let program = prepare_program(std::slice::from_ref(&effect), TimelineTime::ZERO, duration);
    let request = temporal_request(
        time,
        91,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&program, &request).expect("scene execution");
    let nodes = temporal_nodes(execution.graph());
    let plan = nodes[0].2;
    assert_eq!(plan.shifts(), &[tt(-1, 25), TimelineTime::ZERO, tt(1, 25)]);
    let sample_times = expected_sample_times(time, &plan);
    let frames: HashMap<TimelineTime, Vec<[f32; 4]>> = [
        (tt(9, 25), dark_frame()),
        (time, high_scene_a()),
        (tt(11, 25), high_scene_b()),
    ]
    .into_iter()
    .collect();
    let mut provider = ShadowProvider::new(
        sample_times
            .iter()
            .map(|sample| (*sample, frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let output = run_temporal(&execution, &mut provider, 64 * 1024).expect("scene-cut run");
    assert_eq!(sorted_request_times(&provider.requests), sample_times);
    assert_eq!(
        provider.requests.len(),
        3,
        "neighbours are still read for scene analysis"
    );
    assert_full_frame_requests(&provider.requests);
    let window = [dark_frame(), high_scene_a(), high_scene_b()];
    let window_refs = window.iter().collect::<Vec<_>>();
    assert_eq!(oracle_contributing_run(&window_refs, 1, 0.3), (1, 2));
    let oracle = oracle_temporal_output(&window_refs, 1, nodes[0].1.parameters());
    assert_bits_equal(output.tile().pixels(), &oracle, "executor scene-cut oracle");
    assert_bits_equal(
        output.tile().pixels(),
        &direct_temporal(time, &frames[&time], &frames, &plan, &nodes[0].1),
        "executor scene-cut direct kernel",
    );

    // scene_detection=0 disables cuts: all three frames contribute and the
    // output differs from the cut run.
    let no_cut_effect = temporal_effect(
        0.1,
        &[
            ("shadow_amount", float(60.0)),
            ("highlight_tonal_width", float(70.0)),
            ("scene_detection", float(0.0)),
        ],
    );
    let no_cut_program = prepare_program(
        std::slice::from_ref(&no_cut_effect),
        TimelineTime::ZERO,
        duration,
    );
    let no_cut_execution = prepare_temporal(&no_cut_program, &request).expect("no-cut execution");
    let no_cut_nodes = temporal_nodes(no_cut_execution.graph());
    assert_eq!(no_cut_nodes[0].1.scene_detection(), 0.0);
    let mut no_cut_provider = ShadowProvider::new(
        sample_times
            .iter()
            .map(|sample| (*sample, frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let no_cut_output =
        run_temporal(&no_cut_execution, &mut no_cut_provider, 64 * 1024).expect("no-cut run");
    let all_oracle = oracle_temporal_output(&window_refs, 1, no_cut_nodes[0].1.parameters());
    assert_bits_equal(
        no_cut_output.tile().pixels(),
        &all_oracle,
        "scene=0 pools all frames",
    );
    assert_ne!(
        bits_of_slice(output.tile().pixels()),
        bits_of_slice(no_cut_output.tile().pixels()),
        "the dark past contributes only when scene detection is disabled"
    );
}
