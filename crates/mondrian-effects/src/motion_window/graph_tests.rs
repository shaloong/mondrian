use super::*;
use crate::{
    prepare_temporal_frame_execution, EffectExecutionContinuity, EffectExecutionSession,
    EffectExecutionSessionConfig, EffectFrameExtent, EffectGraphNodeKind, EffectNode,
    EffectNodeExt, EffectProjectGeometry, EffectRenderOp, EffectTemporalExecutionError,
    EffectTemporalExecutionRequest, EffectTemporalFrameProvider, EffectTemporalFrameProviderError,
    EffectTemporalFrameRequest, EffectTemporalSourceIdentity, EffectType, LutPreparationCache,
    PreparedEffectProgram, TemporalGpuStepOperation,
};
use mondrian_core::{
    automation::Keyframe, ExecutionCancellationToken, ImageSampling, PropertyValue, Rational,
    SampleAspectRatio, TimelineTimeRange, WorkingColorSpace,
};
const EXTENT: EffectFrameExtent = EffectFrameExtent::new(41, 31);

fn tt(n: i64) -> TimelineTime {
    TimelineTime::new(n, 25).unwrap()
}
fn program(effect: EffectNode) -> PreparedEffectProgram {
    let frame = EffectFrameContext::new(
        Rational::FPS_25,
        EffectProjectGeometry::new(41, 31, SampleAspectRatio::SQUARE).unwrap(),
        TimelineTimeRange::new(tt(0), tt(40)).unwrap(),
    )
    .unwrap();
    PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &[effect],
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        frame,
        &LutPreparationCache::uncached(),
    )
    .unwrap()
}
fn request(n: i64) -> EffectTemporalExecutionRequest {
    EffectTemporalExecutionRequest::new(
        9,
        EffectExecutionContinuity::Discontinuous,
        tt(n),
        EXTENT,
        ImageSampling::UNIT_SQUARE,
        EXTENT.full_frame_roi(),
        ExecutionCancellationToken::new(),
    )
}
struct Source;
impl EffectTemporalFrameProvider for Source {
    fn source_identity(
        &self,
    ) -> Result<EffectTemporalSourceIdentity, EffectTemporalFrameProviderError> {
        Ok(EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([9; 32]))
    }
    fn retained_coverage_bytes(&self) -> usize {
        0
    }
    fn copy_frame(
        &mut self,
        request: EffectTemporalFrameRequest,
        _: &ExecutionCancellationToken,
        dst: &mut Vec<Pixel>,
    ) -> Result<(), EffectTemporalFrameProviderError> {
        assert_eq!(request.input_roi().region(), EXTENT.full_frame_roi());
        dst.extend((0..41 * 31).map(|i| {
            let v = ((i * 97 + i * i) % 211) as f32 / 211.;
            [v, 1. - v, 2. * v - 0.25, 0.5]
        }));
        Ok(())
    }
}

#[test]
fn motion_blur_graph_round_trip_resolves_unique_window_after_animation() {
    let kind = EffectType::MotionBlur;
    let mut node = EffectNode::with_defaults(kind.clone());
    assert_eq!(node.properties.iter().count(), 5);
    for (name, value) in [
        ("shutter_control", 2),
        ("shutter_samples", 256),
        ("vector_detail", 100),
    ] {
        node.set_static_value_by_parameter(
            &kind.parameter_id(name).unwrap(),
            PropertyValue::Int(value),
        )
        .unwrap();
    }
    for (t, value) in [(0, 180.), (20, 5000.)] {
        node.properties
            .set_keyframe(
                &kind.property_path("shutter_angle"),
                Keyframe::linear(tt(t), PropertyValue::Float(value)),
            )
            .unwrap();
    }
    let reopened =
        serde_json::from_slice::<EffectNode>(&serde_json::to_vec(&node).unwrap()).unwrap();
    let original = program(node);
    let restored = program(reopened);
    assert_eq!(
        original.evaluate(tt(20)).unwrap().semantic_fingerprint(),
        restored.evaluate(tt(20)).unwrap().semantic_fingerprint()
    );
    assert_ne!(
        restored.evaluate(tt(20)).unwrap().semantic_fingerprint(),
        restored.evaluate(tt(5)).unwrap().semantic_fingerprint()
    );
    for (n, count) in [(20, 15), (3, 4), (39, 15)] {
        let exec = prepare_temporal_frame_execution(&restored, &request(n), |_| Ok(11)).unwrap();
        let times = exec
            .demands()
            .requests()
            .iter()
            .map(|r| r.time())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(times.len(), count);
        assert_eq!(times.len(), exec.demands().requests().len());
        assert!(times.contains(&tt(n)));
        assert!(times.iter().all(|&time| time >= tt(0) && time <= tt(n)));
        let device = exec.plan_gpu_execution().unwrap();
        let TemporalGpuStepOperation::Motion {
            inputs,
            grade: crate::motion_window::MotionGrade::Blur(grade),
        } = device.steps()[0].operation()
        else {
            panic!("missing motion blur command")
        };
        assert_eq!(grade.window().current(), count - 1);
        assert_eq!(inputs.len(), count);
        assert_eq!(grade.samples(), 256);
    }
}

