//! Published temporal Filter through the ordinary Timeline, worker, and Export paths.

use super::*;
use crate::app::product_action::*;
use mondrian_core::automation::{
    AnimationChannelValue, KeyframeInterpolation, ParameterValueWrite,
};
use mondrian_core::{FramePosition, PropertyValue, Rational, Resolution, TimelineTime};

#[path = "retimer_plugin_tests.rs"]
mod retimer_plugin_tests;

#[path = "sequential_plugin_tests.rs"]
mod sequential_plugin_tests;

#[path = "upstream_plugin_tests.rs"]
mod upstream_plugin_tests;

#[test]
fn cpu_deadline_terminal_keeps_original_demand_and_never_poisons_frame_failure_memory() {
    use crate::app::preview_cpu_fallback_task::{
        PreviewCpuFallbackAttempt, PreviewCpuFallbackPending, PreviewCpuFallbackStopped,
        PreviewCpuOutputTarget,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = state_with_solid_color_clip(Color::from_hex(0x244C7A));
    state.play().unwrap();
    let identity = state.pending_playback_frame_demand_identity().unwrap();
    let runtime = PreviewProductionRuntime::<()>::new_without_workers_for_test();
    runtime.synchronize_transport_intent(state.preview_transport_intent());
    let generation = runtime.execution.borrow().generation();
    let cancellation = runtime.execution.borrow().generation_cancellation();
    let key = PreviewOutputKey::new(
        state.active_sequence().unwrap().id,
        1,
        1,
        test_preview_semantic_identity(7782),
    );
    let attempt = PreviewCpuFallbackAttempt {
        generation,
        epoch: identity.epoch,
        semantic_key: key.clone(),
        output_key: key.clone(),
        intent: state.preview_execution_snapshot(Instant::now()).transport().playback_intent(),
        target: PreviewCpuOutputTarget::WorkingGpu,
        candidate_id: Some(7),
        reusable: false,
        speculative: false,
    };
    let stopped = || PreviewCpuFallbackStopped {
        elapsed: std::time::Duration::ZERO,
        delivery_deadline: None,
        attempt: Some(attempt.clone()),
        generation,
        epoch: identity.epoch,
        output_key: key.clone(),
        demand_identity: Some(identity),
        reason: mondrian_effects::EffectProcessorStopReason::DeadlineExpired,
    };
    runtime.cpu_fallback_in_flight.replace(Some(PreviewCpuFallbackPending {
        attempt: attempt.clone(),
        cancellation: mondrian_core::ExecutionCancellationToken::new(),
        deferred_stop: None,
        completion: None,
    }));
    let outcome = runtime.observe_cpu_fallback_stopped(Box::new(stopped()), Instant::now());
    assert_eq!(
        outcome.frame_delivery_candidates,
        vec![mondrian_playback::FrameDeliveryCandidate::for_demand(
            identity,
            mondrian_playback::FrameDeliveryKind::Late,
        ),]
    );
    assert!(runtime.cpu_fallback_in_flight.borrow().is_none());
    assert!(runtime.cpu_fallback_failure.borrow().is_none());
    assert!(
        !cancellation.is_canceled(),
        "child expiry cannot cancel its generation"
    );
    assert_eq!(
        state.pending_playback_frame_demand_identity(),
        Some(identity),
        "the adapter reports a candidate; only Playback may consume it"
    );

    // During grace the worker is already free. Hold only the original
    // terminal and emit it once, without waiting on a wall-clock timer.
    let now = Instant::now();
    let end = now + std::time::Duration::from_secs(1);
    for replaced in [false, true] {
        runtime.cpu_fallback_in_flight.replace(Some(PreviewCpuFallbackPending {
            attempt: attempt.clone(),
            cancellation: mondrian_core::ExecutionCancellationToken::new(),
            deferred_stop: None,
            completion: None,
        }));
        let deferred = PreviewCpuFallbackStopped { delivery_deadline: Some(end), ..stopped() };
        let early = runtime.observe_cpu_fallback_stopped(Box::new(deferred), now);
        assert!(
            !early.needs_follow_up_poll,
            "let the Playback clock wake the adapter"
        );
        assert!(early.frame_delivery_candidates.is_empty());
        // Playback still accepts a degraded presentation at the exact boundary.
        let boundary = runtime.poll_deferred_cpu_stop(|| end).unwrap();
        assert!(boundary.frame_delivery_candidates.is_empty());
        if replaced {
            runtime.stop_cpu_fallback_pending(None);
        }
        let after = || end + std::time::Duration::from_nanos(1);
        let due = runtime.poll_deferred_cpu_stop(after);
        if replaced {
            assert!(due.is_none());
        } else {
            assert_eq!(
                due.unwrap().frame_delivery_candidates,
                outcome.frame_delivery_candidates
            );
        }
        assert!(runtime.poll_deferred_cpu_stop(after).is_none());
    }

    let mut successor = attempt.clone();
    successor.output_key = key.with_execution_nonce(8);
    runtime.cpu_fallback_in_flight.replace(Some(PreviewCpuFallbackPending {
        attempt: successor.clone(),
        cancellation: mondrian_core::ExecutionCancellationToken::new(),
        deferred_stop: None,
        completion: None,
    }));
    let outcome = runtime.observe_cpu_fallback_stopped(Box::new(stopped()), Instant::now());
    assert!(outcome.frame_delivery_candidates.is_empty());
    assert_eq!(
        runtime.cpu_fallback_in_flight.borrow().as_ref().unwrap().attempt,
        successor,
        "an obsolete completion cannot retire the newer physical attempt"
    );
    assert!(runtime.cpu_fallback_failure.borrow().is_none());

    let canceled = || PreviewCpuFallbackStopped {
        reason: mondrian_effects::EffectProcessorStopReason::Canceled,
        ..stopped()
    };
    let outcome = runtime.observe_cpu_fallback_stopped(Box::new(canceled()), Instant::now());
    assert!(
        !outcome.candidate_retry_required,
        "the replacement is already scheduled"
    );
    assert!(outcome.frame_delivery_candidates.is_empty());
    use mondrian_core::execution_cancellation::ExecutionCancellationReason;
    let old_cancellation =
        runtime.cpu_fallback_in_flight.borrow().as_ref().unwrap().cancellation.clone();
    let mut next_frame = successor.clone();
    next_frame.intent.frame += 1;
    runtime.stop_cpu_fallback_pending(Some(&next_frame));
    assert_eq!(
        old_cancellation.reason(),
        Some(ExecutionCancellationReason::FrameReplaced)
    );

    let mut changed_quality = next_frame.clone();
    changed_quality.intent.quality_revision += 1;
    let mut changed_generation = next_frame;
    changed_generation.generation += 1;
    for next in [changed_generation, changed_quality] {
        runtime.cpu_fallback_in_flight.replace(Some(PreviewCpuFallbackPending {
            attempt: successor.clone(),
            cancellation: mondrian_core::ExecutionCancellationToken::new(),
            deferred_stop: None,
            completion: None,
        }));
        let cancellation =
            runtime.cpu_fallback_in_flight.borrow().as_ref().unwrap().cancellation.clone();
        runtime.stop_cpu_fallback_pending(Some(&next));
        assert_eq!(
            cancellation.reason(),
            Some(ExecutionCancellationReason::Canceled)
        );
    }
    runtime.execution.borrow_mut().set_pending(true);
    let outcome = runtime.observe_cpu_fallback_stopped(Box::new(canceled()), Instant::now());
    assert!(
        outcome.candidate_retry_required,
        "retry admission against the freed worker slot"
    );
    assert!(outcome.frame_delivery_candidates.is_empty());
    let outcome = runtime.observe_cpu_fallback_stopped(Box::new(stopped()), Instant::now());
    assert!(
        outcome.candidate_retry_required,
        "deadline also releases the worker slot"
    );
    assert!(outcome.frame_delivery_candidates.is_empty());
}

#[test]
fn processor_start_window_uses_the_original_demand_projection() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = state_with_solid_color_clip(Color::WHITE);
    state.play().unwrap();
    let mut demand = state.playback_engine.pending_frame_demand().unwrap();
    let nominal = Instant::now();
    let grace = std::time::Duration::from_micros(137);
    demand.late_presentation_grace_ns = grace.as_nanos() as u64;
    let snapshot = PreviewFrameDemandSnapshot::new(demand, Some(nominal + grace));
    assert_eq!(snapshot.start_deadline(), Some(nominal));
    assert_eq!(snapshot.adapter_deadline(), Some(nominal + grace));
    assert_eq!(
        PreviewFrameDemandSnapshot::new(demand, None).start_deadline(),
        None
    );
    demand.late_presentation_grace_ns = 0;
    assert_eq!(
        PreviewFrameDemandSnapshot::new(demand, Some(nominal)).start_deadline(),
        None
    );
}

fn current_transport_at_deadline(state: &AppState, deadline: Instant) -> PreviewTransportSnapshot {
    let playback = state.playback_engine.snapshot();
    let demand = state.playback_engine.pending_frame_demand().unwrap();
    PreviewTransportSnapshot::new(
        playback.state,
        playback.position,
        playback.rate,
        playback.epoch,
        playback.quality_revision,
        state.playback_preview_resolution_scale(),
        state.last_timeline_seek_source,
        Some(PreviewFrameDemandSnapshot::new(demand, Some(deadline))),
    )
}

#[test]
fn expired_current_demand_does_not_take_ticketless_cpu_preparation() {
    use crate::app::preview_cpu_fallback_task::{
        PreviewCpuFallbackAttempt, PreviewCpuOutputTarget,
    };
    use mondrian_playback::{FrameDeliveryCandidate, FrameDeliveryKind};

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = state_with_solid_color_clip(Color::WHITE);
    state.play().unwrap();
    let runtime = PreviewProductionRuntime::<()>::new_without_workers_for_test();
    let demand = state.playback_engine.pending_frame_demand().unwrap();
    let deadline = Instant::now();
    let transport = current_transport_at_deadline(&state, deadline);
    let key = PreviewOutputKey::new(
        state.active_sequence().unwrap().id,
        1,
        1,
        test_preview_semantic_identity(7782),
    );
    let mut attempt = PreviewCpuFallbackAttempt {
        generation: runtime.execution.borrow().generation(),
        epoch: transport.epoch(),
        semantic_key: key.clone(),
        output_key: key.with_execution_nonce(1),
        intent: transport.playback_intent(),
        target: PreviewCpuOutputTarget::WorkingGpu,
        candidate_id: Some(1),
        reusable: false,
        speculative: true,
    };

    assert!(!runtime.defer_expired_cpu_preparation(&attempt, transport, deadline));
    let expired = deadline + Duration::from_millis(1);
    assert!(runtime.defer_expired_cpu_preparation(&attempt, transport, expired));
    assert_eq!(
        runtime.take_visual_terminal_candidates(Some(demand.identity())),
        vec![FrameDeliveryCandidate::for_demand(
            demand.identity(),
            FrameDeliveryKind::Late
        )],
    );
    assert_eq!(
        state.pending_playback_frame_demand_identity(),
        Some(demand.identity())
    );

    attempt.speculative = false;
    assert!(!runtime.defer_expired_cpu_preparation(&attempt, transport, expired));
}

#[test]
fn expired_cpu_admission_keeps_the_next_picture_and_reports_late_once() {
    use crate::app::preview_cpu_fallback_task::{
        PreviewCpuFallbackAttempt, PreviewCpuFallbackPending, PreviewCpuOutputTarget,
    };
    use mondrian_playback::{FrameDeliveryCandidate, FrameDeliveryKind};

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = state_with_solid_color_clip(Color::WHITE);
    with_preview_runtime(|runtime| {
        let evaluation = resolve_evaluation(
            runtime,
            &mut state,
            0,
            Some(Resolution { width: 4, height: 4 }),
        );
        let key = &evaluation.output_key;
        let resolved =
            ResolvedPlanView::from_evaluation(&evaluation, key.clone(), key.clone(), false);
        state.play().unwrap();
        runtime.synchronize_transport_intent(state.preview_transport_intent());
        let demand = state.playback_engine.pending_frame_demand().unwrap();
        let now = Instant::now();
        let deadline = now - state.playback_engine.frame_period().unwrap();
        let transport = current_transport_at_deadline(&state, deadline);
        let successor = state.preview_successor_execution_request(now).unwrap();
        let expired =
            PreviewExecutionSnapshot::new(None, transport, successor.snapshot().viewer_display());
        let attempt = PreviewCpuFallbackAttempt {
            generation: runtime.execution.borrow().generation(),
            epoch: transport.epoch(),
            semantic_key: key.clone(),
            output_key: key.with_execution_nonce(1),
            intent: successor.snapshot().transport().playback_intent(),
            target: PreviewCpuOutputTarget::WorkingGpu,
            candidate_id: Some(1),
            reusable: false,
            speculative: true,
        };
        let cancellation = mondrian_core::ExecutionCancellationToken::new();
        runtime.cpu_fallback_in_flight.replace(Some(PreviewCpuFallbackPending {
            attempt: attempt.clone(),
            cancellation: cancellation.clone(),
            deferred_stop: None,
            completion: None,
        }));
        // The evaluation workers can still wake the shared watch. Observe
        // only synchronous admission while keeping their channel live.
        let (admission, watch) = preview_work_notification_channel();
        let workers = std::mem::replace(&mut runtime.work_notifier, admission);
        let before = watch.revision();
        let poll = |target| {
            assert!(matches!(
                runtime.schedule_cpu_fallback(
                    &expired, &resolved, key.width, key.height, false, target,
                ),
                PreviewGpuFrameState::Loading
            ));
            assert!(!cancellation.is_canceled());
            assert_eq!(
                runtime.cpu_fallback_in_flight.borrow().as_ref().unwrap().attempt,
                attempt
            );
        };
        poll(PreviewCpuOutputTarget::WorkingGpu);
        let notified = watch.revision();
        assert_ne!(notified, before);
        workers.result_became_pollable();
        poll(PreviewCpuOutputTarget::Raster);
        assert_eq!(watch.revision(), notified);
        runtime.work_notifier = workers;
        assert_eq!(
            runtime.take_visual_terminal_candidates(Some(demand.identity())),
            vec![FrameDeliveryCandidate::for_demand(
                demand.identity(),
                FrameDeliveryKind::Late
            )],
        );
        assert_eq!(
            state.pending_playback_frame_demand_identity(),
            Some(demand.identity())
        );
    });
}

#[test]
fn expired_cpu_successor_reports_a_stop_without_retry_or_current_delivery() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = state_with_solid_color_clip(Color::WHITE);
    with_preview_runtime(|runtime| {
        let evaluation = resolve_evaluation(
            runtime,
            &mut state,
            1,
            Some(Resolution { width: 4, height: 4 }),
        );
        let resolved = ResolvedPlanView::from_evaluation(
            &evaluation,
            evaluation.output_key.clone(),
            evaluation.output_key.clone(),
            false,
        );
        state.seek(0).unwrap();
        state.play().unwrap();
        let current = state.pending_playback_frame_demand_identity().unwrap();
        let now = Instant::now();
        let request = state.preview_successor_execution_request(now).unwrap();
        let snapshot = request.snapshot();
        let transport = snapshot.transport();
        assert_eq!(transport.current_frame(), evaluation.key.frame);
        assert!(transport.demand().is_none());
        let expired = PreviewExecutionSnapshot::new(
            None,
            transport.with_priming_work_deadline(Some(now)),
            snapshot.viewer_display(),
        );

        let outcome = runtime.schedule_cpu_fallback(
            &expired,
            &resolved,
            evaluation.key.width,
            evaluation.key.height,
            true,
            crate::app::preview_cpu_fallback_task::PreviewCpuOutputTarget::WorkingGpu,
        );
        assert!(
            matches!(outcome, PreviewGpuFrameState::Unavailable(reason)
                if reason.disposition() == PreviewUnavailabilityDisposition::Stopped),
            "expired ticketless work has to report a stop to the existing preroll observer"
        );
        assert!(runtime.cpu_fallback_in_flight.borrow().is_none());
        assert!(runtime.cpu_fallback_failure.borrow().is_none());
        assert_eq!(
            state.pending_playback_frame_demand_identity(),
            Some(current)
        );
    });
}

