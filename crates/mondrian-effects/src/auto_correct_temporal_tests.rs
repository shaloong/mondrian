//! COL-18 Auto Correct bounded temporal window authoring, graph contract and
//! clean-room CPU temporal tests.
//!
//! The bounded v1 semantics are documented in `auto_correct.rs`; these tests
//! pin the exact resolved frame-grid shifts, the finite per-instance contract,
//! the temporal window projection, exact current/past/future reads, pooled
//! statistics kernel equivalence, working-set budget, cancellation/capability
//! refusal and the frozen static Auto Correct path.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use crate::{
    apply_compiled_effect_graph_rgba_f32, collect_temporal_frame_demands, effect_library_types,
    prepare_temporal_frame_execution, AutoCorrectGrade, AutoCorrectTemporalPlan, EffectColorDomain,
    EffectExecutionContinuity, EffectExecutionModes, EffectExecutionSession,
    EffectExecutionSessionConfig, EffectFloatFrameView, EffectFrameContext, EffectFrameExtent,
    EffectGraphBuildError, EffectGraphNodeId, EffectGraphNodeKind, EffectNode, EffectNodeExt,
    EffectPixelRoi, EffectProjectGeometry, EffectRenderOp, EffectRoiPropagation,
    EffectTemporalExecutionError, EffectTemporalExecutionRequest, EffectTemporalFrameProvider,
    EffectTemporalFrameProviderError, EffectTemporalFrameRequest, EffectTemporalGpuPlanBlocker,
    EffectTemporalInputExtent, EffectTemporalSourceIdentity, EffectTemporalSpan, EffectType,
    EffectValueFormat, EffectWorkingPrecision, LutPreparationCache, PreparedEffectProgram,
    PreparedEffectTemporalExecution,
};
use mondrian_core::{
    automation::{Keyframe, PropertyValue},
    ColorFrameAlpha, ExecutionCancellationToken, ImageSampling, Rational, SampleAspectRatio,
    TimelineTime, TimelineTimeRange, WorkingColorSpace,
};

const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;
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
    EffectType::AutoCorrect.parameter_id(name).expect("Auto Correct parameter id")
}

fn float(value: f32) -> PropertyValue {
    PropertyValue::Float(value)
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
    .expect("prepare Auto Correct program")
}

fn prepare_program(
    effects: &[EffectNode],
    start: TimelineTime,
    duration: TimelineTime,
) -> PreparedEffectProgram {
    prepare_program_with_fps(effects, FPS_25, start, duration)
}

fn auto_correct_effect(values: &[(&str, PropertyValue)]) -> EffectNode {
    let mut effect = EffectNode::with_defaults(EffectType::AutoCorrect);
    for (name, value) in values {
        effect
            .set_static_value_by_parameter(&property_id(name), value.clone())
            .unwrap_or_else(|error| panic!("author auto_correct.{name}: {error:?}"));
    }
    effect
}

fn temporal_effect(smoothing: f32, extra: &[(&str, PropertyValue)]) -> EffectNode {
    let mut values = vec![("temporal_smoothing", float(smoothing))];
    values.extend(extra.iter().cloned());
    auto_correct_effect(&values)
}

fn animate_float(effect: &mut EffectNode, name: &str, keyframes: &[(TimelineTime, f32)]) {
    let path = EffectType::AutoCorrect.property_path(name);
    for (time, value) in keyframes {
        effect
            .properties
            .set_keyframe(&path, Keyframe::linear(*time, float(*value)))
            .unwrap_or_else(|error| panic!("keyframe auto_correct.{name}: {error:?}"));
    }
}

fn static_nodes(graph: &crate::CompiledEffectGraph) -> Vec<(EffectGraphNodeId, AutoCorrectGrade)> {
    graph
        .graph()
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::AutoCorrect { grade }, ..
            } => Some((node.id, *grade)),
            _ => None,
        })
        .collect()
}

fn temporal_nodes(
    graph: &crate::CompiledEffectGraph,
) -> Vec<(EffectGraphNodeId, AutoCorrectGrade, AutoCorrectTemporalPlan)> {
    graph
        .graph()
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::AutoCorrectTemporal { grade, plan },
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

/// Records every byte written through `Hasher`, so the leading semantic tag can
/// be asserted independently of the platform `DefaultHasher` value.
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

fn recording_hash_tag(op: &EffectRenderOp) -> u8 {
    let mut hasher = RecordingHasher::default();
    op.hash_signature(&mut hasher);
    *hasher.bytes.first().expect("semantic hash tag byte")
}

fn full_hash(op: &EffectRenderOp) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    op.hash_signature(&mut hasher);
    hasher.finish()
}

fn labelled_frame(seed: usize) -> Vec<[f32; 4]> {
    let mut frame = Vec::with_capacity(WIDTH * HEIGHT);
    for pixel in 0..WIDTH * HEIGHT {
        let red = ((pixel * 13 + seed * 17) % 100) as f32 / 100.0;
        let green = ((pixel * 7 + seed * 29) % 100) as f32 / 100.0;
        let blue = ((pixel * 3 + seed * 43) % 100) as f32 / 100.0;
        let alpha = if pixel % 9 == 0 { 0.0 } else { 1.0 };
        frame.push([red, green, blue, alpha]);
    }
    frame
}

fn assert_full_frame_requests(requests: &[EffectTemporalFrameRequest]) {
    assert!(
        requests
            .iter()
            .all(|request| request.input_roi().region() == extent().full_frame_roi()),
        "temporal Auto Correct must request the complete frame for every sample"
    );
}