#[test]
fn motion_blur_graph_charges_analysis_and_output_against_the_live_window() {
    let program = program(EffectNode::with_defaults(EffectType::MotionBlur));
    let exec = prepare_temporal_frame_execution(&program, &request(12), |_| Ok(12)).unwrap();
    let graph = program.evaluate(tt(12)).unwrap();
    let grade = graph
        .graph()
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::MotionBlur { grade }, ..
            } => Some(grade),
            _ => None,
        })
        .unwrap();
    assert_eq!(grade.window().shifts(), &[tt(-1), tt(0), tt(1)]);
    let bytes = 3 * 41 * 31 * 16 + grade.scratch_bytes([41, 31]).unwrap() as usize;
    let run = |budget| {
        EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(budget))
            .execute_prepared_temporal_f32(&exec, &mut Source)
    };
    let output = run(bytes).unwrap();
    assert_eq!(output.peak_working_bytes(), bytes);
    assert_eq!(output.provider_requests(), 3);
    assert!(
        matches!(run(bytes-1),Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded{required_bytes,budget_bytes}) if required_bytes==bytes && budget_bytes==bytes-1)
    );
}

#[test]
fn motion_blur_graph_zero_exposure_and_single_sample_emit_no_motion_node() {
    for (name, value) in [
        ("shutter_samples", PropertyValue::Int(1)),
        ("shutter_angle", PropertyValue::Float(0.)),
    ] {
        let mut node = EffectNode::with_defaults(EffectType::MotionBlur);
        node.set_static_value_by_parameter(
            &EffectType::MotionBlur.parameter_id(name).unwrap(),
            value,
        )
        .unwrap();
        let graph = program(node).evaluate(tt(4)).unwrap();
        assert!(!graph.graph().nodes.iter().any(|n| matches!(
            &n.kind,
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::MotionBlur { .. }, .. }
        )));
    }
}