#[test]
fn cpu_successor_leaves_active_attempt_in_its_original_slot() {
    use crate::app::preview_cpu_fallback_task::{
        PreviewCpuFallbackAttempt, PreviewCpuFallbackPending, PreviewCpuOutputTarget,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = state_with_solid_color_clip(Color::WHITE);
    with_preview_runtime(|runtime| {
        let evaluation = resolve_evaluation(
            runtime,
            &mut state,
            1,
            Some(Resolution { width: 4, height: 4 }),
        );
        let resolved = ResolvedPlanView::from_evaluation(
            &evaluation,
            evaluation.output_key.clone(),
            evaluation.output_key.clone(),
            false,
        );
        state.seek(0).unwrap();
        state.play().unwrap();
        let sampled_at = Instant::now();
        let current = state.preview_execution_snapshot(sampled_at).transport();
        let successor = state.preview_successor_execution_request(sampled_at).unwrap();
        let target = PreviewCpuOutputTarget::WorkingGpu;
        let attempt = PreviewCpuFallbackAttempt {
            generation: runtime.execution.borrow().generation(),
            epoch: current.epoch(),
            semantic_key: evaluation.output_key.clone(),
            output_key: evaluation.output_key.clone(),
            intent: current.playback_intent(),
            target,
            candidate_id: Some(1),
            reusable: false,
            speculative: false,
        };
        for speculative in [false, true] {
            let attempt = PreviewCpuFallbackAttempt { speculative, ..attempt.clone() };
            let cancellation = mondrian_core::ExecutionCancellationToken::new();
            // The worker already received this attempt, so the submission
            // channel has room while the attempt still owns the active slot.
            runtime.cpu_fallback_in_flight.replace(Some(PreviewCpuFallbackPending {
                attempt: attempt.clone(),
                cancellation: cancellation.clone(),
                deferred_stop: None,
                completion: None,
            }));
            assert!(matches!(
                runtime.schedule_cpu_fallback(
                    successor.snapshot(),
                    &resolved,
                    evaluation.key.width,
                    evaluation.key.height,
                    true,
                    target,
                ),
                PreviewGpuFrameState::Loading
            ));
            assert_eq!(
                runtime.cpu_fallback_in_flight.borrow().as_ref().unwrap().attempt,
                attempt
            );
            assert!(!cancellation.is_canceled());
        }
    });
}

#[test]
fn complete_cpu_route_remains_authoritative_for_gpu_capable_source_pixels() {
    use crate::app::preview_viewer_plan::gpu_composite_layers_for_resolved_with_session;
    use mondrian_renderer::GpuCompositingBlockerReason;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();
    let mut elements = [ResolvedPreviewElement::Media {
        frame: test_media_frame(80),
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
        effect_graph: mondrian_effects::identity_compiled_effect_graph().unwrap(),
        prepared_effect_route: None,
        frame_seed: 0,
    }];
    let mut scratch = TimelineCompositeScratch::default();
    assert!(
        gpu_composite_layers_for_resolved_with_session(
            &elements,
            WorkingColorSpace::LinearRec709,
            &mut scratch,
        )
        .is_ok(),
        "control: the source and graph themselves support GPU lowering"
    );
    let ResolvedPreviewElement::Media { prepared_effect_route, .. } = &mut elements[0] else {
        unreachable!()
    };
    *prepared_effect_route = Some(Box::new(
        mondrian_renderer::PreparedTimelinePreviewEffectRoute::Cpu { processor_input: None },
    ));
    assert_eq!(
        gpu_composite_layers_for_resolved_with_session(
            &elements,
            WorkingColorSpace::LinearRec709,
            &mut scratch,
        )
        .err()
        .expect("the preselected complete CPU route must reach its existing compositor"),
        GpuCompositingBlockerReason::EffectRequiresCpu
    );
    let [ResolvedPreviewElement::Media { frame, effect_graph, prepared_effect_route, .. }] =
        elements
    else {
        unreachable!()
    };
    let transition = [ResolvedPreviewElement::CrossDissolve {
        left: Box::new(
            crate::app::preview_viewer_plan::ResolvedPreviewTransitionInput::Media {
                frame,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                effect_graph,
                prepared_effect_route,
                frame_seed: 0,
            },
        ),
        right: Box::new(
            crate::app::preview_viewer_plan::ResolvedPreviewTransitionInput::Transparent,
        ),
        progress: 0.5,
    }];
    assert_eq!(
        gpu_composite_layers_for_resolved_with_session(
            &transition,
            WorkingColorSpace::LinearRec709,
            &mut scratch,
        )
        .err()
        .expect("transition media must honor the same preselected route"),
        GpuCompositingBlockerReason::EffectRequiresCpu,
    );
}

fn resolve_evaluation(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    frame: i64,
    target: Option<Resolution>,
) -> Arc<ResolvedFrameEvaluation> {
    state.seek(frame).unwrap();
    resolve_requested_evaluation(runtime, state, frame, target)
}

fn resolve_requested_evaluation(
    runtime: &PreviewProductionRuntime<()>,
    state: &AppState,
    frame: i64,
    target: Option<Resolution>,
) -> Arc<ResolvedFrameEvaluation> {
    runtime.synchronize_transport_intent(state.preview_transport_intent());
    let snapshot = state.preview_execution_snapshot(Instant::now());
    let sequence = state.active_sequence().unwrap();
    let target = target.unwrap_or(sequence.settings.resolution);
    let color = sequence
        .settings
        .root_program_color_context(state.project_color_environment())
        .unwrap();
    let key = FrameEvaluationKey {
        sequence_id: sequence.id,
        sequence_revision: sequence.revision,
        author_generation: snapshot.authoring().unwrap().author_generation(),
        frame,
        width: target.width,
        height: target.height,
        runtime_scale: runtime.execution_scale(&snapshot),
        raster_requirement: runtime.raster_requirement.get(),
        display_color_space: ColorSpace::Srgb,
        display_contract_identity: None,
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let watch = runtime.work_watch();
    loop {
        let observed = watch.revision();
        runtime.poll_playback_work(None, snapshot.transport().intent());
        match runtime.acquire_frame_evaluation(
            &snapshot,
            state,
            sequence,
            frame,
            target.width,
            target.height,
            color.clone(),
            key,
        ) {
            FrameResolutionOutcome::Ready(ready) => return ready,
            FrameResolutionOutcome::Pending(_) => {}
            FrameResolutionOutcome::Unavailable(reason) => {
                panic!("actual temporal Preview frame {frame}: {}", reason.detail())
            }
            FrameResolutionOutcome::Empty => panic!("actual media Timeline is not empty"),
        }
        assert!(Instant::now() < deadline, "temporal Preview did not settle");
        // Observe before polling so a producer ready during this turn
        // also wakes the wait. Keep the previous bound for unticketed retries.
        watch.wait_for_change(
            observed,
            deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(1)),
        );
    }
}

fn schedule_working(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    frame: i64,
    target: Option<Resolution>,
) -> Arc<ResolvedFrameEvaluation> {
    let evaluation = resolve_evaluation(runtime, state, frame, target);
    schedule_working_evaluation(runtime, state, &evaluation);
    evaluation
}

fn schedule_working_evaluation(
    runtime: &PreviewProductionRuntime<()>,
    state: &AppState,
    evaluation: &ResolvedFrameEvaluation,
) {
    let snapshot = state.preview_execution_snapshot(Instant::now());
    // Ready means the immutable Timeline plan is ready. Ordinary current-frame
    // Custom processors still run in the existing CPU composition task, which
    // owns the late-source client. The synchronous no-input test helper cannot
    // execute a temporal native Filter.
    assert_eq!(evaluation.reuse_policy, EvaluationReusePolicy::Transient);
    let resolved = ResolvedPlanView::from_evaluation(
        evaluation,
        evaluation.output_key.clone(),
        evaluation.output_key.clone(),
        false,
    );
    assert!(matches!(
        runtime.schedule_cpu_fallback(
            &snapshot,
            &resolved,
            evaluation.key.width,
            evaluation.key.height,
            false,
            crate::app::preview_cpu_fallback_task::PreviewCpuOutputTarget::WorkingGpu,
        ),
        PreviewGpuFrameState::Loading
    ));
}

fn acquire_working(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    frame: i64,
) -> (
    mondrian_renderer::CpuColorFrame,
    mondrian_effects::EffectProcessorFeedbackBatch,
) {
    acquire_working_at(runtime, state, frame, None)
}

fn acquire_working_at(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    frame: i64,
    target: Option<Resolution>,
) -> (
    mondrian_renderer::CpuColorFrame,
    mondrian_effects::EffectProcessorFeedbackBatch,
) {
    let (frame, feedback, _) =
        acquire_working_with_preparation_feedback(runtime, state, frame, target);
    (frame, feedback)
}

fn acquire_working_with_preparation_feedback(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    frame: i64,
    target: Option<Resolution>,
) -> (
    mondrian_renderer::CpuColorFrame,
    mondrian_effects::EffectProcessorFeedbackBatch,
    Option<Box<crate::app::preview_processor_feedback::PreviewProcessorFeedbackUpdate>>,
) {
    let _evaluation = schedule_working(runtime, state, frame, target);
    let snapshot = state.preview_execution_snapshot(Instant::now());
    await_working_with_preparation_feedback(runtime, &snapshot)
}

fn await_working_with_preparation_feedback(
    runtime: &PreviewProductionRuntime<()>,
    snapshot: &PreviewExecutionSnapshot<'_>,
) -> (
    mondrian_renderer::CpuColorFrame,
    mondrian_effects::EffectProcessorFeedbackBatch,
    Option<Box<crate::app::preview_processor_feedback::PreviewProcessorFeedbackUpdate>>,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut feedback = None;
    let mut preparation = None;
    let watch = runtime.work_watch();
    loop {
        let observed = watch.revision();
        let poll = runtime.poll_playback_work(None, snapshot.transport().intent());
        if let Some(update) = poll.completed_preparation_feedback {
            assert!(
                preparation.replace(update).is_none(),
                "one prepared Timeline completion"
            );
        }
        if let Some(update) = poll.processor_feedback {
            feedback = Some(update.feedback);
        }
        if let Some((_, failure)) = runtime.cpu_fallback_failure.borrow().as_ref() {
            panic!(
                "actual CPU Preview frame {}: {}",
                snapshot.transport().current_frame(),
                failure.detail
            );
        }
        if let Some(pending) = runtime.cpu_fallback_in_flight.borrow().as_ref()
            && pending.completion.is_some()
        {
            let working = runtime
                .frame_store
                .borrow_mut()
                .viewer_working_frame(&pending.attempt.output_key)
                .expect("original CPU task published its admitted working frame");
            return (
                (*working).clone(),
                feedback.expect("CPU result delivered native feedback through the production poll"),
                preparation,
            );
        }
        assert!(
            Instant::now() < deadline,
            "actual CPU Preview did not settle"
        );
        // Observe before polling so a producer ready during this turn
        // also wakes the wait. Keep the previous bound for unticketed retries.
        watch.wait_for_change(
            observed,
            deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(1)),
        );
    }
}

fn export_snapshot(state: &AppState) -> mondrian_export::preset::TimelineExportSnapshot {
    crate::app::exporting::capture_timeline_export_snapshot(
        state,
        state.active_sequence().unwrap().clone(),
        state.export_sequences_snapshot(),
        mondrian_export::preset::TimelineExportRange::WorkArea {
            start_frame: 0,
            end_frame_exclusive: 8,
        },
        false,
    )
    .unwrap()
}

#[test]
#[ignore = "requires normal Product and SourceDeliveryProbe"]
fn render_unsafe_dependency_cycle_preserves_the_registered_effect() {
    use crate::openfx_host::OpenFxContext;
    use mondrian_export::queue::export_visual_frame_validation;
    use mondrian_timeline::sequence::SequenceSettings;

    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::render_unsafe_dependency_cycle_preserves_the_registered_effect";
    let directory = tempfile::tempdir().unwrap();
    let log = std::env::var_os("MONDRIAN_OPENFX_SOURCE_DELIVERY_LOG")
        .map(PathBuf::from)
        .unwrap_or_else(|| directory.path().join("native-actions.log"));
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[
            ("MONDRIAN_OPENFX_SOURCE_DELIVERY_SERIAL_CHAIN", "range"),
            ("MONDRIAN_OPENFX_SOURCE_DELIVERY_LOG", log.to_str().unwrap()),
        ],
    ) {
        return;
    }
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SOURCE_DELIVERY_BINARY").unwrap());
    let helper = crate::app::packaged_worker::discover_openfx_worker().unwrap();
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("org.mondrian.fixture.source-delivery").unwrap();
    let kind = mondrian_effects::EffectType::External(
        crate::openfx_effect::definition_key_for_plugin(&inspection, plugin, OpenFxContext::Filter)
            .unwrap(),
    );
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.path().join("render-cycle.mdp"),
            "Render dependency cycle",
            SequenceSettings::MIN_WIDTH,
            SequenceSettings::MIN_HEIGHT,
            Rational::FPS_24,
        )
        .unwrap();
    let clip = state
        .commit_active_sequence_edit("Add source", |sequence| {
            let clock = sequence.time_base();
            let clip = Clip::new_solid_color(
                AssetId::new(),
                Color::from_hex(0x485C72),
                tt(0, clock),
                tt(4, clock),
            )?;
            let id = clip.id;
            sequence.video_tracks[0].add_clip(clip)?;
            Ok(id)
        })
        .unwrap();
    install_temporal_plugin_catalog(
        &mut state,
        &binary,
        &kind,
        &directory.path().join("preferences.json"),
        OpenFxContext::Filter,
    );
    let resolution = state.active_sequence().unwrap().settings.resolution;
    let export = |state: &AppState, frame| {
        export_visual_frame_validation(&export_snapshot(state), frame, resolution)
    };

    state.add_effect_to_clip(clip, kind.clone()).unwrap();
    let single = export(&state, 2).unwrap().working_frame;
    state.add_effect_to_clip(clip, kind.clone()).unwrap();
    let before_cycle = export(&state, 0).unwrap().working_frame;
    let key = kind.key();
    let status = || mondrian_effects::effect_extension_runtime_status(&key).unwrap();
    let before = status();
    assert!(!before.disabled);
    assert_ne!(
        single, before_cycle,
        "the two authored instances must affect the pixels"
    );

    let error = export(&state, 2).expect_err("the guarded history demand closes a cycle");
    assert!(error.to_string().contains("dependency cycle"), "{error:?}");
    assert_eq!(
        status(),
        before,
        "a host dependency cycle must preserve the definition"
    );
    let recovered = export(&state, 0).unwrap().working_frame;
    assert_eq!(
        recovered, before_cycle,
        "another frame of the same authored chain still renders"
    );
}

fn reference_source_samples(
    state: &AppState,
    varying_media: bool,
    output_frames: &[i64],
    offsets: &[i64],
) -> std::collections::BTreeMap<i64, mondrian_renderer::CpuColorFrame> {
    let ticks = output_frames
        .iter()
        .flat_map(|frame| offsets.iter().map(move |offset| frame * 4 + offset));
    let target = state.active_sequence().unwrap().settings.resolution;
    let pixels = target.width as usize * target.height as usize;
    if !varying_media {
        let base = mondrian_export::queue::export_visual_frame_validation(
            &export_snapshot(state),
            2,
            target,
        )
        .unwrap()
        .working_frame;
        assert_eq!(base.rgba_f32().data.len(), pixels);
        assert!(base.rgba_f32().data.iter().all(|p| p[0] > 0.01 && p[3] == 1.0));
        return ticks.into_iter().map(|tick| (tick, base.clone())).collect();
    }
    // This source-only reference uses a finer evaluation grid to express exact
    // quarter-frame author times. The real 24fps program is unchanged. Original
    // media metadata/Source Sample Target/decoder and color conversion still
    // decide the physical samples; the test introduces no rounding policy.
    let mut reference = state.active_sequence().unwrap().clone();
    reference.settings.frame_rate = Rational::new(96, 1);
    let snapshot = crate::app::exporting::capture_timeline_export_snapshot(
        state,
        reference,
        vec![],
        mondrian_export::preset::TimelineExportRange::WorkArea {
            start_frame: 0,
            end_frame_exclusive: 32,
        },
        false,
    )
    .unwrap();
    let sources: std::collections::BTreeMap<_, _> = ticks
        .into_iter()
        .map(|tick| {
            let frame =
                mondrian_export::queue::export_visual_frame_validation(&snapshot, tick, target)
                    .unwrap()
                    .working_frame;
            assert_eq!(frame.rgba_f32().data.len(), pixels);
            assert!(frame
                .rgba_f32()
                .data
                .iter()
                .all(|p| p[3] == 1.0 && p.iter().all(|v| v.is_finite())));
            (tick, frame)
        })
        .collect();
    // Millisecond Matroska PTS: frame 4 starts at .167, after 16/96.
    // Keep the preceding picture until that actual boundary; 17/96 crosses it.
    for (left, right) in [(6, 7), (8, 9), (14, 15), (15, 16)] {
        assert!(
            sources[&left] == sources[&right],
            "same decoded presentation interval {left}/96 and {right}/96"
        );
    }
    assert!(
        sources[&16] != sources[&17],
        "fractional request must cross the actual .167s presentation boundary"
    );
    assert!(
        sources[&6] != sources[&8],
        "varying-media control must distinguish source frames"
    );
    assert!(
        sources[&14] != sources[&17],
        "later source frames must also differ"
    );
    sources
}

fn with_preview_runtime<R>(run: impl FnOnce(&mut PreviewProductionRuntime<()>) -> R) -> R {
    let mut runtime = PreviewProductionRuntime::<()>::try_new_boxed().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut runtime)));
    runtime.shutdown_and_wait();
    result.unwrap_or_else(|error| std::panic::resume_unwind(error))
}