fn sorted_request_times(requests: &[EffectTemporalFrameRequest]) -> Vec<TimelineTime> {
    let mut times = requests.iter().map(|request| request.time()).collect::<Vec<_>>();
    times.sort();
    times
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

fn bits_of_slice(pixels: &[[f32; 4]]) -> Vec<[u32; 4]> {
    pixels.iter().map(|pixel| pixel.map(f32::to_bits)).collect()
}

// ---------------------------------------------------------------------------
// Schema, identity and op requirements
// ---------------------------------------------------------------------------

#[test]
fn a01_schema_counts_and_tags_add_only_op_tag_193_to_the_frozen_universe() {
    let builtins = effect_library_types()
        .into_iter()
        .filter(|effect| !matches!(effect, EffectType::External(_)))
        .count();
    assert_eq!(
        builtins,
        crate::EXPECTED_BUILTIN_COUNT,
        "COL-18 adds no EffectType; COL-23 adds the 189th, CMT-07 the 190th, COL-01 the 191st"
    );
    assert_eq!(
        EffectNode::with_defaults(EffectType::AutoCorrect).properties.iter().count(),
        6
    );

    let static_grade = AutoCorrectGrade::new(0.0, 0.0, 0.2, 0.15, 0.2, 35.0).expect("static grade");
    let static_op = EffectRenderOp::AutoCorrect { grade: static_grade };
    assert_eq!(recording_hash_tag(&static_op), 178);
    assert_eq!(shape_tag(&static_op), 178);
    assert_eq!(static_op.estimated_cost(), 2);
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&static_op),
        0
    );
    assert_eq!(
        crate::graph::render_op_requirements(&static_op).temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );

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
    .expect("valid plan");
    let temporal_grade = AutoCorrectGrade::new(0.1, 0.4, 0.2, 0.15, 0.2, 35.0).expect("grade");
    let temporal_op = EffectRenderOp::AutoCorrectTemporal { grade: temporal_grade, plan };
    assert_eq!(recording_hash_tag(&temporal_op), 193);
    assert_eq!(shape_tag(&temporal_op), 193);
    assert_eq!(temporal_op.estimated_cost(), 4, "1 + plan.len()");
    assert_eq!(
        crate::adjustment::render_op_f32_scratch_frames(&temporal_op),
        0
    );
    assert_eq!(
        crate::adjustment::render_op_tile_scratch_bytes(&temporal_op, WIDTH as u32, HEIGHT as u32),
        0
    );
    assert!(crate::spatial_pass_for(&temporal_op).is_none());
    assert_eq!(
        crate::graph::render_op_requirements(&temporal_op).execution_modes,
        EffectExecutionModes::CPU_F32
    );
    // Exact hash: leading tag 193, six grade fields, plan length, each used shift.
    let mut expected = std::collections::hash_map::DefaultHasher::new();
    193_u8.hash(&mut expected);
    temporal_grade.hash_signature(&mut expected);
    plan.len().hash(&mut expected);
    for shift in plan.shifts() {
        shift.numerator().hash(&mut expected);
        shift.denominator().hash(&mut expected);
    }
    let mut actual = std::collections::hash_map::DefaultHasher::new();
    temporal_op.hash_signature(&mut actual);
    assert_eq!(actual.finish(), expected.finish());

    // The op requirement stays tight to the resolved shifts.
    let requirement = crate::graph::render_op_requirements(&temporal_op);
    assert_eq!(requirement.execution_modes, EffectExecutionModes::CPU_F32);
    assert_eq!(
        requirement.roi_from_effect_input,
        EffectRoiPropagation::FullFrame
    );
    assert_eq!(
        requirement.temporal_input,
        EffectTemporalInputExtent {
            past: EffectTemporalSpan::Finite(tt(1, 25)),
            future: EffectTemporalSpan::Finite(tt(1, 25)),
        }
    );
    let one = AutoCorrectTemporalPlan::new([TimelineTime::ZERO; 5], 1).expect("one sample");
    let one_op = EffectRenderOp::AutoCorrectTemporal { grade: temporal_grade, plan: one };
    assert_eq!(
        crate::graph::render_op_requirements(&one_op).temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(one_op.estimated_cost(), 2);
    let clamped = AutoCorrectTemporalPlan::new(
        [
            TimelineTime::ZERO,
            tt(1, 24),
            tt(1, 6),
            TimelineTime::ZERO,
            TimelineTime::ZERO,
        ],
        3,
    )
    .expect("clamped plan");
    let clamped_op = EffectRenderOp::AutoCorrectTemporal { grade: temporal_grade, plan: clamped };
    assert_eq!(
        crate::graph::render_op_requirements(&clamped_op).temporal_input,
        EffectTemporalInputExtent {
            past: EffectTemporalSpan::None,
            future: EffectTemporalSpan::Finite(tt(1, 6)),
        }
    );

    // The u8 dispatcher and the single-frame Float32 dispatcher both refuse the
    // temporal op without mutating pixels; only the exact-time executor runs it.
    let mut u8_pixels = vec![0_u8; WIDTH * HEIGHT * 4];
    let error = crate::adjustment::apply_render_op(
        &mut u8_pixels,
        WIDTH as u32,
        HEIGHT as u32,
        &temporal_op,
        0,
    )
    .expect_err("u8 dispatch must refuse the temporal op");
    assert!(matches!(
        error,
        crate::EffectExecutionError::InvalidRenderParameter {
            op: "auto_correct_temporal",
            parameter: "requires_float32"
        }
    ));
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
        crate::adjustment::ControlledRenderOpF32Error::AutoCorrect(
            crate::AutoCorrectError::TemporalWindowRequired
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
        crate::adjustment::ControlledRenderOpF32Error::AutoCorrect(
            crate::AutoCorrectError::TemporalWindowRequired
        )
    ));
    assert_eq!(bits_of_slice(&partial), partial_original);
}