#[test]
fn motion_deblur_graph_round_trips_settings_and_clips_to_owner_frames() {
    let kind = EffectType::MotionDeblur;
    let mut node = EffectNode::with_defaults(kind.clone());
    assert_eq!(node.properties.iter().count(), 5);
    for (key, value) in [
        ("duration", PropertyValue::Int(3)),
        ("method", PropertyValue::Enum("high_quality".to_owned())),
        ("sensitivity", PropertyValue::Float(74.)),
    ] {
        node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
            .unwrap();
    }
    for (n, v) in [(0, 30.), (20, 200.)] {
        node.properties
            .set_keyframe(
                &kind.property_path("strength"),
                Keyframe::linear(tt(n), PropertyValue::Float(v)),
            )
            .unwrap();
    }
    let saved = serde_json::to_vec(&node).unwrap();
    let restored = program(serde_json::from_slice(&saved).unwrap());
    assert_eq!(
        restored.evaluate(tt(20)).unwrap().semantic_fingerprint(),
        program(node).evaluate(tt(20)).unwrap().semantic_fingerprint()
    );
    assert_ne!(
        restored.evaluate(tt(20)).unwrap().semantic_fingerprint(),
        restored.evaluate(tt(5)).unwrap().semantic_fingerprint()
    );
    for (n, lo, hi) in [(0, 0, 3), (7, 4, 10), (39, 36, 39)] {
        let exec = prepare_temporal_frame_execution(&restored, &request(n), |_| Ok(11)).unwrap();
        let mut times = exec.demands().requests().iter().map(|r| r.time()).collect::<Vec<_>>();
        times.sort_unstable();
        assert_eq!(times, (lo..=hi).map(tt).collect::<Vec<_>>());
        let device = exec.plan_gpu_execution().unwrap();
        let TemporalGpuStepOperation::Motion {
            inputs,
            grade: crate::motion_window::MotionGrade::Deblur(grade),
        } = device.steps()[0].operation()
        else {
            panic!("missing motion deblur command")
        };
        assert_eq!(grade.axes(), 6);
        assert_eq!(grade.window().current(), (n - lo) as usize);
        assert_eq!(inputs.len(), times.len());
        let bytes = times.len() * 41 * 31 * 16 + grade.scratch_bytes([41, 31]).unwrap() as usize;
        let run = |budget| {
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(budget))
                .execute_prepared_temporal_f32(&exec, &mut Source)
        };
        let output = run(bytes).unwrap();
        assert_eq!(output.peak_working_bytes(), bytes);
        assert_eq!(output.provider_requests(), times.len());
        assert!(
            matches!(run(bytes-1),Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded{required_bytes,budget_bytes}) if required_bytes==bytes && budget_bytes==bytes-1)
        );
    }
}

#[test]
fn motion_deblur_graph_zero_controls_are_exact_identities_without_neighbors() {
    for name in ["strength", "sensitivity"] {
        let kind = EffectType::MotionDeblur;
        let mut node = EffectNode::with_defaults(kind.clone());
        node.set_static_value_by_parameter(
            &kind.parameter_id(name).unwrap(),
            PropertyValue::Float(0.),
        )
        .unwrap();
        let graph = program(node).evaluate(tt(4)).unwrap();
        assert!(!graph.graph().nodes.iter().any(|n| matches!(
            &n.kind,
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::MotionDeblur { .. }, .. }
        )));
    }
}

#[test]
fn every_motion_consumer_requires_its_algorithm_descriptor() {
    for kind in [
        EffectType::MotionBlur,
        EffectType::MotionDeblur,
        EffectType::Timewarp,
    ] {
        let mut node = EffectNode::with_defaults(kind.clone());
        program(node.clone());
        node.properties.remove_property(&kind.property_path("flow_algorithm")).unwrap();
        let Err(crate::EffectGraphBuildError::InvalidAuthorState { reason, .. }) =
            PreparedEffectProgram::prepare(&[node], &[], WorkingColorSpace::LinearRec709)
        else {
            panic!("incomplete {kind:?} should be rejected at schema admission")
        };
        assert!(reason.contains("flow_algorithm"), "{reason}");
    }
}

#[test]
fn motion_algorithm_is_frozen_in_both_graph_identities() {
    for kind in [EffectType::MotionBlur, EffectType::MotionDeblur] {
        let mut node = EffectNode::with_defaults(kind.clone());
        let default = program(node.clone()).evaluate(tt(10)).unwrap().semantic_fingerprint();
        node.set_static_value_by_parameter(
            &kind.parameter_id("flow_algorithm").unwrap(),
            PropertyValue::Enum("translation_lk".into()),
        )
        .unwrap();
        let other = program(node);
        assert_ne!(
            default,
            other.evaluate(tt(10)).unwrap().semantic_fingerprint()
        );
        let schedule = prepare_temporal_frame_execution(&other, &request(10), |_| Ok(1))
            .unwrap()
            .plan_gpu_execution()
            .unwrap();
        let TemporalGpuStepOperation::Motion { grade, .. } = schedule.steps()[0].operation() else {
            panic!()
        };
        let plan = grade.filter().flow_plan([100, 100]).unwrap();
        assert_eq!(
            plan.levels().filter(|level| level.search.produces_grid()).count(),
            1
        );
    }
}