fn reference_retime_source_samples(
    state: &AppState,
) -> std::collections::BTreeMap<i64, mondrian_renderer::CpuColorFrame> {
    // Capture the original untrimmed, unretimed, effect-free source. Eighth
    // source-frame coordinates express 3/2 times quarter Clip-frame offsets.
    // The oracle below uses literal media coordinates, never the retimed mapper.
    let mut reference = state.active_sequence().unwrap().clone();
    let original = &reference.video_tracks[0].clips[0];
    assert_eq!(original.position, TimelineTime::ZERO);
    assert_eq!(original.clip_time_in, TimelineTime::ZERO);
    assert_eq!(original.source_origin(), TimelineTime::ZERO);
    assert_eq!(
        original.source_time_scale(),
        mondrian_core::TimeScale::new(1, 1).unwrap()
    );
    assert!(original.effects.is_empty());
    reference.settings.frame_rate = Rational::new(192, 1);
    let target = reference.settings.resolution;
    let snapshot = crate::app::exporting::capture_timeline_export_snapshot(
        state,
        reference,
        vec![],
        mondrian_export::preset::TimelineExportRange::WorkArea {
            start_frame: 0,
            end_frame_exclusive: 96,
        },
        false,
    )
    .unwrap();
    let sources: std::collections::BTreeMap<_, _> = [
        28, 32, 34, 36, 37, 40, 43, 44, 46, 48, 52, 58, 61, 64, 67, 70,
    ]
    .into_iter()
    .map(|tick| {
        let frame = mondrian_export::queue::export_visual_frame_validation(&snapshot, tick, target)
            .unwrap()
            .working_frame;
        assert_eq!(frame.rgba_f32().data.len(), 256);
        assert!(frame.rgba_f32().data.iter().all(|p| p[3] == 1.0));
        (tick, frame)
    })
    .collect();
    for (left, right) in [
        (28, 32),
        (34, 36),
        (34, 37),
        (40, 43),
        (43, 44),
        (43, 46),
        (48, 52),
        (58, 61),
        (64, 67),
        (67, 70),
    ] {
        assert_eq!(
            sources[&left], sources[&right],
            "controlled actual PTS interval"
        );
    }
    for (left, right) in [(32, 34), (34, 40), (40, 52), (46, 48), (52, 58), (58, 64)] {
        assert_ne!(
            sources[&left], sources[&right],
            "oracle distinguishes source pictures"
        );
    }
    sources
}

fn place_trimmed_time_blur_clip(state: &mut AppState, clip_id: mondrian_core::ClipId) {
    use crate::app::product_action::{
        TimelineMoveClipPayload, TimelineTrimClipsPayload, TimelineTrimPayloadEdge,
    };
    // Original media [0,12) -> trimmed [2,8), placed at Sequence frame17.
    // Clip-local author time remains [2,8), independently of source retiming.
    let time_base = state.active_sequence().unwrap().time_base();
    for (edge, frame) in [
        (TimelineTrimPayloadEdge::Out, 8),
        (TimelineTrimPayloadEdge::In, 2),
    ] {
        state
            .dispatch_action(crate::app::ui_actions::timeline_trim_clips_action(
                TimelineTrimClipsPayload {
                    clip_ids: vec![clip_id],
                    edge,
                    position: FramePosition::new(frame, time_base),
                },
            ))
            .unwrap();
    }
    let track = state.active_sequence().unwrap().video_tracks[0].id;
    state
        .dispatch_action(crate::app::ui_actions::timeline_move_clip_action(
            TimelineMoveClipPayload {
                target_track_id: track,
                clip_id,
                position: FramePosition::new(17, time_base),
            },
        ))
        .unwrap();
    let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
    assert_eq!(clip.position, TimelineTime::new(17, 24).unwrap());
    assert_eq!(clip.clip_time_in, TimelineTime::new(2, 24).unwrap());
    assert_eq!(clip.duration, TimelineTime::new(6, 24).unwrap());
    assert_eq!(clip.source_origin(), TimelineTime::new(2, 24).unwrap());
}

fn verify_time_blur_frame(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    sources: &std::collections::BTreeMap<i64, mondrian_renderer::CpuColorFrame>,
    frame: i64,
    offsets: &[i64],
) -> mondrian_effects::EffectProcessorFeedbackBatch {
    let (output, feedback) = acquire_working(runtime, state, frame);
    verify_time_blur_pixels(&output, sources, frame, offsets);
    let exported = exported_time_blur_working_frame(state, frame);
    assert!(
        output == exported,
        "real Preview/Export working-frame parity at {frame}"
    );
    assert_eq!(feedback.len(), 1);
    assert_ne!(
        feedback.iter().next().unwrap().feedback.snapshot.native_owner(),
        0
    );
    feedback
}

fn verify_time_blur_pixels(
    output: &mondrian_renderer::CpuColorFrame,
    sources: &std::collections::BTreeMap<i64, mondrian_renderer::CpuColorFrame>,
    frame: i64,
    offsets: &[i64],
) {
    let output = output.rgba_f32();
    let taps: Vec<_> = offsets
        .iter()
        .map(|offset| {
            let tick = frame * 4 + offset;
            let source = sources[&tick].rgba_f32();
            assert_eq!((output.width, output.height), (source.width, source.height));
            assert_eq!(output.data.len(), source.data.len());
            (&source.data, 2.0_f32.powf(tick as f32 / 16.0))
        })
        .collect();
    for (pixel_index, pixel) in output.data.iter().enumerate() {
        for channel in 0..3 {
            let expected = taps
                .iter()
                .map(|(source, gain)| source[pixel_index][channel] * gain)
                .sum::<f32>()
                / offsets.len() as f32;
            assert!((pixel[channel] - expected).abs() < 2e-5,
                "frame {frame} pixel {pixel_index} channel {channel}: {pixel:?}, expected={expected}");
        }
        assert_eq!(pixel[3], 1.0);
    }
}

fn exported_time_blur_working_frame(
    state: &AppState,
    frame: i64,
) -> mondrian_renderer::CpuColorFrame {
    mondrian_export::queue::export_visual_frame_validation(
        &export_snapshot(state),
        frame,
        state.active_sequence().unwrap().settings.resolution,
    )
    .unwrap()
    .working_frame
}

fn verify_time_blur_retimed_frame(
    state: &AppState,
    sources: &std::collections::BTreeMap<i64, mondrian_renderer::CpuColorFrame>,
    sequence_frame: i64,
    clip_frame: i64,
    media_ticks: [i64; 4],
    clip_offsets: [i64; 4],
    preview: &(
        mondrian_renderer::CpuColorFrame,
        mondrian_effects::EffectProcessorFeedbackBatch,
    ),
) {
    let (output, feedback) = preview;
    assert_eq!(output.rgba_f32().data.len(), 256);
    for (index, pixel) in output.rgba_f32().data.iter().enumerate() {
        for channel in 0..3 {
            let expected = media_ticks
                .iter()
                .zip(clip_offsets)
                .map(|(source, offset)| {
                    // Exposure belongs to Clip time, not Sequence placement or
                    // media time. Media samples use the independent192fps grid.
                    let exposure = (clip_frame * 4 + offset) as f32 / 16.0;
                    sources[source].rgba_f32().data[index][channel] * 2.0_f32.powf(exposure)
                })
                .sum::<f32>()
                / 4.0;
            assert!((pixel[channel] - expected).abs() < 2e-5,
                "Sequence{sequence_frame}/Clip{clip_frame}, source{media_ticks:?}, pixel{index}/{channel}: {pixel:?}, expected={expected}");
        }
        assert_eq!(pixel[3], 1.0);
    }
    assert_eq!(feedback.len(), 1);
    assert_ne!(
        feedback.iter().next().unwrap().feedback.snapshot.native_owner(),
        0
    );
    let snapshot = crate::app::exporting::capture_timeline_export_snapshot(
        state,
        state.active_sequence().unwrap().clone(),
        vec![],
        mondrian_export::preset::TimelineExportRange::WorkArea {
            start_frame: 17,
            end_frame_exclusive: 23,
        },
        false,
    )
    .unwrap();
    let exported = mondrian_export::queue::export_visual_frame_validation(
        &snapshot,
        sequence_frame,
        state.active_sequence().unwrap().settings.resolution,
    )
    .unwrap();
    assert_eq!(
        output, &exported.working_frame,
        "retimed real Preview/Export working pixels"
    );
}

fn qualify_time_blur_retime(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    sources: &std::collections::BTreeMap<i64, mondrian_renderer::CpuColorFrame>,
    clip_id: mondrian_core::ClipId,
    exact_pts_boundary: bool,
) {
    use crate::app::product_action::{ClipHoldFramePayload, ClipSetRatePayload};
    use mondrian_core::TimeScale;
    // Clip starts at Sequence17, Clip-local2, media2. Its duration is6 frames.
    // The default3/2 case reverses at terminal11; the unit-rate PTS case at8.
    let (forward, reverse, held, sequence_frames, clip_frames, offsets) = if exact_pts_boundary {
        // Shutter2 makes the request at Clip4 an additional temporal Source
        // while rendering Clip5. In reverse, media6/24 is Before(.250s), so
        // its independent pixel witness is frame5 (tick46), not frame6(tick48).
        // Forward populates the exact AtOrBefore(.250s) cache first.
        (
            [[32, 36, 40, 44], [40, 44, 48, 52]],
            [[46, 44, 40, 36], [40, 36, 32, 28]],
            [[46; 4]; 2],
            [20, 21],
            [5, 6],
            [-4, -2, 0, 2],
        )
    } else {
        (
            [[34, 37, 40, 43], [58, 61, 64, 67]],
            [[70, 67, 64, 61], [46, 43, 40, 37]],
            [[52; 4]; 2], // Reverse sample at Sequence20 is media6.5/24.
            [19, 21],
            [4, 6],
            [-2, -1, 0, 1],
        )
    };
    let author = |state: &AppState| {
        serde_json::to_value(state.active_sequence().unwrap().find_clip(clip_id).unwrap()).unwrap()
    };
    let verify = |state: &mut AppState, samples: [[i64; 4]; 2], placement: &str| {
        let before = author(state);
        for (visit, index) in [0, 1, 0].into_iter().enumerate() {
            let frame = sequence_frames[index];
            let before_preview = exact_pts_boundary.then(|| runtime.diagnostics());
            let started = Instant::now();
            let preview = acquire_working(runtime, state, frame);
            let elapsed = started.elapsed();
            let after_preview = before_preview.as_ref().map(|_| runtime.diagnostics());
            verify_time_blur_retimed_frame(
                state,
                sources,
                frame,
                clip_frames[index],
                samples[index],
                offsets,
                &preview,
            );
            // Report only the real Preview acquisition. The independent Export
            // oracle above never contributes to these counters or timings.
            if let Some((before, after)) = before_preview.zip(after_preview) {
                println!(
                    "TimeBlur preview visit {}",
                    serde_json::json!({
                        "placement": placement,
                        "visit": visit,
                        "sequence_frame": frame,
                        "wall_us": elapsed.as_micros(),
                        "native_invocation": preview.1.iter().next().unwrap().feedback.snapshot.invocation(),
                        "media_cache_hits": after.media_cache_hits - before.media_cache_hits,
                        "media_cache_misses": after.media_cache_misses - before.media_cache_misses,
                        "decoder_cache_hits": after.decode_cache_hit_frames - before.decode_cache_hit_frames,
                        "decoded_samples": after.decode_decoded_frame_count - before.decode_decoded_frame_count,
                        "decoder_seeks": after.decode_seeked_frames - before.decode_seeked_frames,
                        "viewer_cache_hits": after.viewer_frame_cache_hits - before.viewer_frame_cache_hits,
                        "disk_lookups": after.timeline_render_cache.lookup_submissions
                            - before.timeline_render_cache.lookup_submissions,
                        "disk_hits": after.timeline_render_cache.hits - before.timeline_render_cache.hits,
                        "cpu_composite_us": after.render_stage_durations.cpu_composite_us
                            - before.render_stage_durations.cpu_composite_us,
                    })
                );
            }
            assert_eq!(
                author(state),
                before,
                "processing cannot mutate authored Clip state"
            );
        }
    };
    let rates = if exact_pts_boundary {
        [(1, 1, 2, forward), (-1, 1, 8, reverse)]
    } else {
        [(3, 2, 2, forward), (-3, 2, 11, reverse)]
    };
    for (numerator, denominator, origin, samples) in rates {
        let rate = TimeScale::new(numerator, denominator).unwrap();
        // The initial unit-rate baseline already exists. Public author actions
        // correctly refuse a redundant rate command; render that baseline as-is.
        if state.active_sequence().unwrap().find_clip(clip_id).unwrap().source_time_scale() != rate
        {
            state
                .dispatch_action(crate::app::ui_actions::clip_set_rate_action(
                    ClipSetRatePayload { clip_id, rate, include_linked: false },
                ))
                .unwrap();
        }
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        assert_eq!(clip.source_time_scale(), rate);
        assert_eq!(clip.source_origin(), TimelineTime::new(origin, 24).unwrap());
        assert_eq!(clip.clip_time_in, TimelineTime::new(2, 24).unwrap());
        assert_eq!(clip.position, TimelineTime::new(17, 24).unwrap());
        assert_eq!(clip.duration, TimelineTime::new(6, 24).unwrap());
        if exact_pts_boundary && numerator < 0 {
            assert_eq!(
                clip.timeline_to_source_sample(TimelineTime::new(19, 24).unwrap()).unwrap(),
                mondrian_core::SourceSampleTarget::strict_predecessor(
                    TimelineTime::new(6, 24).unwrap()
                ),
            );
        }
        verify(
            state,
            samples,
            if numerator < 0 { "reverse" } else { "forward" },
        );
    }
    let reversed_author = author(state);
    state
        .dispatch_action(crate::app::ui_actions::clip_hold_frame_action(
            ClipHoldFramePayload {
                clip_id,
                sequence_time: FramePosition::new(
                    if exact_pts_boundary { 19 } else { 20 },
                    Rational::new(1, 24),
                ),
            },
        ))
        .unwrap();
    let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
    assert_eq!(clip.source_time_scale(), TimeScale::new(0, 1).unwrap());
    assert_eq!(
        clip.source_origin(),
        if exact_pts_boundary {
            TimelineTime::new(6, 24).unwrap()
        } else {
            TimelineTime::new(13, 48).unwrap()
        }
    );
    if exact_pts_boundary {
        assert_eq!(
            clip.timeline_to_source_sample(TimelineTime::new(20, 24).unwrap()).unwrap(),
            mondrian_core::SourceSampleTarget::strict_predecessor(
                TimelineTime::new(6, 24).unwrap()
            ),
        );
    }
    let held_author = author(state);
    verify(state, held, "held");
    assert!(state.undo_timeline().unwrap());
    assert_eq!(author(state), reversed_author);
    verify(state, reverse, "undo_reverse");
    assert!(state.redo_timeline().unwrap());
    assert_eq!(author(state), held_author);
    verify(state, held, "redo_held");
}