#[test]
fn a02_definition_floor_is_unbounded_and_instances_specialise_by_temporal_capability() {
    let definition = crate::effect_definition(&EffectType::AutoCorrect).expect("definition");
    let base = definition.execution_contract();
    assert_eq!(base.execution_modes, EffectExecutionModes::CPU_F32);
    assert_eq!(base.temporal_input, EffectTemporalInputExtent::UNBOUNDED);
    assert_eq!(base.roi_propagation, EffectRoiPropagation::FullFrame);
    assert_eq!(base.topology, crate::EffectGraphTopology::LinearChain);
    assert_eq!(base.state_model, crate::EffectStateModel::Stateless);
    assert_eq!(base.determinism, crate::EffectDeterminism::Deterministic);
    assert_eq!(base.resource_lifetime, crate::EffectResourceLifetime::Frame);

    let duration = tt(1, 1);
    let expected_finite = EffectTemporalInputExtent {
        past: EffectTemporalSpan::Finite(duration),
        future: EffectTemporalSpan::Finite(duration),
    };

    // W == 0 static instances specialise to the current frame, even with an
    // inert nonzero scene-detection value and even with a frame context.
    let static_effect =
        auto_correct_effect(&[("trim_black", float(0.2)), ("scene_detection", float(0.5))]);
    let static_program = prepare_program(
        std::slice::from_ref(&static_effect),
        TimelineTime::ZERO,
        duration,
    );
    let static_graph = static_program.evaluate(tt(10, 25)).expect("static graph");
    assert_eq!(static_nodes(&static_graph).len(), 1);
    assert!(temporal_nodes(&static_graph).is_empty());
    assert_eq!(
        stage_contract(&static_graph).temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert_eq!(
        static_graph.primary_temporal_input_extent().expect("extent"),
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert!(!static_graph.requires_primary_temporal_execution());
    assert_eq!(
        static_graph.execution_envelope().aggregate().temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );

    // A statically 100% blend is a universal identity: no node and no temporal
    // capability declaration, even with nonzero smoothing.
    let identity_effect = auto_correct_effect(&[
        ("temporal_smoothing", float(1.0)),
        ("blend_with_original", float(100.0)),
    ]);
    let identity_program = prepare_program(
        std::slice::from_ref(&identity_effect),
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

    // Static nonzero smoothing emits the temporal op and a finite symmetric
    // per-instance contract. First/middle/last owners keep node presence.
    let smoothing_effect = temporal_effect(
        0.5,
        &[
            ("trim_black", float(0.2)),
            ("trim_white", float(0.15)),
            ("neutral_midtones", float(0.2)),
            ("blend_with_original", float(35.0)),
        ],
    );
    let smoothing_program = prepare_program(
        std::slice::from_ref(&smoothing_effect),
        TimelineTime::ZERO,
        duration,
    );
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
        let graph = smoothing_program.evaluate(time).expect("temporal graph");
        let nodes = temporal_nodes(&graph);
        assert_eq!(nodes.len(), 1);
        assert!(static_nodes(&graph).is_empty());
        assert_eq!(nodes[0].2.shifts(), expected_shifts.as_slice());
        assert_eq!(nodes[0].1.temporal_smoothing_seconds(), 0.5);
        assert_eq!(nodes[0].1.trim_black(), 0.2);
        assert_eq!(nodes[0].1.trim_white(), 0.15);
        assert_eq!(nodes[0].1.neutral_midtones(), 0.2);
        assert_eq!(nodes[0].1.blend_with_original(), 35.0);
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
        assert_eq!(
            graph.node_execution_modes(nodes[0].0),
            Some(EffectExecutionModes::CPU_F32)
        );
    }

    // Animated smoothing always owns a temporal node, including at W == 0
    // where the resolved plan collapses to a one-sample current window.
    let mut animated = temporal_effect(0.0, &[("trim_black", float(0.2))]);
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
    let at_zero = animated_program.evaluate(TimelineTime::ZERO).expect("animated zero");
    let zero_nodes = temporal_nodes(&at_zero);
    assert_eq!(
        zero_nodes.len(),
        1,
        "animated smoothing always owns a temporal node"
    );
    assert_eq!(zero_nodes[0].2.len(), 1);
    assert_eq!(zero_nodes[0].2.shifts(), &[TimelineTime::ZERO]);
    assert_eq!(stage_contract(&at_zero).temporal_input, expected_finite);
    assert!(at_zero.requires_primary_temporal_execution());
    assert!(matches!(
        at_zero.admit_resolved_frame_input(),
        Err(crate::EffectExecutionAdmissionError::TemporalInputRequired { .. })
    ));
    let at_two = animated_program.evaluate(tt(2, 25)).expect("animated nonzero");
    let two_nodes = temporal_nodes(&at_two);
    assert_eq!(two_nodes.len(), 1);
    assert_eq!(
        two_nodes[0].2.shifts(),
        &[tt(-1, 25), TimelineTime::ZERO, tt(1, 25)]
    );
    assert_eq!(stage_contract(&at_two).temporal_input, expected_finite);

    // Animated smoothing with a static 100% blend is still the universal
    // identity and declares no temporal capability at any time.
    let mut animated_identity = auto_correct_effect(&[("blend_with_original", float(100.0))]);
    animate_float(
        &mut animated_identity,
        "temporal_smoothing",
        &[(TimelineTime::ZERO, 0.0), (tt(2, 25), 0.5)],
    );
    let animated_identity_program = prepare_program(
        std::slice::from_ref(&animated_identity),
        TimelineTime::ZERO,
        duration,
    );
    for time in [TimelineTime::ZERO, tt(2, 25), tt(10, 25)] {
        let graph = animated_identity_program.evaluate(time).expect("identity");
        assert!(graph.graph().is_identity());
        assert!(temporal_nodes(&graph).is_empty());
        assert_eq!(
            graph.primary_temporal_input_extent().expect("extent"),
            EffectTemporalInputExtent::CURRENT_FRAME
        );
        assert!(!graph.requires_primary_temporal_execution());
    }

    // An animated blend at 100 keeps the node for a temporal-capable instance.
    let mut animated_blend = temporal_effect(0.5, &[("trim_black", float(0.2))]);
    animate_float(
        &mut animated_blend,
        "blend_with_original",
        &[(TimelineTime::ZERO, 100.0), (tt(2, 25), 35.0)],
    );
    let animated_blend_program = prepare_program(
        std::slice::from_ref(&animated_blend),
        TimelineTime::ZERO,
        duration,
    );
    let blend_identity =
        animated_blend_program.evaluate(TimelineTime::ZERO).expect("blend identity");
    let nodes = temporal_nodes(&blend_identity);
    assert_eq!(
        nodes.len(),
        1,
        "animated blend keeps the temporal node at blend 100"
    );
    assert_eq!(nodes[0].1.blend_with_original(), 100.0);
    assert_eq!(
        nodes[0].2.shifts(),
        &[TimelineTime::ZERO, tt(1, 25), tt(6, 25)]
    );
    assert_eq!(
        stage_contract(&blend_identity).temporal_input,
        expected_finite
    );
    let blend_active = animated_blend_program.evaluate(tt(2, 25)).expect("blend active");
    let active_nodes = temporal_nodes(&blend_active);
    assert_eq!(active_nodes.len(), 1);
    assert_eq!(active_nodes[0].1.blend_with_original(), 35.0);

    // Without temporal smoothing, an animated blend stays on the static path.
    let mut animated_static_blend = auto_correct_effect(&[("trim_black", float(0.2))]);
    animate_float(
        &mut animated_static_blend,
        "blend_with_original",
        &[(TimelineTime::ZERO, 100.0), (tt(2, 25), 35.0)],
    );
    let animated_static_program = prepare_program(
        std::slice::from_ref(&animated_static_blend),
        TimelineTime::ZERO,
        duration,
    );
    let static_identity = animated_static_program
        .evaluate(TimelineTime::ZERO)
        .expect("static blend identity");
    assert!(static_identity.graph().is_identity());
    let static_active = animated_static_program.evaluate(tt(2, 25)).expect("static blend active");
    assert_eq!(static_nodes(&static_active).len(), 1);
    assert!(temporal_nodes(&static_active).is_empty());
    assert_eq!(
        stage_contract(&static_active).temporal_input,
        EffectTemporalInputExtent::CURRENT_FRAME
    );
    assert!(!static_active.requires_primary_temporal_execution());

    // The owner time must lie in the half-open frame range for a temporal
    // instance; the builder rejects it rather than clamping to the edge.
    for time in [tt(1, 1), tt(25, 25), tt(-1, 25)] {
        let error = match smoothing_program.evaluate(time) {
            Ok(_) => panic!("out-of-range output time unexpectedly compiled"),
            Err(error) => error,
        };
        assert!(
            matches!(
                error,
                EffectGraphBuildError::InvalidAuthorState { ref reason, .. }
                    if reason.contains("auto correct temporal window time")
            ),
            "{error:?}"
        );
    }
}

#[test]
fn a03_hash_shape_equality_and_cost_track_every_grade_field_and_used_shift() {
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
    let grade = AutoCorrectGrade::new(0.1, 0.2, 0.25, 0.2, 0.3, 40.0).expect("grade");
    let base = EffectRenderOp::AutoCorrectTemporal { grade, plan };
    let base_hash = full_hash(&base);
    for (index, replacement) in [0.2_f32, 0.3, 0.35, 0.3, 0.25, 45.0].into_iter().enumerate() {
        let mut values = [0.1, 0.2, 0.25, 0.2, 0.3, 40.0];
        values[index] = replacement;
        let changed = AutoCorrectGrade::new(
            values[0], values[1], values[2], values[3], values[4], values[5],
        )
        .expect("changed grade");
        let op = EffectRenderOp::AutoCorrectTemporal { grade: changed, plan };
        assert_ne!(
            full_hash(&op),
            base_hash,
            "grade field {index} must change identity"
        );
        assert_eq!(shape_tag(&op), 193);
        assert_eq!(recording_hash_tag(&op), 193);
    }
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
        .expect("clamped first-frame window"),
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
        let op = EffectRenderOp::AutoCorrectTemporal { grade, plan: changed_plan };
        assert_ne!(
            full_hash(&op),
            base_hash,
            "plan {changed_plan:?} must change identity"
        );
        assert_eq!(shape_tag(&op), 193);
        assert_eq!(recording_hash_tag(&op), 193);
        assert_eq!(op.estimated_cost(), 1 + u32::from(changed_plan.len()));
    }
    // Trailing slots beyond `len` are unused: equality, hash and shape ignore them.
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
        full_hash(&EffectRenderOp::AutoCorrectTemporal { grade, plan: trailing_a }),
        full_hash(&EffectRenderOp::AutoCorrectTemporal { grade, plan: trailing_b })
    );
}