fn take_temporal_source_wait(
    runtime: &PreviewProductionRuntime<()>,
) -> Box<crate::app::preview_processor_sources::PreviewProcessorSourceRequest> {
    let deadline = Instant::now() + Duration::from_secs(10);
    // Drain only the original CPU task transport. Do not serve the Source
    // request: the caller controls completion or retirement of this actual wait.
    loop {
        if let Some(result) = runtime.cpu_fallback_task.as_ref().unwrap().try_poll() {
            match result {
                PreviewCpuFallbackResult::SourceRequest(request) => {
                    assert!(request.is_active());
                    return request;
                }
                PreviewCpuFallbackResult::Failed(failed) => {
                    panic!("before actual wait: {}", failed.reason)
                }
                PreviewCpuFallbackResult::Ready(_) => {
                    panic!("temporal invocation completed without its required Source wait")
                }
                _ => {}
            }
        }
        assert!(
            Instant::now() < deadline,
            "native temporal effect never reached Source wait"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn await_temporal_source_wait(runtime: &PreviewProductionRuntime<()>) {
    runtime.observe_processor_source_request(*take_temporal_source_wait(runtime));
    assert_eq!(runtime.pending_processor_sources.borrow().len(), 1);
}

fn current_replaces_ticketless_time_blur_source_wait(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
) {
    use crate::app::preview_cpu_fallback_task::PreviewCpuOutputTarget;

    let next = resolve_evaluation(runtime, state, 3, None);
    let current = resolve_evaluation(runtime, state, 2, None);
    let plan = |evaluation: &ResolvedFrameEvaluation| {
        ResolvedPlanView::from_evaluation(
            evaluation,
            evaluation.output_key.clone(),
            evaluation.output_key.clone(),
            false,
        )
    };
    state.play().unwrap();
    runtime.synchronize_transport_intent(state.preview_transport_intent());
    let now = Instant::now();
    let next_request = state.preview_successor_execution_request(now).unwrap();
    let next_snapshot = PreviewExecutionSnapshot::new(
        None,
        next_request.snapshot().transport().with_priming_work_deadline(None),
        next_request.snapshot().viewer_display(),
    );
    assert_eq!(next_snapshot.transport().current_frame(), next.key.frame);
    assert!(next_snapshot.transport().demand().is_none());
    let target = PreviewCpuOutputTarget::WorkingGpu;
    assert!(matches!(
        runtime.schedule_cpu_fallback(
            &next_snapshot,
            &plan(&next),
            next.key.width,
            next.key.height,
            true,
            target,
        ),
        PreviewGpuFrameState::Loading
    ));
    // Hold the reply endpoint open without servicing it. Dropping the request
    // or processing a stale-source reply would mask missing attempt cancellation.
    let waiting = take_temporal_source_wait(runtime);
    let (attempt, cancellation) = {
        let pending = runtime.cpu_fallback_in_flight.borrow();
        let pending = pending.as_ref().unwrap();
        assert!(pending.attempt.speculative);
        (pending.attempt.clone(), pending.cancellation.clone())
    };
    let generation = runtime.execution.borrow().generation_cancellation();
    let snapshot = state.preview_execution_snapshot(now);
    assert_eq!(snapshot.transport().epoch(), attempt.epoch);
    assert_eq!(snapshot.transport().current_frame(), current.key.frame);
    assert!(snapshot.transport().demand().is_some());
    assert!(matches!(
        runtime.schedule_cpu_fallback(
            &snapshot,
            &plan(&current),
            current.key.width,
            current.key.height,
            false,
            target,
        ),
        PreviewGpuFrameState::Loading
    ));
    assert!(
        cancellation.is_canceled(),
        "the displaced worker must receive cancellation"
    );
    assert!(!generation.is_canceled());
    {
        let pending = runtime.cpu_fallback_in_flight.borrow();
        let pending = pending.as_ref().unwrap();
        assert_eq!(pending.attempt.generation, attempt.generation);
        assert_eq!(pending.attempt.epoch, attempt.epoch);
        assert!(!pending.attempt.speculative);
        assert!(!pending.cancellation.is_canceled());
    }
    let (_, feedback, _) = await_working_with_preparation_feedback(runtime, &snapshot);
    assert_eq!(feedback.len(), 1);
    assert!(
        !waiting.is_active(),
        "the abandoned Source wait must exit without a reply"
    );
    state.pause().unwrap();
}

fn cancel_temporal_source_wait(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    kind: &mondrian_effects::EffectType,
    frame: i64,
    destination: i64,
    recover: impl FnOnce(&mut AppState),
) {
    cancel_working_invocation(
        runtime,
        state,
        kind,
        frame,
        destination,
        |runtime, _| await_temporal_source_wait(runtime),
        recover,
    );
}

#[allow(clippy::too_many_arguments)]
fn cancel_working_invocation(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    kind: &mondrian_effects::EffectType,
    frame: i64,
    destination: i64,
    wait: impl FnOnce(&PreviewProductionRuntime<()>, &AppState),
    recover: impl FnOnce(&mut AppState),
) {
    let evaluation = schedule_working(runtime, state, frame, None);
    let old_epoch = state.preview_transport_intent().epoch();
    let old_cancel = runtime.execution.borrow().generation_cancellation();
    let attempt = runtime.cpu_fallback_in_flight.borrow().as_ref().unwrap().attempt.clone();
    wait(runtime, state);
    assert!(!old_cancel.is_canceled());
    state.seek(destination).unwrap();
    assert_ne!(state.preview_transport_intent().epoch(), old_epoch);
    runtime.synchronize_transport_intent(state.preview_transport_intent());
    assert!(
        old_cancel.is_canceled(),
        "public seek must retire original generation authority"
    );
    assert!(runtime.pending_processor_sources.borrow().is_empty());
    assert!(runtime.cpu_fallback_in_flight.borrow().is_none());
    let clear = runtime
        .poll_playback_work(None, state.preview_transport_intent())
        .processor_feedback
        .expect("seek must deliver the current empty feedback view");
    assert!(
        clear.feedback.is_empty(),
        "old native facts cannot survive retirement"
    );
    assert_eq!(clear.scope.key, None);
    assert_eq!(clear.scope.epoch, state.preview_transport_intent().epoch());
    assert_eq!(
        clear.scope.generation,
        runtime.execution.borrow().generation()
    );
    assert!(runtime
        .frame_store
        .borrow_mut()
        .viewer_working_frame(&attempt.output_key)
        .is_none());
    drop(evaluation);
    recover(state);
    assert!(runtime.pending_processor_sources.borrow().is_empty());
    assert!(runtime.cpu_fallback_failure.borrow().is_none());
    assert!(
        runtime
            .frame_store
            .borrow_mut()
            .viewer_working_frame(&attempt.output_key)
            .is_none(),
        "canceled native work must never publish its old output"
    );
    assert!(
        !mondrian_effects::effect_extension_runtime_status(&kind.key()).unwrap().disabled,
        "scheduler cancellation is not a plugin fault"
    );
}

fn install_temporal_plugin_catalog(
    state: &mut AppState,
    binary: &std::path::Path,
    kind: &mondrian_effects::EffectType,
    preferences_path: &std::path::Path,
    context: crate::openfx_host::OpenFxContext,
) {
    use crate::app::openfx_catalog::OpenFxBundleSelection;
    use crate::app_ui::preferences_store::{persist_app_ui_preferences_to, AppUiPreferences};
    let bundle = binary.parent().unwrap().parent().unwrap().parent().unwrap().to_path_buf();
    assert!(bundle.file_name().unwrap().to_string_lossy().ends_with(".ofx.bundle"));
    let selection = OpenFxBundleSelection { path: bundle.clone(), context };
    let generation = state.project_author_generation();
    state
        .dispatch_action(
            ProductAction::VisualEffect(VisualEffectProductAction::InstallOpenFxBundle(
                VisualEffectInstallOpenFxBundlePayload { path: bundle, context: selection.context },
            ))
            .into_external_action(),
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    let completed = loop {
        let changed = state.poll_openfx_catalog();
        let completed = state.take_completed_openfx_installs();
        if !completed.is_empty() {
            break completed;
        }
        assert!(
            !(changed && state.status_hint.as_ref().is_some_and(|(_, failed)| *failed)),
            "catalog installation failed: {:?}",
            state.status_hint
        );
        assert!(
            Instant::now() < deadline,
            "catalog installation did not settle"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(completed, vec![selection.clone()]);
    assert_eq!(state.project_author_generation(), generation);
    assert!(
        mondrian_effects::effect_library_types().contains(kind),
        "catalog must publish the selected temporal effect"
    );
    let mut preferences = AppUiPreferences::default();
    preferences.record_openfx_bundle(selection);
    persist_app_ui_preferences_to(preferences_path, &preferences).unwrap();
}

fn qualify_temporal_playback(
    state: &mut AppState,
    kind: &mondrian_effects::EffectType,
    last_frame: i64,
) {
    run_temporal_playback(state, kind, last_frame, None);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaybackMeasurement {
    Adaptive,
    FullResolution,
    HalfViewer,
    QuarterRaster,
    FixedResourceScale,
}

impl PlaybackMeasurement {
    fn viewer_divisor(self, resource: mondrian_playback::PreviewResolutionScale) -> u32 {
        use mondrian_playback::PreviewResolutionScale::{Half, Quarter};
        match self {
            Self::HalfViewer => Half.dimension_divisor(),
            // Match the output extent only. Media representation follows
            // runtime quality, independently of the authored Viewer scale.
            Self::QuarterRaster => Quarter.dimension_divisor() / resource.dimension_divisor(),
            Self::Adaptive | Self::FullResolution | Self::FixedResourceScale => 1,
        }
    }

    fn viewer_scale(self, resource: mondrian_playback::PreviewResolutionScale) -> f32 {
        1.0 / self.viewer_divisor(resource) as f32
    }
}

/// Wall time between distinct current pictures, including the initial and
/// trailing holds. Re-presenting a retained picture cannot end a hold.
struct PictureHolds {
    frame: i64,
    since: Instant,
    initial: Option<Duration>,
    longest_between: Duration,
}

impl PictureHolds {
    fn new(frame: i64, since: Instant) -> Self {
        Self {
            frame,
            since,
            initial: None,
            longest_between: Duration::ZERO,
        }
    }

    fn present(&mut self, frame: i64, now: Instant) {
        if frame != self.frame {
            let hold = now.duration_since(self.since);
            if self.initial.is_none() {
                self.initial = Some(hold);
            } else {
                self.longest_between = self.longest_between.max(hold);
            }
            self.frame = frame;
            self.since = now;
        }
    }

    fn through(&self, now: Instant) -> [Duration; 3] {
        let current = now.duration_since(self.since);
        match self.initial {
            Some(initial) => [initial, self.longest_between, current],
            // Without a replacement the initial picture spans the entire window.
            None => [current, Duration::ZERO, Duration::ZERO],
        }
    }
}

#[test]
fn playback_holds_include_both_edges_and_ignore_repeated_pictures() {
    let start = Instant::now();
    let tick = Duration::from_millis(1);
    let mut holds = PictureHolds::new(0, start);
    holds.present(0, start + tick);
    assert_eq!(
        holds.through(start + tick),
        [tick, Duration::ZERO, Duration::ZERO]
    );
    holds.present(3, start + tick * 3);
    holds.present(4, start + tick * 4);
    assert_eq!(holds.through(start + tick * 5), [tick * 3, tick, tick]);
    holds.present(4, start + tick * 6);
    assert_eq!(holds.through(start + tick * 9), [tick * 3, tick, tick * 5]);
    holds.present(7, start + tick * 9);
    holds.present(8, start + tick * 10);
    assert_eq!(holds.through(start + tick * 11), [tick * 3, tick * 5, tick]);
}

fn run_temporal_playback(
    state: &mut AppState,
    kind: &mondrian_effects::EffectType,
    last_frame: i64,
    measurement: Option<(&str, PlaybackMeasurement)>,
) {
    use crate::app::headless_preview_presentation::HeadlessPreviewRuntime;
    use crate::app::headless_realtime_playback::{
        HeadlessGpuExecutionDisposition, HeadlessGpuExecutionObserver,
        HeadlessRealtimeIntervalOutcome, HeadlessRealtimePlaybackSession,
    };
    use crate::app::headless_viewer_gpu::HeadlessViewerGpuExecution;
    use mondrian_playback::FrameDemandIdentity;

    // Attribute work when its result is observed. Preroll uses separate
    // counters, and a decode may already be running at a phase boundary.
    // Only read scalar counters in the timed window. Serialize after playback.
    #[derive(Default)]
    struct DecodeWork {
        pictures: u64,
        seeks: u64,
        open_us: u64,
        packets_us: u64,
        preroll_results: u64,
        preroll_us: u64,
    }
    impl DecodeWork {
        fn read(preview: &HeadlessPreviewRuntime) -> Self {
            let metrics = &preview.metrics;
            let stages = metrics.decode_stage_durations.get();
            Self {
                pictures: metrics.decode_decoded_frame_count.get(),
                seeks: metrics.decode_seeked_frames.get(),
                open_us: stages.session_open_us,
                packets_us: stages.packet_decode_us,
                preroll_results: metrics.decode_startup_preroll_frames.get(),
                preroll_us: metrics.decode_startup_preroll_total_duration_us.get(),
            }
        }

        fn since(&self, before: &Self) -> serde_json::Value {
            serde_json::json!({
                "non_preroll_pictures": self.pictures - before.pictures,
                "non_preroll_seeks": self.seeks - before.seeks,
                "non_preroll_open_us": self.open_us - before.open_us,
                "non_preroll_packets_us": self.packets_us - before.packets_us,
                "preroll_results": self.preroll_results - before.preroll_results,
                "preroll_us": self.preroll_us - before.preroll_us,
            })
        }
    }

    struct EndWindow {
        tick: Instant,
        settled: Instant,
        decode: DecodeWork,
        still_results: u64,
        still_opens: u64,
        still_seeks: u64,
        still_pictures: u64,
        still_stages: mondrian_media::PreviewDecodeStageDurations,
        decode_us: u64,
        queued_us: u64,
        renders: u64,
        prepare_us: u64,
        composite_us: u64,
        last_decode_seen: Option<Instant>,
        seen_results: u64,
        attempt: Option<Instant>,
        attempts: u64,
    }

    #[derive(Default)]
    struct TimedRaster {
        pixels: [u32; 2],
        current: usize,
        successor: usize,
    }

    // Only bounded scalar observations occur inside the actual realtime driver.
    #[derive(Default)]
    struct Presentations {
        epoch: Option<mondrian_playback::PlaybackEpoch>,
        first: Option<i64>,
        last: Option<(FrameDemandIdentity, Instant)>,
        clock_end: Option<EndWindow>,
        count: usize,
        distinct_frames: usize,
        holds: Option<PictureHolds>,
        wrong_epoch: bool,
        regressed: bool,
        successor_polls: usize,
        successor_ready_polls: usize,
        gpu_current_completions: usize,
        gpu_successor_completions: usize,
        gpu_released_completions: usize,
        gpu_terminal_rejections: usize,
        retained_output_presentations: usize,
        // Full, Half and Quarter in order of first observed completion.
        timed_rasters: [TimedRaster; 3],
    }
    impl HeadlessGpuExecutionObserver for Presentations {
        fn gpu_demand_presented(&mut self, demand: FrameDemandIdentity) {
            let presented = Instant::now();
            self.wrong_epoch |= self.epoch != Some(demand.epoch);
            self.first.get_or_insert(demand.target_frame);
            let previous = self.last.map(|(last, _)| last.target_frame);
            self.regressed |= previous.is_some_and(|last| last > demand.target_frame);
            if previous != Some(demand.target_frame) {
                self.distinct_frames += 1;
                if let Some(holds) = &mut self.holds {
                    holds.present(demand.target_frame, presented);
                }
            }
            self.last = Some((demand, presented));
            self.count += 1;
        }
        fn execution_completed(
            &mut self,
            execution: HeadlessViewerGpuExecution,
            disposition: HeadlessGpuExecutionDisposition,
            _: Option<FrameDemandIdentity>,
        ) {
            // Count actual timed Viewer rasters, excluding the terminal still.
            // A prepared successor need not be presented, so keep this separate
            // from the count of distinct accepted coordinates.
            if self.holds.is_some()
                && self.clock_end.is_none()
                && matches!(
                    disposition,
                    HeadlessGpuExecutionDisposition::PublishedCurrent
                        | HeadlessGpuExecutionDisposition::PreparedSuccessor
                )
            {
                let size = [execution.output_width, execution.output_height];
                let raster = self
                    .timed_rasters
                    .iter_mut()
                    .find(|entry| entry.pixels == size || entry.pixels == [0, 0])
                    .expect("unexpected fourth runtime raster");
                raster.pixels = size;
                if matches!(
                    disposition,
                    HeadlessGpuExecutionDisposition::PublishedCurrent
                ) {
                    raster.current += 1;
                } else {
                    raster.successor += 1;
                }
            }
            match disposition {
                HeadlessGpuExecutionDisposition::PublishedCurrent => {
                    self.gpu_current_completions += 1;
                }
                HeadlessGpuExecutionDisposition::PreparedSuccessor => {
                    self.gpu_successor_completions += 1;
                }
                HeadlessGpuExecutionDisposition::Released => self.gpu_released_completions += 1,
                HeadlessGpuExecutionDisposition::TerminalRejected(_) => {
                    self.gpu_terminal_rejections += 1;
                }
            }
        }
        fn current_output_presented(&mut self, _: Option<FrameDemandIdentity>) {
            self.retained_output_presentations += 1;
        }
        fn successor_preparation(&mut self, ready: bool) {
            self.successor_polls += 1;
            self.successor_ready_polls += usize::from(ready);
        }
        fn video_clock_ended(
            &mut self,
            tick: Instant,
            settled: Instant,
            preview: &HeadlessPreviewRuntime,
        ) {
            let metrics = &preview.metrics;
            let still_results = metrics.decode_random_access_still_frames.get();
            let still = metrics.decode_access_mode_profiles.get().random_access_still;
            let render = metrics.render_stage_durations.get();
            self.clock_end.get_or_insert(EndWindow {
                tick,
                settled,
                decode: DecodeWork::read(preview),
                still_results,
                still_opens: still.session_opened_frames,
                still_seeks: still.seeked_frames,
                still_pictures: still.decoded_frame_count,
                still_stages: still.stage_durations,
                decode_us: metrics.decode_total_duration_us.get(),
                queued_us: metrics.decode_queue_wait_total_us.get(),
                renders: metrics.render_timed_frames.get(),
                prepare_us: render.working_prepare_us,
                composite_us: render.cpu_composite_us,
                last_decode_seen: None,
                seen_results: still_results,
                attempt: None,
                attempts: 0,
            });
        }
        fn gpu_candidate_started(&mut self, preview: &HeadlessPreviewRuntime) {
            if let Some(window) = &mut self.clock_end
                && !self.last.is_some_and(|(_, at)| at >= window.settled)
            {
                let now = Instant::now();
                let results = preview.metrics.decode_random_access_still_frames.get();
                if results != window.seen_results {
                    window.seen_results = results;
                    window.last_decode_seen = Some(now);
                }
                window.attempt = Some(now);
                window.attempts += 1;
            }
        }
    }

    let mut session = HeadlessRealtimePlaybackSession::new().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if let Some((_, quality)) = measurement {
            // Bind this session's GPU before selecting the authored scale. A
            // fresh project may not have observed the device's floor yet.
            let (preview, gpu) = session.bound_resources().unwrap();
            crate::app::headless_preview_presentation::apply_headless_gpu_resource_facts(
                preview, state, gpu,
            )
            .unwrap();
            let resource = state.execution_resource_decision().preview.minimum_runtime_scale;
            let sequence = state.active_sequence().unwrap();
            let scale = quality.viewer_scale(resource);
            if sequence.settings.preview.resolution_scale != scale {
                let mut settings = sequence.settings.clone();
                settings.preview.resolution_scale = scale;
                state
                    .update_sequence_identity_and_settings(
                        sequence.id,
                        sequence.name.clone(),
                        settings,
                    )
                    .unwrap();
            }
        }
        let authored = serde_json::to_value(state.active_sequence().unwrap()).unwrap();
        // Stopped Play intentionally starts at zero. Establish the ordinary
        // paused coordinate before starting the first timed Playback Session.
        state.play().unwrap();
        state.pause().unwrap();
        state.seek(2).unwrap();
        let mut observer = Presentations::default();
        let stopped_picture_started = Instant::now();
        session
            .prepare_stopped_picture(
                state,
                &mut observer,
                Instant::now() + Duration::from_secs(10),
            )
            .unwrap_or_else(|error| {
                panic!(
                    "{error:#}; actual Viewer refusal: {:?}",
                    session.preview().unwrap().last_unavailability()
                )
            });
        let stopped_picture_elapsed = stopped_picture_started.elapsed();
        let stopped_decode = DecodeWork::read(session.preview().unwrap());
        let playback_started = Instant::now();
        state.play().unwrap();
        let first_epoch = state.playback_epoch();
        observer = Presentations { epoch: Some(first_epoch), ..Default::default() };
        let deadline = Instant::now() + Duration::from_secs(10);
        session.begin_realtime(state, Some(deadline)).unwrap();
        let initial = session
            .complete_current_video_opportunity(state, &mut observer, Duration::from_secs(10))
            .unwrap();
        let initial_playback_picture_elapsed = playback_started.elapsed();
        if let Some((label, quality)) = measurement {
            // The setup surface is closed once the realtime driver owns the
            // session. Take its read-only snapshot before starting the clock.
            let first_decode = {
                let first = session.realtime_preview_diagnostics().unwrap();
                DecodeWork {
                    pictures: first.decode_decoded_frame_count,
                    seeks: first.decode_seeked_frames,
                    open_us: first.decode_stage_durations.session_open_us,
                    packets_us: first.decode_stage_durations.packet_decode_us,
                    preroll_results: first.decode_startup_preroll_frames,
                    preroll_us: first.decode_startup_preroll_total_duration_us,
                }
            };
            assert!(
                initial.current_gpu_ready,
                "initial playback picture must be ready"
            );
            let first_frame = state.current_frame();
            let initial_quality = state.playback_engine.snapshot().quality_revision;
            let resource_scale = state.execution_resource_decision().preview.minimum_runtime_scale;
            let fixed_scale = match quality {
                PlaybackMeasurement::Adaptive => None,
                PlaybackMeasurement::FullResolution | PlaybackMeasurement::HalfViewer => {
                    Some(mondrian_playback::PreviewResolutionScale::Full)
                }
                PlaybackMeasurement::QuarterRaster | PlaybackMeasurement::FixedResourceScale => {
                    Some(resource_scale)
                }
            };
            session.begin_realtime_timing_window().unwrap();
            let started = Instant::now();
            observer = Presentations {
                epoch: Some(first_epoch),
                holds: Some(PictureHolds::new(first_frame, started)),
                ..Default::default()
            };
            let deadline = started + Duration::from_secs(15);
            let mut unavailable = 0;
            let mut reduced_policy = 0;
            let mut quality_changed = false;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(
                    !remaining.is_zero(),
                    "HD Playback did not reach natural end"
                );
                let scale = state.playback_preview_resolution_scale();
                let reduced = scale != mondrian_playback::PreviewResolutionScale::Full;
                let playback = state.playback_engine.snapshot();
                quality_changed |= playback.quality_revision != initial_quality;
                if let Some(expected) = fixed_scale {
                    assert_eq!(scale, expected, "{}", {
                        let decision = state.execution_resource_decision();
                        format!(
                            "fixed scale unavailable at frame {}: playback {:?}, \
                             quality revision {initial_quality} -> {}, resource limit {resource_scale:?} -> {:?}, \
                             pressure {:?} ({:?})",
                            state.current_frame(), playback.preview_scale, playback.quality_revision,
                            decision.preview.minimum_runtime_scale, decision.pressure, decision.pressure_source,
                        )
                    });
                }
                match session.run_video_interval(state, &mut observer, remaining).unwrap() {
                    HeadlessRealtimeIntervalOutcome::Advanced { epoch, sample, .. } => {
                        assert_eq!(epoch, first_epoch);
                        unavailable += usize::from(sample.unavailable);
                        reduced_policy += usize::from(reduced);
                    }
                    HeadlessRealtimeIntervalOutcome::NaturalEnd { terminal_frame } => {
                        assert_eq!(terminal_frame, last_frame);
                        break;
                    }
                }
            }
            let ended = Instant::now();
            let elapsed = ended.duration_since(started);
            let settings = &state.active_sequence().unwrap().settings;
            let logical = settings.resolution;
            assert_eq!(
                settings.preview.resolution_scale,
                quality.viewer_scale(resource_scale)
            );
            let rasters = observer
                .timed_rasters
                .iter()
                .take_while(|raster| raster.current + raster.successor > 0);
            let smallest = rasters.clone().map(|r| r.pixels).min().expect("timed GPU output");
            let largest = rasters.clone().map(|r| r.pixels).max().unwrap();
            // This HD fixture has distinct extents at each runtime scale.
            // Derive the corresponding media request policy after timing, not
            // from the current clock tick, which can outlive a submission.
            let timed_rasters: Vec<_> = rasters
                .map(|raster| {
                    use mondrian_playback::PreviewResolutionScale::{Full, Half, Quarter};
                    let runtime = [Full, Half, Quarter]
                        .into_iter()
                        .find(|&scale| {
                            let extent = preview_execution_resolution(
                                logical,
                                settings.preview.resolution_scale,
                                scale,
                            );
                            [extent.width, extent.height] == raster.pixels
                        })
                        .expect("unexpected timed Viewer extent");
                    serde_json::json!({
                        "pixels": raster.pixels,
                        "runtime_scale": format!("{runtime:?}"),
                        "current": raster.current,
                        "successor": raster.successor,
                    })
                })
                .collect();
            if let Some(scale) = fixed_scale {
                let divisor = if quality == PlaybackMeasurement::QuarterRaster {
                    mondrian_playback::PreviewResolutionScale::Quarter.dimension_divisor()
                } else {
                    scale.dimension_divisor() * quality.viewer_divisor(resource_scale)
                };
                let expected = [
                    logical.width.div_ceil(divisor),
                    logical.height.div_ceil(divisor),
                ];
                assert_eq!(
                    (smallest, largest),
                    (expected, expected),
                    "fixed Viewer raster"
                );
            }
            let holds = observer.holds.as_ref().unwrap();
            let [initial_hold, between_hold, trailing_hold] = holds.through(ended);
            let window = observer.clock_end.as_ref().expect("natural end clock tick");
            let settled = window.settled;
            let terminal = state.playback_engine.frame_demand().expect("final still");
            assert_eq!(
                terminal.kind,
                mondrian_playback::FrameDemandKind::PersistentStill
            );
            assert_eq!(terminal.target.frame, last_frame);
            let (last, presented) = observer.last.expect("final presentation");
            assert_eq!(last, terminal.identity(), "present the exact final still");
            assert!(
                presented >= settled,
                "still delivered before its clock tick"
            );
            assert!(state.playback_engine.pending_frame_demand().is_none());
            let longest_hold = initial_hold.max(between_hold).max(trailing_hold);
            let timing = session.realtime_timing().expect("active measured Playback");
            // These lifetime diagnostics include the stopped and first-play
            // pictures. Collect them after the timed window has closed.
            let preview_lifetime = session.realtime_preview_diagnostics().unwrap();
            let attempt = window.attempt.expect("final still candidate");
            assert!(settled <= attempt && attempt <= presented);
            let render = preview_lifetime.render_stage_durations;
            // Lifetime counts also include the initial stopped picture. Isolate
            // still work reported after clock end from any late Playback result.
            let still = &preview_lifetime.decode_access_mode_profiles.random_access_still;
            let stages = still.stage_durations;
            let terminal_work = serde_json::json!({
                "attempts": window.attempts,
                "accepted_attempt_us": presented.duration_since(attempt).as_micros() as u64,
                "last_still_result_seen_us": window.last_decode_seen.map(|at| at.duration_since(settled).as_micros() as u64),
                "still_results": preview_lifetime.decode_random_access_still_frames - window.still_results,
                "still_opens": still.session_opened_frames - window.still_opens,
                "still_seeks": still.seeked_frames - window.still_seeks,
                "still_pictures": still.decoded_frame_count - window.still_pictures,
                "still_open_us": stages.session_open_us - window.still_stages.session_open_us,
                "still_seek_us": stages.seek_us - window.still_stages.seek_us,
                "still_packets_us": stages.packet_decode_us - window.still_stages.packet_decode_us,
                "still_scale_us": stages.swscale_us - window.still_stages.swscale_us,
                "still_copy_us": stages.rgba_copy_us - window.still_stages.rgba_copy_us,
                "decode_us": preview_lifetime.decode_total_duration_us - window.decode_us,
                "decode_queue_us": preview_lifetime.decode_queue_wait_total_us - window.queued_us,
                "renders": preview_lifetime.render_timed_frames - window.renders,
                "prepare_us": render.working_prepare_us - window.prepare_us,
                "composite_us": render.cpu_composite_us - window.composite_us,
            });
            let decode = |profile: &crate::app::preview_runtime::PreviewDecodeAccessModeProfile| {
                serde_json::json!({
                    "results": profile.frames,
                    "decoded_frames": profile.decoded_frame_count,
                    "seeks": profile.seeked_frames,
                    "session_opens": profile.session_opened_frames,
                    "session_replacements": profile.session_replaced_frames,
                    "playback_ring_hits": profile.playback_session_ring_hit_frames,
                    "decoder_cache_hits": profile.cache_hit_frames,
                    "canceled": profile.canceled_jobs,
                })
            };
            session.finish_realtime().unwrap();
            assert_eq!(
                state.playback_engine.snapshot().state,
                mondrian_playback::TransportState::Ended
            );
            assert_eq!(state.current_frame(), last_frame);
            assert_eq!(
                serde_json::to_value(state.active_sequence().unwrap()).unwrap(),
                authored
            );
            assert!(
                !mondrian_effects::effect_extension_runtime_status(&kind.key()).unwrap().disabled
            );
            println!(
                "TimeBlur playback {label} {}",
                serde_json::json!({
                    "quality": format!("{quality:?}"),
                    "sequence_pixels": [logical.width, logical.height],
                    "viewer_scale": settings.preview.resolution_scale,
                    "timed_gpu_rasters": timed_rasters,
                    "timed_gpu_pixels_min": smallest,
                    "timed_gpu_pixels_max": largest,
                    "initial_resource_scale": format!("{resource_scale:?}"),
                    "quality_changed": quality_changed,
                    "first_frame": first_frame,
                    "last_frame": last_frame,
                    "stopped_picture_ready_us": stopped_picture_elapsed.as_micros() as u64,
                    "play_to_first_current_picture_us": initial_playback_picture_elapsed.as_micros() as u64,
                    "decode_before_clock_end": {
                        "stopped": stopped_decode.since(&DecodeWork::default()),
                        "play_to_first": first_decode.since(&stopped_decode),
                        "timed": window.decode.since(&first_decode),
                    },
                    "distinct_presented": observer.distinct_frames,
                    "longest_picture_hold_us": longest_hold.as_micros() as u64,
                    "initial_picture_hold_us": initial_hold.as_micros() as u64,
                    "longest_between_pictures_us": between_hold.as_micros() as u64,
                    "trailing_picture_hold_us": trailing_hold.as_micros() as u64,
                    "terminal_clock_tick_us": settled.duration_since(window.tick).as_micros() as u64,
                    "terminal_work": terminal_work,
                    "terminal_still_wait_us": presented.duration_since(settled).as_micros() as u64,
                    "unavailable_intervals": unavailable,
                    "reduced_policy_intervals": reduced_policy,
                    "elapsed_us": elapsed.as_micros() as u64,
                    "presentation": {
                        "accepted_demands": observer.count,
                        "successor_polls": observer.successor_polls,
                        "successor_ready_polls": observer.successor_ready_polls,
                        "gpu_current_completions": observer.gpu_current_completions,
                        "gpu_successor_completions": observer.gpu_successor_completions,
                        "gpu_released_completions": observer.gpu_released_completions,
                        "gpu_terminal_rejections": observer.gpu_terminal_rejections,
                        "retained_output_presentations": observer.retained_output_presentations,
                    },
                    "preview_lifetime": {
                        "unavailability": preview_lifetime.unavailability,
                        "current_stalled_expirations": preview_lifetime.playback_current_stalled_expirations,
                        "decode_budget_exhausted_failures": preview_lifetime.decode_budget_exhausted_failures,
                        "decode_queue_wait_max_us": preview_lifetime.decode_queue_wait_max_us,
                        "decode_by_access": {
                            "playback_cursor": decode(&preview_lifetime.decode_access_mode_profiles.playback_cursor),
                            "scrub_cursor": decode(&preview_lifetime.decode_access_mode_profiles.scrub_cursor),
                            "random_access_still": decode(&preview_lifetime.decode_access_mode_profiles.random_access_still),
                        },
                        "render_timed_frames": preview_lifetime.render_timed_frames,
                        "render_max_duration_us": preview_lifetime.render_max_duration_us,
                    },
                    "coordinator": timing,
                })
            );
            assert!(
                observer.distinct_frames >= 2 && !observer.wrong_epoch && !observer.regressed,
                "HD Playback must present successive current-epoch pictures: distinct={}, wrong_epoch={}, regressed={}, longest_hold={longest_hold:?}",
                observer.distinct_frames, observer.wrong_epoch, observer.regressed,
            );
            if fixed_scale.is_some() {
                assert!(
                    !quality_changed,
                    "quality changed during fixed-scale playback"
                );
            }
            return;
        }
        while state.current_frame() < 4 {
            assert!(
                Instant::now() < deadline,
                "actual Playback clock did not advance"
            );
            assert!(matches!(
                session
                    .run_video_interval(state, &mut observer, Duration::from_secs(10))
                    .unwrap(),
                HeadlessRealtimeIntervalOutcome::Advanced { .. }
            ));
        }
        assert!(!state.is_playback_priming());
        assert!(
            observer.count >= 2 && observer.last.is_some_and(|(last, _)| last.target_frame > 2)
        );
        assert!(!observer.wrong_epoch);
        state.pause().unwrap();
        session.finish_realtime().unwrap();
        let paused = state.current_frame();
        session
            .prepare_stopped_picture(
                state,
                &mut Presentations::default(),
                Instant::now() + Duration::from_secs(10),
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(50));
        state.advance_playback_clock_at(Instant::now());
        assert_eq!(
            state.current_frame(),
            paused,
            "paused clock holds the actual picture"
        );

        state.play().unwrap();
        let resumed_epoch = state.playback_epoch();
        assert_ne!(resumed_epoch, first_epoch);
        observer = Presentations { epoch: Some(resumed_epoch), ..Default::default() };
        let deadline = Instant::now() + Duration::from_secs(10);
        session.begin_realtime(state, Some(deadline)).unwrap();
        session
            .complete_current_video_opportunity(state, &mut observer, Duration::from_secs(10))
            .unwrap();
        loop {
            assert!(
                Instant::now() < deadline,
                "resumed Playback did not reach natural end"
            );
            if let HeadlessRealtimeIntervalOutcome::NaturalEnd { terminal_frame } = session
                .run_video_interval(state, &mut observer, Duration::from_secs(10))
                .unwrap()
            {
                assert_eq!(terminal_frame, last_frame);
                break;
            }
        }
        session.finish_realtime().unwrap();
        assert!(
            observer.count >= 2
                && observer.last.is_some_and(|(last, _)| last.target_frame > paused)
        );
        assert!(
            !observer.wrong_epoch,
            "old epoch cannot complete a resumed demand"
        );
        assert_eq!(
            state.playback_engine.snapshot().state,
            mondrian_playback::TransportState::Ended
        );
        assert_eq!(state.current_frame(), last_frame);
        session
            .prepare_stopped_picture(
                state,
                &mut Presentations::default(),
                Instant::now() + Duration::from_secs(10),
            )
            .unwrap();
        assert_eq!(
            serde_json::to_value(state.active_sequence().unwrap()).unwrap(),
            authored
        );
        assert!(!mondrian_effects::effect_extension_runtime_status(&kind.key()).unwrap().disabled);
    }));
    let owners = session.into_shutdown_owners();
    let last_refusal = owners.preview().last_unavailability();
    let terminal_context = (
        state.playback_engine.snapshot(),
        state.pending_playback_frame_demand_identity(),
        owners
            .preview()
            .cpu_fallback_in_flight
            .borrow()
            .as_ref()
            .map(|pending| (pending.attempt.clone(), pending.completion.is_some())),
        owners.preview().pending_processor_sources.borrow().len(),
        owners.preview().execution.borrow().is_pending(),
    );
    let shutdown = owners.shutdown_until(Instant::now() + Duration::from_secs(10));
    assert!(shutdown.gpu_preview_dependency_barrier.is_complete());
    assert!(shutdown.preview.all_workers_terminated());
    assert!(shutdown.gpu.qualifies_normal_runtime());
    result.unwrap_or_else(|error| {
        eprintln!(
            "actual temporal Viewer refusal for {}: {last_refusal:?}",
            kind.key()
        );
        eprintln!("transport/demand/CPU/source waits/execution: {terminal_context:?}");
        std::panic::resume_unwind(error)
    });
}

fn qualify_time_blur_playback_loop(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    sources: &std::collections::BTreeMap<i64, mondrian_renderer::CpuColorFrame>,
) {
    use crate::app::playback::{FramePresentationDisposition, FramePresentationPublication};
    use mondrian_core::TimelineTimeRange;
    let clip_before = serde_json::to_value(state.active_sequence().unwrap()).unwrap();
    let grid = state.active_sequence().unwrap().time_base();
    let first = 2;
    let end = 5;
    // The filter's Source times belong to the full clip. In particular, the
    // opening frame of each loop still reads the authored history before it.
    let offsets = [-2, -1, 0, 1];
    for frame in [first, end - 1] {
        verify_time_blur_frame(runtime, state, sources, frame, &offsets);
    }
    state.seek(first).unwrap();
    state
        .play_with_loop(TimelineTimeRange::new(tt(first, grid), tt(end - first, grid)).unwrap())
        .unwrap();
    let render = |state: &AppState, expected_frame| {
        assert_eq!(state.current_frame(), expected_frame);
        let evaluation = resolve_requested_evaluation(runtime, state, expected_frame, None);
        schedule_working_evaluation(runtime, state, &evaluation);
        let snapshot = state.preview_execution_snapshot(Instant::now());
        let (working, feedback, _) = await_working_with_preparation_feedback(runtime, &snapshot);
        assert_eq!(feedback.len(), 1);
        verify_time_blur_pixels(&working, sources, expected_frame, &offsets);
        let ticket = runtime.playback_presentation_ticket(&snapshot).unwrap();
        assert_eq!(ticket.identity().target_frame, expected_frame);
        (working, ticket)
    };

    let (first_pixels, first_ticket) = render(state, first);
    let origin = Instant::now();
    let accept = |state: &mut AppState, ticket, at| {
        let disposition = state.finalize_frame_presentation_at_for_test(
            Some(ticket),
            at,
            FramePresentationPublication::prepared(|| {}),
        );
        assert!(
            matches!(disposition, FramePresentationDisposition::Presented(_)),
            "{disposition:?}"
        );
    };
    accept(state, first_ticket, origin);
    assert!(state.observe_video_preroll_at_wall(
        first_ticket.identity(),
        0,
        0,
        true,
        mondrian_playback::VideoPrerollSuccessor::Ready,
        origin,
    ));

    let offset = |frames: i64| {
        let nanos = (u128::try_from(frames * grid.num).unwrap() * 1_000_000_000)
            .div_ceil(u128::try_from(grid.den).unwrap());
        Duration::from_nanos(u64::try_from(nanos).unwrap())
    };
    state.advance_playback_clock_at(origin + offset(end - first - 1) + offset(1) / 4);
    let (tail_pixels, tail_ticket) = render(state, end - 1);
    assert_ne!(tail_pixels, first_pixels);

    let wrapped = origin + offset(end - first) + offset(1) / 4;
    state.advance_playback_clock_at(wrapped);
    let (wrapped_pixels, wrapped_ticket) = render(state, first);
    assert_eq!(
        wrapped_ticket.identity().epoch,
        first_ticket.identity().epoch
    );
    assert_ne!(wrapped_ticket.identity(), first_ticket.identity());
    assert_eq!(wrapped_pixels, first_pixels);
    let stale = state.finalize_frame_presentation_at_for_test(
        Some(tail_ticket),
        wrapped,
        FramePresentationPublication::prepared(|| panic!("the previous iteration took ownership")),
    );
    assert_eq!(stale, FramePresentationDisposition::LostAuthority);
    accept(state, wrapped_ticket, wrapped);

    state.pause().unwrap();
    assert_eq!(
        serde_json::to_value(state.active_sequence().unwrap()).unwrap(),
        clip_before
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimeBlurNleCase {
    Uniform,
    Varying,
    Accumulator,
    AuthorHistory,
    CancelAndRecover,
    TimedPlayback,
    LoopedPlayback,
    PlaybackThroughput(PlaybackMeasurement),
    HdSeekRevisit,
    RetimedPlacement,
    ReversePtsBoundary,
    Throughput,
    EncodedExport,
    NestedPlacement,
}

#[test]
#[ignore = "requires ordinary IPC17 Product, published OpenFX-Misc TimeBlur 1.0, FFmpeg and OCIO"]
fn time_blur_real_media_preview_export_evaluate_upstream_animation_at_requested_times() {
    qualify_time_blur_nle(TimeBlurNleCase::Uniform);
}

#[test]
#[ignore = "requires ordinary IPC17 Product, published OpenFX-Misc TimeBlur 1.0, FFmpeg and OCIO"]
fn time_blur_varying_media_preserves_fractional_source_selection_and_animation() {
    qualify_time_blur_nle(TimeBlurNleCase::Varying);
}

#[test]
#[ignore = "requires ordinary Product, published TimeBlur 1.0, FFmpeg and OCIO"]
fn time_blur_native_accumulator_preserves_preview_and_export() {
    qualify_time_blur_nle(TimeBlurNleCase::Accumulator);
}

#[test]
#[ignore = "requires ordinary IPC17 Product, published TimeBlur, catalog restore, FFmpeg and OCIO"]
fn time_blur_public_parameter_history_and_project_reopen_preserve_temporal_output() {
    qualify_time_blur_nle(TimeBlurNleCase::AuthorHistory);
}

#[test]
#[ignore = "requires ordinary IPC17 Product, published TimeBlur, FFmpeg and OCIO"]
fn time_blur_seek_cancels_actual_source_wait_and_recovers_without_stale_output() {
    qualify_time_blur_nle(TimeBlurNleCase::CancelAndRecover);
}

#[test]
#[ignore = "requires ordinary IPC17 Product, published TimeBlur, FFmpeg, OCIO and real Viewer GPU"]
fn time_blur_timed_playback_pause_resume_and_natural_end_keep_current_authority() {
    qualify_time_blur_nle(TimeBlurNleCase::TimedPlayback);
}

#[test]
#[ignore = "requires ordinary Product, published TimeBlur, FFmpeg and OCIO"]
fn time_blur_playback_loop_preserves_clip_history_and_rejects_prior_tail() {
    qualify_time_blur_nle(TimeBlurNleCase::LoopedPlayback);
}

#[test]
#[ignore = "requires ordinary IPC17 Product, published TimeBlur, FFmpeg and OCIO"]
fn time_blur_public_trim_move_forward_reverse_hold_preserve_three_time_domains() {
    qualify_time_blur_nle(TimeBlurNleCase::RetimedPlacement);
}

#[test]
#[ignore = "requires ordinary IPC17 Product, published TimeBlur, FFmpeg and OCIO"]
fn time_blur_reverse_temporal_and_held_sources_preserve_strict_pts_predecessor() {
    qualify_time_blur_nle(TimeBlurNleCase::ReversePtsBoundary);
}

#[test]
#[ignore = "requires ordinary Product, published OpenFX-Misc TimeBlur 1.0, FFmpeg and OCIO"]
fn time_blur_hd_contiguous_export_matches_reference_and_measures_throughput() {
    qualify_time_blur_nle(TimeBlurNleCase::Throughput);
}

#[test]
#[ignore = "requires the shared 720p reference clip, published TimeBlur and an empty lab directory"]
fn time_blur_reference_host_export() {
    use crate::app::selection::SelectedClipRef;
    use mondrian_core::ColorSpace;
    use mondrian_timeline::clip::MediaInterpretation;

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();
    let source = PathBuf::from(std::env::var_os("MONDRIAN_TIMEBLUR_COMPARE_SOURCE").unwrap());
    let root = PathBuf::from(std::env::var_os("MONDRIAN_TIMEBLUR_COMPARE_ROOT").unwrap());
    let arm = std::env::var("MONDRIAN_TIMEBLUR_COMPARE_ARM").unwrap();
    assert!(matches!(arm.as_str(), "dry" | "wet"));
    let info = mondrian_media::probe_media_info(&source).unwrap();
    let video = info.primary_video().unwrap();
    let rate = Rational::new(25, 1);
    assert_eq!(video.frame_rate, rate);
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            root.join("time-blur.mdp"),
            "TimeBlur comparison",
            1280,
            720,
            rate,
        )
        .unwrap();
    let asset = commit_preview_test_media(state.asset_library().unwrap(), source, info);
    let sequence = state.active_sequence().unwrap();
    let track_id = sequence.video_tracks[0].id;
    state
        .dispatch_action(
            ProductAction::Timeline(TimelineProductAction::PlaceAsset(
                TimelineDropAssetPayload {
                    asset_id: asset,
                    target_track_id: track_id,
                    position: FramePosition::new(0, sequence.time_base()),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
    let clip_id = state.active_sequence().unwrap().video_tracks[0].clips[0].id;
    state
        .set_clip_media_interpretation(
            SelectedClipRef { track_id, clip_id, is_video_track: true },
            MediaInterpretation {
                color_space_override: Some(ColorSpace::LinearRec709),
                ..MediaInterpretation::default()
            },
        )
        .unwrap();
    if arm == "wet" {
        let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
        let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_INVERT_BINARY").unwrap());
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
        let plugin = "net.sf.openfx.TimeBlur";
        let description =
            crate::openfx_host::describe_openfx_filter(&helper, &inspection, plugin).unwrap();
        let kind =
            crate::openfx_effect::register_selected_openfx_filter(&helper, &inspection, plugin)
                .unwrap();
        // Centered shutter 2 / 2 divisions samples exactly [frame - 1, frame].
        append_time_blur(&mut state, clip_id, kind, &description, 2, 2.0);
    }
    let (_, seconds, ranges) = publish_time_blur_exr(
        &mut state,
        &root.join("frames.exrseq"),
        2..34,
        ColorSpace::LinearRec709,
        Duration::from_secs(180),
    );
    // This fixture pins the Standard grant and a direct CPU temporal filter.
    // The dry control must retain the ordinary media route.
    assert_eq!(ranges, if arm == "wet" { 2 } else { 0 });
    println!("MONDRIAN_TIMEBLUR_COMPARISON {arm} frames=32 seconds={seconds:.6}");
}

#[test]
#[ignore = "requires optimized Product, published TimeBlur 1.0, FFmpeg, OCIO and real Viewer GPU"]
fn time_blur_hd_playback_compares_current_picture_readiness() {
    qualify_time_blur_nle(TimeBlurNleCase::PlaybackThroughput(
        PlaybackMeasurement::Adaptive,
    ));
}

#[test]
#[ignore = "requires optimized Product, published TimeBlur 1.0, FFmpeg, OCIO and a Viewer GPU admitting full resolution"]
fn time_blur_hd_playback_preserves_full_resolution_for_comparison() {
    qualify_time_blur_nle(TimeBlurNleCase::PlaybackThroughput(
        PlaybackMeasurement::FullResolution,
    ));
}

#[test]
#[ignore = "requires optimized Product, published TimeBlur 1.0, FFmpeg, OCIO and a Viewer GPU admitting full runtime scale"]
fn time_blur_hd_playback_preserves_half_viewer_for_comparison() {
    qualify_time_blur_nle(TimeBlurNleCase::PlaybackThroughput(
        PlaybackMeasurement::HalfViewer,
    ));
}

#[test]
#[ignore = "requires optimized Product, published TimeBlur 1.0, FFmpeg, OCIO and real Viewer GPU"]
fn time_blur_hd_playback_preserves_quarter_raster_for_comparison() {
    qualify_time_blur_nle(TimeBlurNleCase::PlaybackThroughput(
        PlaybackMeasurement::QuarterRaster,
    ));
}

#[test]
#[ignore = "requires optimized Product, published TimeBlur 1.0, FFmpeg, OCIO and real Viewer GPU"]
fn time_blur_hd_playback_preserves_resource_scale_for_comparison() {
    qualify_time_blur_nle(TimeBlurNleCase::PlaybackThroughput(
        PlaybackMeasurement::FixedResourceScale,
    ));
}

#[test]
#[ignore = "requires normal Product, published TimeBlur 1.0, FFmpeg and OCIO"]
fn published_time_blur_hd_seek_revisits_match_export() {
    qualify_time_blur_nle(TimeBlurNleCase::HdSeekRevisit);
}

fn qualify_hd_time_blur_seek_revisits(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    clip_id: mondrian_core::ClipId,
) {
    // These coordinates are separated in both directions and select different
    // pictures in the repeating twelve-frame signal.
    let frames = [4, 57, 26, 43];
    let sequence = state.active_sequence().unwrap();
    let resolution = sequence.settings.resolution;
    let clip = sequence.find_clip(clip_id).unwrap();
    let [correction, blur] = clip.effects.as_slice() else {
        panic!("expected the upstream correction and TimeBlur");
    };
    let correction_id = correction.id;
    let blur_id = blur.id;
    let exposure_id =
        mondrian_effects::EffectType::BasicCorrection.parameter_id("exposure").unwrap();
    let exposure = correction
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &exposure_id)
        .unwrap()
        .1;
    // The existing last key anchors the current input. Inserting a key in
    // the preceding segment can change TimeBlur's history while preserving it.
    let current_time = exposure.channel(0).unwrap().keyframes().last().unwrap().time;
    let current_position = current_time
        .to_frame_position(
            sequence.settings.frame_rate,
            mondrian_core::FrameRounding::Nearest,
        )
        .unwrap();
    assert_eq!(
        TimelineTime::from_frame_position(current_position).unwrap(),
        current_time
    );
    let current_frame = current_position.frame;
    let historical_frame = current_frame - 1;
    let historical_time = TimelineTime::from_frame_position(FramePosition::new(
        historical_frame,
        sequence.time_base(),
    ))
    .unwrap();
    let historical_exposure = exposure.evaluate(historical_time).as_f64().unwrap();
    let exposure = exposure.address();

    let snapshot_for = |state: &AppState, include_blur: bool| {
        let mut sequence = state.active_sequence().unwrap().clone();
        if !include_blur {
            sequence.find_clip_mut(clip_id).unwrap().remove_effect(blur_id).unwrap();
        }
        crate::app::exporting::capture_timeline_export_snapshot(
            state,
            sequence,
            vec![],
            mondrian_export::preset::TimelineExportRange::EntireSequence,
            false,
        )
        .unwrap()
    };
    let export = |snapshot: &mondrian_export::preset::TimelineExportSnapshot, frame| {
        mondrian_export::queue::export_visual_frame_validation(snapshot, frame, resolution)
            .unwrap()
            .working_frame
    };
    let snapshot = snapshot_for(state, true);
    let expected = frames.map(|frame| export(&snapshot, frame));
    for (index, output) in expected.iter().enumerate() {
        assert!(expected[..index].iter().all(|other| other != output));
    }

    // Repeat the same seek order under one Preview runtime. Export produces
    // the references before measurement and never warms this Preview's cache.
    for pass in ["first", "revisit"] {
        for (frame, expected) in frames.into_iter().zip(&expected) {
            let before = runtime.diagnostics();
            let started = Instant::now();
            let (output, feedback) = acquire_working(runtime, state, frame);
            let elapsed = started.elapsed();
            let after = runtime.diagnostics();
            assert!(
                output == *expected,
                "working Preview diverges from Export at frame {frame}"
            );
            assert_eq!(state.current_frame(), frame);
            assert_eq!(feedback.len(), 1);
            let invocation = &feedback.iter().next().unwrap().feedback.snapshot;
            assert_ne!(invocation.native_owner(), 0);
            println!(
                "TimeBlur HD seek {pass} {}",
                serde_json::json!({
                    "frame": frame,
                    "wall_us": elapsed.as_micros(),
                    "native_invocation": invocation.invocation(),
                    "decoded_samples": after.decode_decoded_frame_count - before.decode_decoded_frame_count,
                    "decoder_seeks": after.decode_seeked_frames - before.decode_seeked_frames,
                    "media_cache_hits": after.media_cache_hits - before.media_cache_hits,
                    "media_cache_misses": after.media_cache_misses - before.media_cache_misses,
                    "cpu_composite_us": after.render_stage_durations.cpu_composite_us
                        - before.render_stage_durations.cpu_composite_us,
                })
            );
        }
    }

    let source_before = snapshot_for(state, false);
    let current_before = export(&source_before, current_frame);
    let history_before = export(&source_before, historical_frame);
    let before = export(&snapshot, current_frame);
    state.seek(current_frame).unwrap();
    // Keep the playhead still after this Seek. Bind the ordinary Viewer
    // generation before scheduling scalar work so only the author revision
    // can retire the prior completed attempt on edit and Undo.
    let acquire_at_playhead = |state: &AppState| {
        assert_eq!(state.current_frame(), current_frame);
        runtime.synchronize_transport_intent(state.preview_transport_intent());
        let snapshot = state.preview_execution_snapshot(Instant::now());
        let authoring = snapshot.authoring().unwrap();
        let (generation_key, _, _, _) = runtime
            .resolve_preview_generation_contract(
                &snapshot,
                authoring,
                state.active_sequence().unwrap(),
            )
            .unwrap();
        assert!(matches!(
            runtime.activate_preview_generation(generation_key),
            PreviewGenerationBinding::Rotated(_)
        ));
        let evaluation = resolve_requested_evaluation(runtime, state, current_frame, None);
        schedule_working_evaluation(runtime, state, &evaluation);
        await_working_with_preparation_feedback(runtime, &snapshot).0
    };
    assert!(acquire_at_playhead(state) == before);

    state
        .dispatch_action(
            ProductAction::VisualEffect(VisualEffectProductAction::EditNumericCurve(Box::new(
                VisualEffectEditNumericCurvePayload {
                    clip_id,
                    effect_id: correction_id,
                    parameter: exposure,
                    edit: ClipCurveEditPayload::Upsert {
                        keyframe_id: None,
                        point: ClipCurveAuthorPoint {
                            time: historical_time,
                            value: AnimationChannelValue::Number(historical_exposure - 1.0),
                        },
                    },
                },
            )))
            .into_external_action(),
        )
        .unwrap();
    let source_after = snapshot_for(state, false);
    assert!(
        export(&source_after, current_frame) == current_before,
        "the edit changed current Source"
    );
    assert!(
        export(&source_after, historical_frame) != history_before,
        "the edit did not change history"
    );
    let changed = export(&snapshot_for(state, true), current_frame);
    assert!(
        changed != before,
        "TimeBlur must use the changed upstream history"
    );
    assert!(
        acquire_at_playhead(state) == changed,
        "Preview retained stale TimeBlur output"
    );

    assert!(state.undo_timeline().unwrap());
    assert!(export(&snapshot_for(state, true), current_frame) == before);
    assert!(acquire_at_playhead(state) == before);
}

#[test]
#[ignore = "requires ordinary Product, published TimeBlur, FFmpeg and Float32 EXR output"]
fn time_blur_public_export_publishes_fractional_history_as_float_exr() {
    qualify_time_blur_nle(TimeBlurNleCase::EncodedExport);
}

#[test]
#[ignore = "requires ordinary Product, published TimeBlur, FFmpeg and OCIO"]
fn time_blur_nested_placement_uses_child_history_in_preview_and_export() {
    qualify_time_blur_nle(TimeBlurNleCase::NestedPlacement);
}

const TIME_BLUR_ARTIFACT_FRAMES: [i64; 6] = [2, 3, 4, 5, 6, 7];

fn verify_time_blur_encoded_export(
    state: &mut AppState,
    sources: &std::collections::BTreeMap<i64, mondrian_renderer::CpuColorFrame>,
    directory: &std::path::Path,
) {
    use mondrian_core::types::{ColorSpace, WorkingColorSpace};

    let settings = &state.active_sequence().unwrap().settings;
    let resolution = settings.resolution;
    let reference = sources.first_key_value().unwrap().1.rgba_f32();
    assert!(
        reference.data.windows(2).any(|pixels| pixels[0] != pixels[1]),
        "the encoded fixture must vary within a picture"
    );
    let color = match reference.color_space {
        WorkingColorSpace::LinearRec709 => ColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020 => ColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65 => ColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg => ColorSpace::AcesCg,
    };
    let output = directory.join("time-blur-history.exrseq");
    let (manifest, publish_seconds, ranges) = publish_time_blur_exr(
        state,
        &output,
        TIME_BLUR_ARTIFACT_FRAMES[0]..TIME_BLUR_ARTIFACT_FRAMES.last().unwrap() + 1,
        color,
        Duration::from_secs(90),
    );
    assert_eq!(
        ranges, 0,
        "an animated upstream graph must retain its original owner"
    );
    let files = manifest["frames"].as_array().unwrap();
    assert_eq!(files.len(), TIME_BLUR_ARTIFACT_FRAMES.len());
    assert_eq!(manifest["frame_count"], files.len());
    let mut encoded_bytes = 0;
    for (frame, entry) in TIME_BLUR_ARTIFACT_FRAMES.into_iter().zip(files) {
        let taps = [-2, -1, 0, 1].map(|offset| {
            let tick = frame * 4 + offset;
            // The authored exposure rises to 1.75 stops at frame 7 and then holds.
            (
                sources[&tick].rgba_f32(),
                2.0_f32.powf(tick.min(28) as f32 / 16.0),
            )
        });
        let path = output.join(entry["file_name"].as_str().unwrap());
        assert_eq!(path.parent(), Some(output.as_path()));
        let file_bytes = std::fs::metadata(&path).unwrap().len();
        assert_eq!(entry["byte_len"], file_bytes);
        encoded_bytes += file_bytes;
        let read = exr::prelude::read_all_flat_layers_from_file(path).unwrap();
        let [layer] = read.layer_data.as_slice() else {
            panic!("expected one frame layer")
        };
        assert_eq!(layer.size.width(), resolution.width as usize);
        assert_eq!(layer.size.height(), resolution.height as usize);
        assert_eq!(layer.channel_data.list.len(), 4);
        for (lane, name) in ["R", "G", "B", "A"].into_iter().enumerate() {
            let channel = layer
                .channel_data
                .list
                .iter()
                .find(|plane| plane.name.to_string() == name)
                .unwrap();
            let exr::image::FlatSamples::F32(samples) = &channel.sample_data else {
                panic!("actual {name} storage must remain Float32");
            };
            assert_eq!(
                samples.len(),
                (resolution.width * resolution.height) as usize
            );
            for (pixel, actual) in samples.iter().copied().enumerate() {
                let expected = if lane == 3 {
                    1.0
                } else {
                    taps.iter().map(|(source, gain)| source.data[pixel][lane] * gain).sum::<f32>()
                        / taps.len() as f32
                };
                assert!((actual - expected).abs() < 2e-5,
                    "frame={frame} pixel={pixel} channel={name} actual={actual} expected={expected}");
            }
        }
    }
    println!(
        "TimeBlur EXR publication {}x{} frames={} bytes={encoded_bytes} seconds={publish_seconds:.6}",
        resolution.width, resolution.height, files.len()
    );
}

fn publish_time_blur_exr(
    state: &mut AppState,
    output: &std::path::Path,
    frames: std::ops::Range<i64>,
    color: mondrian_core::ColorSpace,
    timeout: Duration,
) -> (serde_json::Value, f64, u32) {
    use crate::app::exporting::TimelineExportRequest;
    use mondrian_export::preset::{
        ExportColorTarget, ExportOutputPolicy, ExportParameter, ExportPreset, ImageSequenceFormat,
        TimelineExportRange,
    };
    use mondrian_export::queue::{ExportPublicationState, JobStatus};

    let frame_count = frames.end - frames.start;
    let rate = state.active_sequence().unwrap().settings.frame_rate;
    let mut preset = ExportPreset::open_exr_float_sequence();
    preset.frame_rate = ExportParameter::Explicit(rate);
    preset.color_target = ExportColorTarget::Colorimetric(color);
    let start = Instant::now();
    let id = state
        .enqueue_timeline_export(TimelineExportRequest {
            preset,
            sequence_id: None,
            range: TimelineExportRange::WorkArea {
                start_frame: frames.start,
                end_frame_exclusive: frames.end,
            },
            output_path: output.to_owned(),
            output_policy: ExportOutputPolicy::CreateNew,
            broadcast_qc: None,
            regulatory_pse: None,
            frozen_ancillary: None,
        })
        .unwrap();
    let job = loop {
        state.poll_export_queue();
        let job = state.export_jobs_snapshot().into_iter().find(|job| job.id == id).unwrap();
        if job.status.is_terminal() {
            break job;
        }
        assert!(
            start.elapsed() < timeout,
            "TimeBlur EXR job did not settle: {job:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    let seconds = start.elapsed().as_secs_f64();
    assert!(matches!(job.status, JobStatus::Completed), "{job:?}");
    assert_eq!(job.publication, ExportPublicationState::Published);
    assert!(job.artifact_publication.is_some());
    assert_eq!(job.diagnostics.color.diagnosed_frames, frame_count as u64);
    assert!(
        job.diagnostics
            .visual
            .independent_cpu_materialization_peak_bytes
            .is_some_and(|bytes| bytes > 0),
        "TimeBlur delivery lost its independent CPU graph proof: {job:?}",
    );
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(
        manifest["format"],
        serde_json::to_value(ImageSequenceFormat::OpenExrFloat).unwrap()
    );
    assert_eq!(manifest["frame_rate"], serde_json::to_value(rate).unwrap());
    assert_eq!(
        manifest["color_space"],
        serde_json::to_value(color).unwrap()
    );
    assert_eq!(manifest["output_pixel_format"], "gbrapf32le");
    assert_eq!(manifest["frame_count"], frame_count);
    assert_eq!(
        manifest["frames"].as_array().unwrap().len() as i64,
        frame_count
    );
    (
        manifest,
        seconds,
        job.diagnostics.visual.independent_cpu_ranges,
    )
}

const TIME_BLUR_THROUGHPUT_FRAMES: std::ops::Range<i64> = 2..26;

fn time_blur_throughput_snapshot(
    state: &AppState,
    reference: bool,
) -> mondrian_export::preset::TimelineExportSnapshot {
    let mut sequence = state.active_sequence().unwrap().clone();
    let frames = if reference {
        // An effect-free Source decoded on an exact quarter-frame grid.
        sequence.settings.frame_rate = Rational::new(96, 1);
        0..TIME_BLUR_THROUGHPUT_FRAMES.end * 4 + 4
    } else {
        TIME_BLUR_THROUGHPUT_FRAMES
    };
    crate::app::exporting::capture_timeline_export_snapshot(
        state,
        sequence,
        vec![],
        mondrian_export::preset::TimelineExportRange::WorkArea {
            start_frame: frames.start,
            end_frame_exclusive: frames.end,
        },
        false,
    )
    .unwrap()
}

fn measure_time_blur_throughput(
    reference: &mondrian_export::preset::TimelineExportSnapshot,
    dry: &mondrian_export::preset::TimelineExportSnapshot,
    wet: &mondrian_export::preset::TimelineExportSnapshot,
) {
    use mondrian_export::queue::{
        export_ordered_working_frame_validation, export_visual_frame_validation,
    };

    let target = wet.sequence.settings.resolution;
    let frames = TIME_BLUR_THROUGHPUT_FRAMES;
    let mut policy = mondrian_export::ExportExecutionResourcePolicy::default();
    policy.cpu_visual_execution =
        crate::app::execution_resource_coordination::visual_processor_policy(
            policy.cpu_visual_execution,
        );
    for (trial, frame) in [
        frames.start,
        (frames.start + frames.end) / 2,
        frames.end - 1,
    ]
    .into_iter()
    .enumerate()
    {
        let samples = [-2, -1, 0, 1].map(|offset| {
            let tick = frame * 4 + offset;
            let source =
                export_visual_frame_validation(reference, tick, target).unwrap().working_frame;
            let pixel = source.rgba_f32().data[0];
            // The authored exposure increases to 1.75 stops, then holds.
            let exposure = 2.0_f32.powf(tick.min(28) as f32 / 16.0);
            assert_eq!(pixel[3], 1.0);
            [
                pixel[0] * exposure,
                pixel[1] * exposure,
                pixel[2] * exposure,
                1.0,
            ]
        });
        let expected_wet = std::array::from_fn::<_, 4, _>(|channel| {
            samples.iter().map(|pixel| pixel[channel]).sum::<f32>() / 4.0
        });
        let expected_dry = samples[2];
        assert_ne!(
            expected_wet, expected_dry,
            "media must expose the effect at frame {frame}"
        );
        // Alternate arm order. Each arm owns a fresh Export session and processes
        // the same range. Reference rendering and comparisons stay outside timing.
        let variants = [("dry", dry, expected_dry), ("wet", wet, expected_wet)];
        for index in if trial % 2 == 0 { [0, 1] } else { [1, 0] } {
            let (label, snapshot, expected) = variants[index];
            let started = Instant::now();
            let output = export_ordered_working_frame_validation(snapshot, frame, target, policy)
                .unwrap_or_else(|error| panic!("TimeBlur {label} frame {frame}: {error}"));
            let seconds = started.elapsed().as_secs_f64();
            let pixels = &output.rgba_f32().data;
            assert_eq!(pixels.len(), (target.width * target.height) as usize);
            for (pixel_index, pixel) in pixels.iter().enumerate() {
                assert!(
                    pixel.iter().zip(expected).all(|(actual, expected)| (actual - expected).abs() < 2e-5),
                    "TimeBlur {label} frame {frame}, pixel {pixel_index}: {pixel:?} vs {expected:?}"
                );
            }
            println!(
                "TimeBlur throughput {label} trial={} frame={} frames={} seconds={seconds:.6}",
                trial + 1,
                frame,
                frames.end - frames.start
            );
        }
    }
}

fn append_time_blur(
    state: &mut AppState,
    clip_id: mondrian_core::ClipId,
    kind: mondrian_effects::EffectType,
    description: &crate::openfx_host::OpenFxFilterDescription,
    divisions: i64,
    shutter: f64,
) -> mondrian_effects::EffectNode {
    state.add_effect_to_clip(clip_id, kind).unwrap();
    let effect = state
        .active_sequence()
        .unwrap()
        .find_clip(clip_id)
        .unwrap()
        .effects
        .last()
        .unwrap()
        .clone();
    let centered = &description
        .parameters
        .iter()
        .find(|p| p.name == "shutterOffset")
        .unwrap()
        .choices[0]
        .key;
    for (name, value) in [
        ("division", PropertyValue::Int(divisions)),
        ("shutter", PropertyValue::Double(shutter)),
        ("shutterOffset", PropertyValue::Enum(centered.clone())),
    ] {
        let label = &description.parameters.iter().find(|p| p.name == name).unwrap().label;
        let property = effect
            .properties
            .iter()
            .find(|(_, p)| p.descriptor.display_name == *label)
            .unwrap()
            .1;
        if property.static_value() != &value {
            state
                .dispatch_action(
                    ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(
                        Box::new(VisualEffectSetParameterValuePayload {
                            clip_id,
                            effect_id: effect.id,
                            write: ParameterValueWrite::Value {
                                parameter: property.address(),
                                value,
                            },
                        }),
                    ))
                    .into_external_action(),
                )
                .unwrap();
        }
    }
    effect
}

fn qualify_time_blur_nle(case: TimeBlurNleCase) {
    // A two-frame shutter keeps eight taps on the same quarter-frame grid.
    // Eight taps force the published plug-in to allocate its native accumulator.
    let accumulator = case == TimeBlurNleCase::Accumulator;
    let offsets: &[i64] = if accumulator {
        &[-4, -3, -2, -1, 0, 1, 2, 3]
    } else {
        &[-2, -1, 0, 1]
    };
    let throughput = case == TimeBlurNleCase::Throughput;
    let playback_measurement = match case {
        TimeBlurNleCase::PlaybackThroughput(quality) => Some(quality),
        _ => None,
    };
    let hd_seek_revisit = case == TimeBlurNleCase::HdSeekRevisit;
    let hd_playback_media = playback_measurement.is_some() || hd_seek_revisit;
    let varying_media = case != TimeBlurNleCase::Uniform;
    let resolution = if throughput || hd_playback_media || case == TimeBlurNleCase::EncodedExport {
        Resolution { width: 1280, height: 720 }
    } else {
        Resolution { width: 16, height: 16 }
    };
    let history = case == TimeBlurNleCase::AuthorHistory;
    let exact_pts_boundary = case == TimeBlurNleCase::ReversePtsBoundary;
    let retimed = matches!(
        case,
        TimeBlurNleCase::RetimedPlacement | TimeBlurNleCase::ReversePtsBoundary
    );
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_INVERT_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let description =
        crate::openfx_host::describe_openfx_filter(&helper, &inspection, "net.sf.openfx.TimeBlur")
            .unwrap();
    let kind = if history {
        use sha2::{Digest, Sha256};
        assert_eq!(
            inspection
                .plugins
                .iter()
                .filter(|p| p.identifier == "net.sf.openfx.TimeBlur"
                    && p.version_major == 1
                    && p.version_minor == 0)
                .count(),
            1
        );
        let identity = format!(
            "{}\0{}.{}\0{}",
            "net.sf.openfx.TimeBlur",
            1,
            0,
            inspection.binary_sha256()
        );
        mondrian_effects::EffectType::External(format!(
            "openfx.{:x}",
            Sha256::digest(identity.as_bytes())
        ))
    } else {
        crate::openfx_effect::register_selected_openfx_filter(
            &helper,
            &inspection,
            "net.sf.openfx.TimeBlur",
        )
        .unwrap()
    };
    let directory = tempfile::tempdir().unwrap();
    // The uniform control isolates animation. The varying control supplies
    // distinct Y/U/V planes per frame and independently samples source time.
    let raw = directory.path().join("source.y4m");
    let source = directory.path().join("source.mkv");
    let source_frames = if hd_playback_media {
        72
    } else if throughput {
        (TIME_BLUR_THROUGHPUT_FRAMES.end + 2) as u8
    } else if varying_media {
        12
    } else {
        8
    };
    {
        use std::io::{BufWriter, Write};
        let mut media = BufWriter::new(std::fs::File::create(&raw).unwrap());
        writeln!(
            media,
            "YUV4MPEG2 W{} H{} F24:1 Ip A1:1 C444 XCOLORRANGE=LIMITED",
            resolution.width, resolution.height,
        )
        .unwrap();
        let mut plane = vec![0; (resolution.width * resolution.height) as usize];
        for frame in 0..source_frames {
            let frame = frame % 12;
            media.write_all(b"FRAME\n").unwrap();
            let samples = if varying_media {
                [48 + frame * 12, 112 + frame * 2, 144 - frame * 2]
            } else {
                [80, 128, 128]
            };
            for (channel, value) in samples.into_iter().enumerate() {
                if case == TimeBlurNleCase::EncodedExport || hd_playback_media {
                    let width = resolution.width as usize;
                    for (index, sample) in plane.iter_mut().enumerate() {
                        // Move the bands between pictures. Add independent fine detail
                        // to each plane so edge placement and channel mixups are visible.
                        let x = index % width + usize::from(frame) * 9;
                        let y = index / width;
                        let band = ((x / 24 + y / 18 + channel) % 4) as u8;
                        let seed = (x + y * width + channel * 5_003) as u32;
                        let detail = (seed ^ (seed >> 7)).wrapping_mul(0x9e37_79b9) >> 29;
                        *sample = value + band * 5 + detail as u8;
                    }
                } else {
                    plane.fill(value);
                }
                media.write_all(&plane).unwrap();
            }
        }
        media.flush().unwrap();
    }
    // Y4M cannot carry all required color metadata. Encode losslessly rather
    // than inventing probe metadata or relaxing the production decode contract.
    let encoded = mondrian_media::ffmpeg_command()
        .expect("resolve FFmpeg for the native TimeBlur media fixture")
        .args(["-nostdin", "-loglevel", "error", "-y", "-i"])
        .arg(&raw)
        .args([
            "-c:v",
            "ffv1",
            "-level",
            "3",
            "-color_range",
            "tv",
            "-colorspace",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_primaries",
            "bt709",
            "-an",
        ])
        .arg(&source)
        .output()
        .unwrap();
    assert!(
        encoded.status.success(),
        "{}",
        String::from_utf8_lossy(&encoded.stderr)
    );
    if varying_media {
        let timing = mondrian_media::ffprobe_command()
            .expect("resolve ffprobe for the native TimeBlur media fixture")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_frames",
                "-show_entries",
                "stream=time_base:frame=best_effort_timestamp",
                "-of",
                "json",
            ])
            .arg(&source)
            .output()
            .unwrap();
        assert!(
            timing.status.success(),
            "{}",
            String::from_utf8_lossy(&timing.stderr)
        );
        let timing: serde_json::Value = serde_json::from_slice(&timing.stdout).unwrap();
        assert_eq!(timing["streams"][0]["time_base"], "1/1000");
        let pts: Vec<_> = timing["frames"]
            .as_array()
            .unwrap()
            .iter()
            .map(|frame| frame["best_effort_timestamp"].as_i64().unwrap())
            .collect();
        assert_eq!(pts.len(), usize::from(source_frames));
        assert_eq!(&pts[..5], &[0, 42, 83, 125, 167], "controlled fixture PTS");
        if exact_pts_boundary {
            assert_eq!(
                &pts[5..7],
                &[208, 250],
                "independent strict-predecessor boundary"
            );
        }
    }
    let info = mondrian_media::probe_media_info(&source).unwrap();
    assert_eq!(info.primary_video().unwrap().frame_rate, Rational::FPS_24);
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.path().join("temporal.mdp"),
            "Temporal media",
            resolution.width,
            resolution.height,
            Rational::FPS_24,
        )
        .unwrap();
    if playback_measurement.is_some_and(|quality| quality != PlaybackMeasurement::Adaptive) {
        // Extend the pressure window past this finite clip without changing
        // deadlines, the frame clock or the Viewer's resource constraints.
        let window = usize::from(source_frames) + 1;
        state.playback_engine = mondrian_playback::PlaybackEngine::new(
            state.playback_engine.snapshot().position.time_base,
            mondrian_playback::PlaybackPolicy {
                pressure_window: window,
                pressure_threshold: window,
                ..Default::default()
            },
        )
        .unwrap();
    }
    let nested_sequences = if case == TimeBlurNleCase::NestedPlacement {
        let root = state.active_sequence_id().unwrap();
        let settings = state.active_sequence().unwrap().settings.clone();
        let child = state.new_sequence("TimeBlur child").unwrap();
        state
            .update_sequence_identity_and_settings(child, "TimeBlur child", settings)
            .unwrap();
        Some((root, child))
    } else {
        None
    };
    let asset = commit_preview_test_media(state.asset_library().unwrap(), source, info);
    let sequence = state.active_sequence().unwrap();
    state
        .dispatch_action(
            ProductAction::Timeline(TimelineProductAction::PlaceAsset(
                TimelineDropAssetPayload {
                    asset_id: asset,
                    target_track_id: sequence.video_tracks[0].id,
                    position: FramePosition::new(0, sequence.time_base()),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
    let clip_id = state.active_sequence().unwrap().video_tracks[0].clips[0].id;
    let preferences_path = directory.path().join("preferences.json");
    if history {
        assert_eq!(
            crate::app::packaged_worker::discover_openfx_worker().unwrap(),
            helper
        );
        install_temporal_plugin_catalog(
            &mut state,
            &binary,
            &kind,
            &preferences_path,
            crate::openfx_host::OpenFxContext::Filter,
        );
    }
    let throughput_reference = throughput.then(|| time_blur_throughput_snapshot(&state, true));
    let sources = if throughput || hd_seek_revisit {
        Default::default()
    } else if retimed {
        reference_retime_source_samples(&state)
    } else {
        let output_frames: &[i64] = if case == TimeBlurNleCase::EncodedExport {
            &TIME_BLUR_ARTIFACT_FRAMES
        } else {
            &[2, 4]
        };
        reference_source_samples(&state, varying_media, output_frames, offsets)
    };
    let saved = with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        if hd_playback_media {
            // Compare the canonical working image against Export. The timed
            // Viewer owns its own negotiated resolution and resource policy.
            runtime.set_raster_requirement(PreviewRasterRequirement::CanonicalProgram);
        }
        state
            .add_effect_to_clip(clip_id, mondrian_effects::EffectType::BasicCorrection)
            .unwrap();
        let correction = &state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0];
        let correction_id = correction.id;
        let exposure_id = mondrian_effects::EffectType::BasicCorrection
            .parameter_id("master_exposure")
            .unwrap();
        let exposure = correction
            .properties
            .iter()
            .find(|(_, p)| p.descriptor.parameter_id() == &exposure_id)
            .expect("canonical BasicCorrection exposure definition")
            .1
            .address();
        for (frame, value) in [(0, 0.0), (7, 1.75)] {
            state
                .dispatch_action(
                    ProductAction::VisualEffect(VisualEffectProductAction::EditNumericCurve(
                        Box::new(VisualEffectEditNumericCurvePayload {
                            clip_id,
                            effect_id: correction_id,
                            parameter: exposure.clone(),
                            edit: ClipCurveEditPayload::Upsert {
                                keyframe_id: None,
                                point: ClipCurveAuthorPoint {
                                    time: TimelineTime::new(frame, 24).unwrap(),
                                    value: AnimationChannelValue::Number(value),
                                },
                            },
                        }),
                    ))
                    .into_external_action(),
                )
                .unwrap();
        }
        let exposure_curve = state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects
            [0]
        .properties
        .property_by_address(&exposure)
        .unwrap()
        .1
        .channel(0)
        .unwrap();
        assert_eq!(exposure_curve.keyframes().len(), 2);
        assert!(exposure_curve
            .keyframes()
            .iter()
            .all(|key| key.interp_in == KeyframeInterpolation::Linear
                && key.interp_out == KeyframeInterpolation::Linear));
        let throughput_dry = throughput.then(|| time_blur_throughput_snapshot(&state, false));
        if let Some(quality) = playback_measurement {
            run_temporal_playback(
                &mut state,
                &kind,
                i64::from(source_frames) - 1,
                Some(("dry", quality)),
            );
            // Start the wet control from an ordinary stopped transport and a
            // fresh Viewer, keeping the same media, correction and frame grid.
            state.stop().unwrap();
        }
        let effect = append_time_blur(
            &mut state,
            clip_id,
            kind.clone(),
            &description,
            offsets.len() as i64,
            if exact_pts_boundary || accumulator {
                2.0
            } else {
                1.0
            },
        );
        if let (Some(reference), Some(dry)) = (&throughput_reference, &throughput_dry) {
            measure_time_blur_throughput(
                reference,
                dry,
                &time_blur_throughput_snapshot(&state, false),
            );
            return None;
        }
        if case == TimeBlurNleCase::EncodedExport {
            verify_time_blur_encoded_export(&mut state, &sources, directory.path());
            return None;
        }
        if hd_seek_revisit {
            qualify_hd_time_blur_seek_revisits(runtime, &mut state, clip_id);
            return None;
        }
        if case == TimeBlurNleCase::LoopedPlayback {
            qualify_time_blur_playback_loop(runtime, &mut state, &sources);
            return None;
        }
        if let Some((root, child)) = nested_sequences {
            let start = 4;
            let source_in = 1;
            state.switch_active_sequence(root).unwrap();
            state
                .commit_active_sequence_edit("Place the TimeBlur child", |sequence| {
                    let at = |frame| TimelineTime::new(frame, 24).unwrap();
                    let mut placement = mondrian_timeline::Clip::new_nested_sequence(
                        child,
                        at(start),
                        at(6),
                        None,
                    )?;
                    placement.set_source_origin(at(source_in))?;
                    sequence.video_tracks[0].add_clip(placement)?;
                    Ok(())
                })
                .unwrap();
            for authored_frame in [2, 4, 2] {
                let parent_frame = start + authored_frame - source_in;
                let (output, root_feedback, prepared) = acquire_working_with_preparation_feedback(
                    runtime,
                    &mut state,
                    parent_frame,
                    None,
                );
                verify_time_blur_pixels(&output, &sources, authored_frame, &[-2, -1, 0, 1]);
                let exported = exported_time_blur_working_frame(&state, parent_frame);
                let preview = output.rgba_f32();
                let export = exported.rgba_f32();
                let mut contract = output.descriptor();
                contract.alpha = export.alpha;
                assert_eq!(contract, exported.descriptor());
                assert_eq!(preview.sampling, export.sampling);
                assert_eq!(preview.data.len(), export.data.len());
                // The viewer and export may use different Alpha association.
                // Compare the same represented working light and coverage.
                let associated = mondrian_core::ColorFrameAlpha::PremultipliedFloat;
                for (pixel, (&left, &right)) in preview.data.iter().zip(&export.data).enumerate() {
                    let left =
                        mondrian_effects::convert_alpha_sample(left, preview.alpha, associated)
                            .unwrap();
                    let right =
                        mondrian_effects::convert_alpha_sample(right, export.alpha, associated)
                            .unwrap();
                    assert_eq!(left, right, "parent frame {parent_frame}, pixel {pixel}");
                }
                assert!(root_feedback.is_empty(), "the root pass has no plugin");
                let prepared = prepared.expect("the accepted child render must publish feedback");
                assert!(matches!(
                    prepared.scope.key,
                    Some(
                        crate::app::preview_processor_feedback::PreviewProcessorWorkKey::Visual(_)
                    )
                ));
                assert_eq!(prepared.feedback.len(), 1);
                let receipt = prepared.feedback.iter().next().unwrap();
                assert_eq!(receipt.occurrence_id(), effect.id.into());
                assert_ne!(receipt.feedback.snapshot.native_owner(), 0);
            }
            return None;
        }
        if retimed {
            if exact_pts_boundary {
                runtime
                    .install_timeline_render_cache_for_test(
                        mondrian_render_cache::TimelineRenderCacheConfig::new(
                            directory.path().join("retimed-preview-cache"),
                            1024 * 1024,
                            1024 * 1024,
                            2,
                        )
                        .unwrap(),
                    )
                    .unwrap();
            }
            // Author the curve while its keys are visible, then preserve that
            // Clip-local animation through the public trim/move operations.
            place_trimmed_time_blur_clip(&mut state, clip_id);
            qualify_time_blur_retime(runtime, &mut state, &sources, clip_id, exact_pts_boundary);
            return None;
        }
        let author_before =
            serde_json::to_value(state.active_sequence().unwrap().find_clip(clip_id).unwrap())
                .unwrap();
        if case == TimeBlurNleCase::CancelAndRecover {
            current_replaces_ticketless_time_blur_source_wait(runtime, &mut state);
            for (frame, destination) in [(2, 4), (4, 2), (2, 4)] {
                cancel_temporal_source_wait(
                    runtime,
                    &mut state,
                    &kind,
                    frame,
                    destination,
                    |state| {
                        verify_time_blur_frame(
                            runtime,
                            state,
                            &sources,
                            destination,
                            &[-2, -1, 0, 1],
                        );
                    },
                );
            }
        }
        let mut previous = None;
        for frame in [2, 4, 2] {
            let feedback = verify_time_blur_frame(runtime, &mut state, &sources, frame, offsets);
            let receipt = feedback.iter().next().unwrap();
            let identity = (
                receipt.feedback.owner,
                receipt.feedback.origin,
                receipt.feedback.snapshot.native_owner(),
            );
            assert_ne!(identity.2, 0);
            if let Some((owner, invocation)) = previous
                && owner == identity
            {
                assert!(receipt.feedback.snapshot.invocation() > invocation);
            }
            previous = Some((identity, receipt.feedback.snapshot.invocation()));
            assert_eq!(
                serde_json::to_value(state.active_sequence().unwrap().find_clip(clip_id).unwrap())
                    .unwrap(),
                author_before
            );
        }
        if !history {
            return None;
        }
        let shutter_label =
            &description.parameters.iter().find(|p| p.name == "shutter").unwrap().label;
        let shutter = effect
            .properties
            .iter()
            .find(|(_, p)| p.descriptor.display_name == *shutter_label)
            .unwrap()
            .1
            .address();
        state
            .dispatch_action(
                ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(
                    Box::new(VisualEffectSetParameterValuePayload {
                        clip_id,
                        effect_id: effect.id,
                        write: ParameterValueWrite::Value {
                            parameter: shutter,
                            value: PropertyValue::Double(0.0),
                        },
                    }),
                ))
                .into_external_action(),
            )
            .unwrap();
        verify_time_blur_frame(runtime, &mut state, &sources, 4, &[0]);
        assert!(state.undo_timeline().unwrap());
        verify_time_blur_frame(runtime, &mut state, &sources, 4, &[-2, -1, 0, 1]);
        assert!(state.redo_timeline().unwrap());
        verify_time_blur_frame(runtime, &mut state, &sources, 4, &[0]);
        assert!(state.undo_timeline().unwrap());
        let feedback = verify_time_blur_frame(runtime, &mut state, &sources, 4, &[-2, -1, 0, 1]);
        let owner = feedback.iter().next().unwrap().feedback.owner;
        let authored =
            serde_json::to_value(state.active_sequence().unwrap().find_clip(clip_id).unwrap())
                .unwrap();
        assert_eq!(
            authored, author_before,
            "undo returns to exact authored Clip state"
        );
        let saved_path = directory.path().join("saved.mdp");
        state.save_project_file_as(saved_path.clone()).unwrap();
        Some((saved_path, authored, owner))
    });
    if case == TimeBlurNleCase::TimedPlayback {
        qualify_temporal_playback(&mut state, &kind, i64::from(source_frames) - 1);
    }
    if let Some(quality) = playback_measurement {
        run_temporal_playback(
            &mut state,
            &kind,
            i64::from(source_frames) - 1,
            Some(("wet", quality)),
        );
    }
    if let Some((saved_path, authored, old_owner)) = saved {
        state.close_project().unwrap();
        drop(state);
        let installed = mondrian_effects::effect_definition(&kind).unwrap();
        let mut reopened = AppState::new();
        pin_standard_execution_resources(&mut reopened);
        let preferences =
            crate::app_ui::preferences_store::load_app_ui_preferences_from(&preferences_path);
        assert_eq!(preferences.installed_openfx_bundles.len(), 1);
        let generation = reopened.project_author_generation();
        reopened.schedule_openfx_catalog_restore(preferences.installed_openfx_bundles);
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            reopened.poll_openfx_catalog();
            if let Some(current) = mondrian_effects::effect_definition(&kind)
                && !Arc::ptr_eq(&current, &installed)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "catalog restore did not publish a fresh definition"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(reopened.take_completed_openfx_installs().is_empty());
        assert_eq!(reopened.project_author_generation(), generation);
        reopened.open_project_file(saved_path).unwrap();
        assert_eq!(
            serde_json::to_value(reopened.active_sequence().unwrap().find_clip(clip_id).unwrap())
                .unwrap(),
            authored
        );
        with_preview_runtime(|runtime| {
            for frame in [2, 4, 2] {
                let feedback = verify_time_blur_frame(
                    runtime,
                    &mut reopened,
                    &sources,
                    frame,
                    &[-2, -1, 0, 1],
                );
                assert_ne!(
                    feedback.iter().next().unwrap().feedback.owner,
                    old_owner,
                    "reopened processing must use a fresh bank owner"
                );
                assert_eq!(
                    serde_json::to_value(
                        reopened.active_sequence().unwrap().find_clip(clip_id).unwrap()
                    )
                    .unwrap(),
                    authored
                );
            }
        });
        reopened.close_project().unwrap();
    }
}