// ---------------------------------------------------------------------------
// Temporal executor harness
// ---------------------------------------------------------------------------

struct AutoCorrectProvider {
    extent: EffectFrameExtent,
    identity: EffectTemporalSourceIdentity,
    frames: HashMap<TimelineTime, Vec<[f32; 4]>>,
    requests: Vec<EffectTemporalFrameRequest>,
    retained: usize,
    cancel_after_reads: Option<(usize, ExecutionCancellationToken)>,
}

impl AutoCorrectProvider {
    fn new(frames: impl IntoIterator<Item = (TimelineTime, Vec<[f32; 4]>)>) -> Self {
        Self {
            extent: extent(),
            identity: EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([18; 32]),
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
            (time, labelled_frame(frame as usize))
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

impl EffectTemporalFrameProvider for AutoCorrectProvider {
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
                reason: "auto correct temporal requires the complete input frame".to_owned(),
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
    provider: &mut AutoCorrectProvider,
    budget: usize,
) -> Result<crate::EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
    let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(budget));
    session.execute_prepared_temporal_f32(execution, provider)
}

/// Independent-enough direct kernel call for executor tests: build the
/// chronological window from the resolved plan and frozen sample frames, then
/// run the public-in-crate temporal kernel without the scalar executor.
fn direct_temporal(
    time: TimelineTime,
    current: &[[f32; 4]],
    frames: &HashMap<TimelineTime, Vec<[f32; 4]>>,
    plan: &AutoCorrectTemporalPlan,
    grade: &AutoCorrectGrade,
) -> Vec<[f32; 4]> {
    let mut pixels = current.to_vec();
    let mut neighbours: Vec<Option<Vec<[f32; 4]>>> = Vec::with_capacity(plan.len() as usize);
    for shift in plan.shifts() {
        if shift.is_zero() {
            neighbours.push(None);
        } else {
            let sample_time = time.checked_add(*shift).expect("sample time");
            neighbours.push(Some(
                frames.get(&sample_time).expect("neighbour frame").clone(),
            ));
        }
    }
    let window: Vec<Option<&[[f32; 4]]>> = neighbours.iter().map(Option::as_deref).collect();
    let current_index = plan.current_index().expect("current slot");
    let mut checkpoint = || Ok::<(), ()>(());
    crate::auto_correct::apply_auto_correct_temporal_f32_controlled(
        &mut pixels,
        &window,
        current_index,
        grade,
        &mut checkpoint,
    )
    .expect("direct temporal kernel");
    pixels
}

fn static_current_only(current: &[[f32; 4]], grade: &AutoCorrectGrade) -> Vec<[f32; 4]> {
    let mut pixels = current.to_vec();
    let static_grade = AutoCorrectGrade::new(
        0.0,
        grade.scene_detection(),
        grade.trim_black(),
        grade.trim_white(),
        grade.neutral_midtones(),
        grade.blend_with_original(),
    )
    .expect("static equivalent grade");
    crate::auto_correct_frame_f32(&mut pixels, &static_grade).expect("static kernel");
    pixels
}

#[test]
fn a04_executor_reads_exact_first_middle_last_and_subframe_windows() {
    let duration = tt(1, 1);
    let smoothing = temporal_effect(
        0.5,
        &[
            ("trim_black", float(0.2)),
            ("trim_white", float(0.15)),
            ("neutral_midtones", float(0.2)),
            ("blend_with_original", float(35.0)),
        ],
    );
    let program = prepare_program(
        std::slice::from_ref(&smoothing),
        TimelineTime::ZERO,
        duration,
    );
    let provider = AutoCorrectProvider::frames_for_grid(FPS_25, TimelineTime::ZERO, 25);

    // Middle frame: five exact samples around frame 10.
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
    let mut middle_provider = AutoCorrectProvider::new(
        expected_times
            .iter()
            .map(|time| (*time, provider.frames[time].clone()))
            .collect::<Vec<_>>(),
    );
    let (middle_output, middle_requests) = {
        let output =
            run_temporal(&middle_execution, &mut middle_provider, 64 * 1024).expect("middle run");
        (output, middle_provider.requests.clone())
    };
    assert_eq!(sorted_request_times(&middle_requests), expected_times);
    assert_eq!(
        middle_requests.len(),
        5,
        "current + four distinct neighbours"
    );
    assert_full_frame_requests(&middle_requests);
    assert_eq!(middle_output.provider_requests(), 5);
    let current = &provider.frames[&middle_time];
    let expected = direct_temporal(
        middle_time,
        current,
        &provider.frames,
        &middle_plan,
        &middle_grade,
    );
    assert_eq!(middle_output.tile().pixels(), expected.as_slice());
    assert_ne!(
        middle_output.tile().pixels(),
        static_current_only(current, &middle_grade).as_slice(),
        "the pooled neighbours must change the result relative to current-only"
    );

    // First frame: the clamped window still emits its three distinct targets.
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
    let expected_first_times = expected_sample_times(TimelineTime::ZERO, &first_nodes[0].2);
    let mut first_provider = AutoCorrectProvider::new(
        expected_first_times
            .iter()
            .map(|time| (*time, provider.frames[time].clone()))
            .collect::<Vec<_>>(),
    );
    let first_output =
        run_temporal(&first_execution, &mut first_provider, 64 * 1024).expect("first run");
    assert_eq!(
        sorted_request_times(&first_provider.requests),
        expected_first_times
    );
    assert_full_frame_requests(&first_provider.requests);
    assert_eq!(
        first_output.tile().pixels(),
        direct_temporal(
            TimelineTime::ZERO,
            &provider.frames[&TimelineTime::ZERO],
            &provider.frames,
            &first_nodes[0].2,
            &first_nodes[0].1,
        )
        .as_slice()
    );

    // Last frame: the window is clamped to the final three distinct targets.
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
    let expected_last_times = expected_sample_times(last_time, &last_nodes[0].2);
    assert_eq!(expected_last_times, [tt(18, 25), tt(23, 25), last_time]);
    let mut last_provider = AutoCorrectProvider::new(
        expected_last_times
            .iter()
            .map(|time| (*time, provider.frames[time].clone()))
            .collect::<Vec<_>>(),
    );
    let last_output =
        run_temporal(&last_execution, &mut last_provider, 64 * 1024).expect("last run");
    assert_eq!(
        sorted_request_times(&last_provider.requests),
        expected_last_times
    );
    assert_eq!(
        last_output.tile().pixels(),
        direct_temporal(
            last_time,
            &provider.frames[&last_time],
            &provider.frames,
            &last_nodes[0].2,
            &last_nodes[0].1,
        )
        .as_slice()
    );

    // Subframe output: t stays the current sample, neighbours are exact ticks.
    let subframe_time = tt(52, 125);
    let subframe_program = prepare_program(
        std::slice::from_ref(&temporal_effect(0.1, &[("trim_black", float(0.2))])),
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
    let subframe_frames: HashMap<TimelineTime, Vec<[f32; 4]>> = [
        (tt(9, 25), labelled_frame(9)),
        (subframe_time, labelled_frame(90)),
        (tt(11, 25), labelled_frame(11)),
    ]
    .into_iter()
    .collect();
    let expected_subframe_times = expected_sample_times(subframe_time, &subframe_plan);
    assert_eq!(
        expected_subframe_times,
        [tt(9, 25), subframe_time, tt(11, 25)]
    );
    let mut subframe_provider = AutoCorrectProvider::new(
        expected_subframe_times
            .iter()
            .map(|time| (*time, subframe_frames[time].clone()))
            .collect::<Vec<_>>(),
    );
    let subframe_output =
        run_temporal(&subframe_execution, &mut subframe_provider, 64 * 1024).expect("subframe run");
    assert_eq!(
        sorted_request_times(&subframe_provider.requests),
        expected_subframe_times,
        "subframe neighbours are requested at their exact grid instants"
    );
    assert_eq!(
        subframe_output.tile().pixels(),
        direct_temporal(
            subframe_time,
            &subframe_frames[&subframe_time],
            &subframe_frames,
            &subframe_plan,
            &subframe_nodes[0].1,
        )
        .as_slice()
    );
}

#[test]
fn a05_executor_reads_are_anchored_at_owner_start_ntsc_exact_and_cover_one_frame() {
    // Nonzero available_range.start: the grid is anchored at 4 s, not 0.
    let start = tt(4, 1);
    let duration = tt(1, 1);
    let effect = temporal_effect(
        0.5,
        &[
            ("trim_black", float(0.2)),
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
    let frozen = AutoCorrectProvider::frames_for_grid(FPS_25, start, 25);
    let mut provider = AutoCorrectProvider::new(
        expected_times
            .iter()
            .map(|sample| (*sample, frozen.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let output = run_temporal(&execution, &mut provider, 64 * 1024).expect("origin run");
    assert_eq!(sorted_request_times(&provider.requests), expected_times);
    assert_full_frame_requests(&provider.requests);
    assert!(
        provider
            .requests
            .iter()
            .all(|request| request.time() >= start && request.time() < tt(5, 1)),
        "no request may escape the half-open owner range"
    );
    assert_eq!(
        output.tile().pixels(),
        direct_temporal(
            time,
            &frozen.frames[&time],
            &frozen.frames,
            &nodes[0].2,
            &nodes[0].1
        )
        .as_slice()
    );

    // NTSC 30000/1001: radius 29 at W == 2 s resolves to exact frame ticks.
    let ntsc = Rational::new(30000, 1001);
    let ntsc_duration = tt(6, 1);
    let ntsc_effect = temporal_effect(2.0, &[("trim_black", float(0.2))]);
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
    let ntsc_frozen = AutoCorrectProvider::frames_for_grid(ntsc, TimelineTime::ZERO, 180);
    let mut ntsc_provider = AutoCorrectProvider::new(
        ntsc_expected
            .iter()
            .map(|sample| (*sample, ntsc_frozen.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let ntsc_output =
        run_temporal(&ntsc_execution, &mut ntsc_provider, 64 * 1024).expect("NTSC run");
    assert_eq!(sorted_request_times(&ntsc_provider.requests), ntsc_expected);
    assert_eq!(ntsc_provider.requests.len(), 5);
    assert_eq!(
        ntsc_output.tile().pixels(),
        direct_temporal(
            ntsc_time,
            &ntsc_frozen.frames[&ntsc_time],
            &ntsc_frozen.frames,
            &ntsc_plan,
            &ntsc_nodes[0].1,
        )
        .as_slice()
    );

    // One-frame owner: every target clamps to the current frame, so the plan
    // has length one and the temporal node still exists and owns the read.
    let one_frame_duration = tt(1, 25);
    let one_program = prepare_program(
        std::slice::from_ref(&effect),
        TimelineTime::ZERO,
        one_frame_duration,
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
            past: EffectTemporalSpan::Finite(one_frame_duration),
            future: EffectTemporalSpan::Finite(one_frame_duration),
        }
    );
    let one_frozen = labelled_frame(0);
    let mut one_provider = AutoCorrectProvider::new([(TimelineTime::ZERO, one_frozen.clone())]);
    let one_output =
        run_temporal(&one_execution, &mut one_provider, 64 * 1024).expect("one-frame run");
    assert_eq!(
        sorted_request_times(&one_provider.requests),
        [TimelineTime::ZERO]
    );
    assert_eq!(
        one_output.tile().pixels(),
        static_current_only(&one_frozen, &one_nodes[0].1).as_slice()
    );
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

#[test]
fn a06_upstream_keyframed_effect_is_evaluated_at_each_exact_neighbour_time() {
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

    // The Auto Correct window is resolved from the output time; trim_black is
    // also animated and must use its output-time value for the whole window.
    let mut correct = temporal_effect(
        0.5,
        &[
            ("trim_black", float(0.0)),
            ("trim_white", float(0.15)),
            ("neutral_midtones", float(0.2)),
            ("blend_with_original", float(35.0)),
        ],
    );
    animate_float(
        &mut correct,
        "trim_black",
        &[(TimelineTime::ZERO, 0.0), (time, 1.0)],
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
        grade.trim_black(),
        1.0,
        "controls are resolved at the output time"
    );
    assert_eq!(grade.trim_white(), 0.15);

    let sample_times = expected_sample_times(time, &plan);
    assert_eq!(
        sample_times,
        [tt(4, 25), tt(9, 25), time, tt(11, 25), tt(16, 25)]
    );
    let raw: HashMap<TimelineTime, Vec<[f32; 4]>> = (0..25_i64)
        .map(|frame| (tt(frame, 25), labelled_frame(frame as usize)))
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
        "the keyframed prefix really changes the current frame"
    );
    for sample in &sample_times {
        if *sample != time {
            assert_ne!(
                upstream[sample], raw[sample],
                "the keyframed prefix changes neighbour {sample:?} at its exact time"
            );
        }
    }

    let request = temporal_request(
        time,
        21,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&combined, &request).expect("upstream execution");
    let mut provider = AutoCorrectProvider::new(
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
    assert_eq!(output.tile().pixels(), expected.as_slice());

    // The neighbour pixels are the upstream-evaluated values, not raw frames.
    let raw_expected = direct_temporal(time, &raw[&time], &raw, &plan, &grade);
    assert_ne!(output.tile().pixels(), raw_expected.as_slice());

    // Demand-only collection has no exact-time graph evaluator; a temporal
    // Auto Correct over upstream Effects must fail closed.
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
fn a07_working_set_budget_is_exact_and_refuses_one_byte_short_before_pixel_work() {
    let duration = tt(1, 1);
    for (smoothing, time, window_len, label) in [
        (0.1, tt(10, 25), 3_usize, "N=3 middle"),
        (0.5, tt(10, 25), 5_usize, "N=5 middle"),
        (0.5, TimelineTime::ZERO, 3_usize, "N=3 clamped first"),
    ] {
        let effect = temporal_effect(
            smoothing,
            &[
                ("trim_black", float(0.2)),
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
        let frozen = AutoCorrectProvider::frames_for_grid(FPS_25, TimelineTime::ZERO, 25);
        let frame = |sample: &TimelineTime| (*sample, frozen.frames[sample].clone());
        let expected = direct_temporal(
            time,
            &frozen.frames[&time],
            &frozen.frames,
            &plan,
            &nodes[0].1,
        );

        // Scalar-only gate: provider reports zero retained coverage, so the
        // requirement is exactly max(N, 2) full frames.
        let scalar_only_required = window_len * FRAME_BYTES;
        let mut provider =
            AutoCorrectProvider::new(sample_times.iter().map(frame).collect::<Vec<_>>());
        let output = run_temporal(&execution, &mut provider, scalar_only_required)
            .expect("exact scalar-only budget");
        assert_eq!(output.peak_working_bytes(), scalar_only_required, "{label}");
        assert_eq!(output.provider_requests(), window_len);
        assert_eq!(
            bits_of_slice(output.tile().pixels()),
            bits_of_slice(&expected)
        );

        let mut short =
            AutoCorrectProvider::new(sample_times.iter().map(frame).collect::<Vec<_>>());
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
                    "{label}: {required_bytes} must exceed {budget_bytes}"
                );
            }
            other => panic!("expected typed working-set refusal, got {other:?}"),
        }
        assert!(
            short.requests.is_empty(),
            "{label}: budget refusal must precede provider pixel work"
        );

        // Production-like provider: retains N full frames, so the same direct
        // peak adds to N*F provider coverage = 2*N*F.
        let production_required = scalar_only_required * 2;
        let mut production =
            AutoCorrectProvider::new(sample_times.iter().map(frame).collect::<Vec<_>>())
                .with_retained(scalar_only_required);
        let output = run_temporal(&execution, &mut production, production_required)
            .expect("exact provider-retained budget");
        assert_eq!(output.peak_working_bytes(), production_required, "{label}");

        let mut short =
            AutoCorrectProvider::new(sample_times.iter().map(frame).collect::<Vec<_>>())
                .with_retained(scalar_only_required);
        assert!(matches!(
            run_temporal(&execution, &mut short, production_required - 1),
            Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded { .. })
        ));
        assert!(short.requests.is_empty());
    }

    // N == 1: the scalar executor transfers the uniquely owned terminal graph
    // allocation into the published tile, so the scalar working peak is F
    // (2F+16 for run_temporal's direct full-frame route before the executor
    // tiles). A provider retaining the current frame adds F. Supplying the
    // legacy larger budget exercises the adaptive tiled route; one byte less
    // cannot admit a complete temporal tile and fails closed before pixel work.
    let one_duration = tt(1, 25);
    let one_effect = temporal_effect(0.5, &[("trim_black", float(0.2))]);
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
    let frozen = labelled_frame(3);
    for (retained, budget, expected_peak) in [
        (0_usize, 2 * FRAME_BYTES, FRAME_BYTES),
        (FRAME_BYTES, 3 * FRAME_BYTES, 2 * FRAME_BYTES),
    ] {
        let mut provider = AutoCorrectProvider::new([(TimelineTime::ZERO, frozen.clone())])
            .with_retained(retained);
        let output = run_temporal(&one_execution, &mut provider, budget).expect("exact N=1 budget");
        assert_eq!(output.peak_working_bytes(), expected_peak);
        assert_eq!(output.provider_requests(), 1);
        let mut short = AutoCorrectProvider::new([(TimelineTime::ZERO, frozen.clone())])
            .with_retained(retained);
        assert!(matches!(
            run_temporal(&one_execution, &mut short, budget - 1),
            Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded { .. })
        ));
        assert!(short.requests.is_empty());
    }
}

#[test]
fn a08_partial_output_roi_still_reads_complete_frames_and_runs_full_frame_statistics() {
    let effect = temporal_effect(
        0.1,
        &[
            ("trim_black", float(0.2)),
            ("blend_with_original", float(35.0)),
        ],
    );
    let program = prepare_program(std::slice::from_ref(&effect), TimelineTime::ZERO, tt(1, 1));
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
    let frozen = AutoCorrectProvider::frames_for_grid(FPS_25, TimelineTime::ZERO, 25);
    let mut provider = AutoCorrectProvider::new(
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
    assert!(validate_prefix_with_crop(
        &expected,
        output.tile().pixels(),
        roi
    ));
}

#[test]
fn a09_gpu_planning_is_refused_typed_and_cancel_or_missing_frames_fail_closed() {
    let effect = temporal_effect(
        0.5,
        &[
            ("trim_black", float(0.2)),
            ("blend_with_original", float(35.0)),
        ],
    );
    let program = prepare_program(std::slice::from_ref(&effect), TimelineTime::ZERO, tt(1, 1));
    let time = tt(10, 25);
    let request = temporal_request(
        time,
        51,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&program, &request).expect("gpu refusal execution");
    let nodes = temporal_nodes(execution.graph());
    let node_id = nodes[0].0;
    let expected_times = expected_sample_times(time, &nodes[0].2);

    // Temporal GPU planner rejects CPU-only AutoCorrect typed before publishing
    // any device schedule. There is no GPU kernel, reduction or parity claim.
    let error = execution
        .plan_gpu_execution()
        .expect_err("CPU-only temporal Auto Correct must not get a device schedule");
    match error {
        EffectTemporalGpuPlanBlocker::NodeNotAdmitted { node_id: refused, reason } => {
            assert_eq!(refused, node_id);
            assert!(reason.contains("GPU"), "{reason}");
        }
        other => panic!("expected NodeNotAdmitted, got {other:?}"),
    }

    // Single-frame GPU planning also refuses the temporal graph; it is never
    // lowered to a fused point/spatial pass or a partial schedule.
    let error = crate::lower_effect_graph_to_gpu_plan(execution.graph())
        .expect_err("temporal Auto Correct must not enter the single-frame GPU plan");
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

    // A canceled request fails before expansion or provider work.
    let canceled = ExecutionCancellationToken::new();
    canceled.cancel();
    let canceled_request = temporal_request(time, 52, extent().full_frame_roi(), canceled);
    assert!(matches!(
        prepare_temporal(&program, &canceled_request),
        Err(EffectTemporalExecutionError::Canceled)
    ));

    // A missing provider frame fails closed as the existing typed provider
    // error; no synthetic/edge frame is substituted.
    let frozen = AutoCorrectProvider::frames_for_grid(FPS_25, TimelineTime::ZERO, 25);
    let mut missing = AutoCorrectProvider::new(
        expected_times
            .iter()
            .filter(|sample| **sample != expected_times[2])
            .map(|sample| (*sample, frozen.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    assert!(matches!(
        run_temporal(&execution, &mut missing, 64 * 1024),
        Err(EffectTemporalExecutionError::Provider(
            EffectTemporalFrameProviderError::Unavailable { .. }
        ))
    ));

    // A provider that cancels the shared token after two reads makes the
    // executor stop at its next bounded checkpoint with a typed cancellation;
    // no output is published.
    for cancel_after in [1_usize, 2, 3] {
        let token = ExecutionCancellationToken::new();
        let request = temporal_request(
            time,
            80 + cancel_after as u64,
            extent().full_frame_roi(),
            token.clone(),
        );
        let execution = prepare_temporal(&program, &request).expect("cancel execution");
        let mut provider = AutoCorrectProvider::new(
            expected_times
                .iter()
                .map(|sample| (*sample, frozen.frames[sample].clone()))
                .collect::<Vec<_>>(),
        )
        .cancel_after(cancel_after, token.clone());
        assert!(
            matches!(
                run_temporal(&execution, &mut provider, 64 * 1024),
                Err(EffectTemporalExecutionError::Canceled)
            ),
            "cancellation after {cancel_after} reads must be typed"
        );
        assert_eq!(provider.requests.len(), cancel_after);
        assert!(token.is_canceled());
    }
}

#[test]
fn a10_stacked_auto_corrects_expand_nested_windows_and_deep_stacks_fail_typed() {
    let duration = tt(1, 1);
    let time = tt(10, 25);
    let first = temporal_effect(
        0.1,
        &[
            ("trim_black", float(0.2)),
            ("blend_with_original", float(35.0)),
        ],
    );
    let second = temporal_effect(
        0.1,
        &[
            ("trim_black", float(0.35)),
            ("neutral_midtones", float(0.2)),
            ("blend_with_original", float(50.0)),
        ],
    );
    let program = prepare_program(&[first, second], TimelineTime::ZERO, duration);
    let request = temporal_request(
        time,
        61,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = prepare_temporal(&program, &request).expect("stacked execution");
    let nodes = temporal_nodes(execution.graph());
    assert_eq!(nodes.len(), 2, "two stacked temporal Auto Correct nodes");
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
        "both nodes resolve their plans at the output time"
    );
    assert_eq!(first_grade.trim_black(), 0.2);
    assert_eq!(second_grade.trim_black(), 0.35);

    // Root node samples 9,10,11; each upstream Auto Correct there samples its
    // own ±1 frame window, so the source demands are the contiguous 8..=12.
    let expected_source_times: Vec<TimelineTime> = (8..=12).map(|frame| tt(frame, 25)).collect();
    let raw: HashMap<TimelineTime, Vec<[f32; 4]>> = (0..25_i64)
        .map(|frame| (tt(frame, 25), labelled_frame(frame as usize)))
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

    let mut provider = AutoCorrectProvider::new(
        expected_source_times
            .iter()
            .map(|sample| (*sample, raw[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let output = run_temporal(&execution, &mut provider, 64 * 1024).expect("stacked run");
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
    assert_eq!(output.tile().pixels(), expected.as_slice());
    assert_ne!(
        output.tile().pixels(),
        raw[&time].as_slice(),
        "the stacked corrections must change the current pixels"
    );

    // A deep stack hits the existing finite expansion caps with a typed error
    // instead of panicking, wrapping frames or expanding without bound.
    // W == 10 s at 2 fps has radius 10, so each layer reaches ±10 frames; 30
    // stacked nodes span far beyond the 512-graph-context cap.
    let deep_fps = Rational::new(2, 1);
    let deep_effect = temporal_effect(10.0, &[("trim_black", float(0.2))]);
    let deep_effects = vec![deep_effect; 30];
    let deep_program =
        prepare_program_with_fps(&deep_effects, deep_fps, TimelineTime::ZERO, tt(1000, 1));
    let deep_time = tt(500, 1);
    let deep_root = deep_program.evaluate(deep_time).expect("deep root graph");
    assert_eq!(temporal_nodes(&deep_root).len(), 30);
    let deep_request = temporal_request(
        deep_time,
        62,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let error = match prepare_temporal(&deep_program, &deep_request) {
        Ok(_) => panic!("deep temporal stack unexpectedly prepared"),
        Err(error) => error,
    };
    match error {
        EffectTemporalExecutionError::TemporalProgramLimitExceeded { kind, limit } => {
            assert!(
                kind == "graph contexts" || kind == "expanded values",
                "unexpected limit kind {kind}"
            );
            assert!(limit == 512 || limit == 65_536, "unexpected limit {limit}");
        }
        other => panic!("expected TemporalProgramLimitExceeded, got {other:?}"),
    }
}

#[test]
fn a11_stage_zero_demand_only_and_animated_controls_keep_exact_window_presence() {
    let duration = tt(1, 1);
    let time = tt(10, 25);
    let stage_zero = temporal_effect(
        0.5,
        &[
            ("trim_black", float(0.2)),
            ("blend_with_original", float(35.0)),
        ],
    );
    let program = prepare_program(
        std::slice::from_ref(&stage_zero),
        TimelineTime::ZERO,
        duration,
    );
    let root = program.evaluate(time).expect("stage-zero root graph");
    let request = temporal_request(
        time,
        70,
        extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let plan = temporal_nodes(&root)[0].2;
    let expected_times = expected_sample_times(time, &plan);
    let demands = collect_temporal_frame_demands(&root, &request).expect("stage-zero demands");
    assert_eq!(sorted_request_times(demands.requests()), expected_times);
    assert_eq!(demands.requests().len(), 5);
    assert_full_frame_requests(demands.requests());

    // Animated smoothing at t == 0 resolves W == 0 to a legal one-sample plan;
    // the node is still emitted and still owns the current read.
    let mut animated_zero = temporal_effect(
        0.0,
        &[
            ("trim_black", float(0.2)),
            ("blend_with_original", float(35.0)),
        ],
    );
    animate_float(
        &mut animated_zero,
        "temporal_smoothing",
        &[(TimelineTime::ZERO, 0.0), (tt(2, 25), 0.5)],
    );
    let program = prepare_program(
        std::slice::from_ref(&animated_zero),
        TimelineTime::ZERO,
        duration,
    );
    let zero_execution = prepare_temporal(
        &program,
        &temporal_request(
            TimelineTime::ZERO,
            71,
            extent().full_frame_roi(),
            ExecutionCancellationToken::new(),
        ),
    )
    .expect("animated zero execution");
    let zero_nodes = temporal_nodes(zero_execution.graph());
    assert_eq!(zero_nodes.len(), 1);
    assert_eq!(zero_nodes[0].2.len(), 1);
    assert_eq!(zero_nodes[0].2.shifts(), &[TimelineTime::ZERO]);
    let frozen = AutoCorrectProvider::frames_for_grid(FPS_25, TimelineTime::ZERO, 25);
    let mut zero_provider = AutoCorrectProvider::new([(
        TimelineTime::ZERO,
        frozen.frames[&TimelineTime::ZERO].clone(),
    )]);
    let zero_output =
        run_temporal(&zero_execution, &mut zero_provider, 64 * 1024).expect("animated zero run");
    assert_eq!(
        sorted_request_times(&zero_provider.requests),
        [TimelineTime::ZERO]
    );
    assert_eq!(zero_output.provider_requests(), 1);
    assert_eq!(
        zero_output.tile().pixels(),
        static_current_only(&frozen.frames[&TimelineTime::ZERO], &zero_nodes[0].1).as_slice()
    );

    let two_execution = prepare_temporal(
        &program,
        &temporal_request(
            tt(2, 25),
            72,
            extent().full_frame_roi(),
            ExecutionCancellationToken::new(),
        ),
    )
    .expect("animated nonzero execution");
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
    let two_times = expected_sample_times(tt(2, 25), &two_nodes[0].2);
    let mut two_provider = AutoCorrectProvider::new(
        two_times
            .iter()
            .map(|sample| (*sample, frozen.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let two_output =
        run_temporal(&two_execution, &mut two_provider, 64 * 1024).expect("animated nonzero run");
    assert_eq!(sorted_request_times(&two_provider.requests), two_times);
    assert_eq!(
        two_output.tile().pixels(),
        direct_temporal(
            tt(2, 25),
            &frozen.frames[&tt(2, 25)],
            &frozen.frames,
            &two_nodes[0].2,
            &two_nodes[0].1,
        )
        .as_slice()
    );

    // An animated blend resolving to 100 at this instant keeps the temporal
    // node, consumes its planned reads and returns input bits unchanged.
    let mut animated_blend = temporal_effect(
        0.5,
        &[
            ("trim_black", float(0.2)),
            ("blend_with_original", float(100.0)),
        ],
    );
    animate_float(
        &mut animated_blend,
        "blend_with_original",
        &[(TimelineTime::ZERO, 100.0), (tt(2, 25), 35.0)],
    );
    let program = prepare_program(
        std::slice::from_ref(&animated_blend),
        TimelineTime::ZERO,
        duration,
    );
    let identity_execution = prepare_temporal(
        &program,
        &temporal_request(
            TimelineTime::ZERO,
            73,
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
    assert_eq!(identity_nodes[0].1.blend_with_original(), 100.0);
    assert_eq!(
        identity_nodes[0].2.shifts(),
        &[TimelineTime::ZERO, tt(1, 25), tt(6, 25)]
    );
    let identity_times = expected_sample_times(TimelineTime::ZERO, &identity_nodes[0].2);
    let mut identity_provider = AutoCorrectProvider::new(
        identity_times
            .iter()
            .map(|sample| (*sample, frozen.frames[sample].clone()))
            .collect::<Vec<_>>(),
    );
    let identity_output = run_temporal(&identity_execution, &mut identity_provider, 64 * 1024)
        .expect("animated blend identity run");
    assert_eq!(
        sorted_request_times(&identity_provider.requests),
        identity_times
    );
    assert_eq!(identity_output.provider_requests(), 3);
    assert_eq!(
        bits_of_slice(identity_output.tile().pixels()),
        bits_of_slice(&frozen.frames[&TimelineTime::ZERO]),
        "blend 100 is bit-identical even at the temporal node"
    );
}
