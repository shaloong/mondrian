//! Two native levels, with effect-free physical samples and independent General algebra.
use super::*;
use mondrian_renderer::*;
use std::collections::{BTreeSet, HashSet};

fn child_times() -> BTreeSet<i64> {
    FRAMES
        .into_iter()
        .flat_map(|frame| [frame * 4, frame * 4 + 2, frame * 4 - 1])
        .map(child_frame)
        .collect()
}

fn plain_child(state: &AppState, child: SequenceId, clip: ClipId) -> Sequence {
    let mut plain = state.sequence_by_id(child).unwrap().clone();
    strip_fixture_effects(plain.find_clip_mut(clip).unwrap());
    plain
}

fn raw_sources(state: &AppState, child: SequenceId, clip: ClipId) -> BTreeMap<i64, CpuColorFrame> {
    let mut plain = plain_child(state, child, clip);
    plain.settings.frame_rate = Rational::new(CHILD_RATE.num * 4, CHILD_RATE.den);
    plain.settings.resolution = Resolution { width: MEDIA[0], height: MEDIA[1] };
    // This reference ends before Clip placement/opacity, as the native input does.
    // Only an isolated export snapshot is changed, never the actual author state.
    plain.video_tracks[0].clips[0].transform = mondrian_timeline::clip::Transform2D::identity();
    let times: BTreeSet<_> = child_times()
        .into_iter()
        .flat_map(|frame| [frame * 4, frame * 4 + 2, frame * 4 - 1])
        .collect();
    let snapshot = crate::app::exporting::capture_timeline_export_snapshot(
        state,
        plain,
        vec![],
        mondrian_export::preset::TimelineExportRange::WorkArea {
            start_frame: 0,
            end_frame_exclusive: times.last().unwrap() + 1,
        },
        false,
    )
    .unwrap();
    times
        .into_iter()
        .map(|tick| {
            let frame = mondrian_export::queue::export_visual_frame_validation(
                &snapshot,
                tick,
                Resolution { width: MEDIA[0], height: MEDIA[1] },
            )
            .unwrap()
            .working_frame;
            assert_eq!([frame.descriptor().width, frame.descriptor().height], MEDIA);
            (tick, frame)
        })
        .collect()
}

fn child_references(
    state: &AppState,
    child: SequenceId,
    clip: ClipId,
    authored: f64,
    raw: &BTreeMap<i64, CpuColorFrame>,
) -> BTreeMap<i64, CpuColorFrame> {
    let plain = plain_child(state, child, clip);
    let program = PreparedVisualProgram::prepare(&plain).unwrap();
    let color = plain
        .settings
        .root_program_color_context(state.project_color_environment())
        .unwrap();
    child_times()
        .into_iter()
        .map(|frame| {
            let inputs =
                [frame * 4, frame * 4 + 2, frame * 4 - 1].map(|tick| raw[&tick].rgba_f32());
            let mut output = inputs[0].clone();
            output.alpha = ColorFrameAlpha::StraightFloat;
            for (index, pixel) in output.data.iter_mut().enumerate() {
                let samples = inputs.each_ref().map(|input| {
                    convert_alpha_sample(
                        input.data[index],
                        input.alpha,
                        ColorFrameAlpha::StraightFloat,
                    )
                    .unwrap()
                });
                for lane in 0..3 {
                    pixel[lane] =
                        (samples[0][lane] + 2. * samples[1][lane] + 3. * samples[2][lane])
                            * (1. + authored) as f32;
                }
                pixel[3] = 0.6;
            }
            let output = CpuColorFrame::working(output);
            let plan = evaluate_prepared_visual_program(
                &program,
                TimelineEvaluationRequest::export(FramePosition::new(frame, plain.time_base())),
            )
            .unwrap();
            let [TimelineRenderPlanElement::Media(media)] = plan.elements.as_slice() else {
                panic!("one real child Media Clip");
            };
            let extent = Resolution { width: MEDIA[0], height: MEDIA[1] };
            let transform = project_affine_to_sampled_extents(
                media.transform,
                extent,
                extent,
                CHILD_CANVAS,
                CHILD_CANVAS,
            )
            .unwrap();
            let composed = composite_timeline_elements_color_frame(
                CHILD_CANVAS.width,
                CHILD_CANVAS.height,
                &[TimelineCompositeElement::Media(TimelineMediaLayer {
                    frame: &output,
                    opacity: media.opacity,
                    blend_mode: media.blend_mode,
                    transform,
                    effect_graph: media.effect_graph.clone(),
                    frame_seed: media.frame_seed,
                    processor_input_plan: None,
                })],
                TimelineCompositeOptions::default(),
                TimelineEffectColorRuntime::new(
                    color.engine(),
                    color.working_color_space(),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                ),
                &mut TimelineCompositeScratch::default(),
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
            (frame, composed)
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn verify_pair(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    clip: ClipId,
    parent: EffectId,
    child: EffectId,
    authored: f64,
    sources: &BTreeMap<i64, CpuColorFrame>,
    lifecycles: &mut Lifecycles,
) {
    let before = serde_json::to_value(state.export_sequences_snapshot()).unwrap();
    let snapshot = super::super::snapshot(state);
    for frame in FRAMES {
        let expected = reference(state, clip, frame, authored, sources);
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let (preview, feedback) = acquire_working(runtime, state, frame);
        assert_eq!(
            [preview.descriptor().width, preview.descriptor().height],
            CANVAS
        );
        assert_eq!(preview.rgba_f32().sampling, expected.rgba_f32().sampling);
        assert_eq!(
            preview.rgba_f32().color_space,
            expected.rgba_f32().color_space
        );
        let expected_alpha = expected.descriptor().alpha;
        for (index, (actual, expected)) in
            preview.rgba_f32().data.iter().zip(&expected.rgba_f32().data).enumerate()
        {
            let actual = associated_sample(*actual, preview.descriptor().alpha);
            let expected = associated_sample(*expected, expected_alpha);
            for lane in 0..4 {
                assert!(
                    (actual[lane] - expected[lane]).abs() < 2e-5,
                    "native child frame={frame},pixel={index},lane={lane}: {actual:?} != {expected:?}"
                );
            }
        }
        let exported = mondrian_export::queue::export_visual_frame_validation(
            &snapshot,
            frame,
            state.active_sequence().unwrap().settings.resolution,
        )
        .unwrap();
        assert_eq!(
            preview, exported.working_frame,
            "two native levels in original Preview/Export"
        );
        let identities: HashSet<_> =
            feedback.iter().map(|receipt| receipt.occurrence_id()).collect();
        assert_eq!(identities, HashSet::from([parent.into(), child.into()]));
        for receipt in feedback.iter() {
            let extent = if receipt.occurrence_id() == parent.into() {
                [CHILD_CANVAS.width, CHILD_CANVAS.height]
            } else {
                MEDIA
            };
            assert_eq!(
                [receipt.preparation.width, receipt.preparation.height],
                extent
            );
            lifecycles.observe(receipt);
        }
        assert_eq!(
            serde_json::to_value(state.export_sequences_snapshot()).unwrap(),
            before
        );
    }
    lifecycles.publish(runtime);
}

#[test]
#[ignore = "requires GeneralProbe upstream, matching normal Product/FFmpeg/OCIO; two real native levels"]
fn general_upstream_nested_native_child_preserves_pixels_feedback_and_author_state() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification(
        "general_upstream_nested_native_child_preserves_pixels_feedback_and_author_state",
    );
    let NestedFixture {
        mut state,
        clip,
        child,
        source_clip,
        id,
        parameter,
        directory,
        ..
    } = fixture();
    let parent_sequence = state.active_sequence().unwrap().id;
    let kind = effect(&state, clip, id).effect_type;
    state.switch_active_sequence(child).unwrap();
    let (child_id, child_parameter) = connect_general_fixture(&mut state, source_clip, kind);
    set_value(&mut state, source_clip, child_id, &child_parameter, 0.25);
    state.switch_active_sequence(parent_sequence).unwrap();
    let raw = raw_sources(&state, child, source_clip);
    let initial = child_references(&state, child, source_clip, 0.25, &raw);
    let (owners, changed) = with_preview_runtime(|runtime| {
        let mut lives = Lifecycles { phase: "nested_native_live", ..Default::default() };
        verify_pair(
            runtime, &mut state, clip, id, child_id, 0.5, &initial, &mut lives,
        );
        state.switch_active_sequence(child).unwrap();
        set_value(&mut state, source_clip, child_id, &child_parameter, 0.875);
        state.switch_active_sequence(parent_sequence).unwrap();
        let changed = child_references(&state, child, source_clip, 0.875, &raw);
        assert_ne!(
            initial, changed,
            "inner author parameter changes actual entering values"
        );
        verify_pair(
            runtime, &mut state, clip, id, child_id, 0.5, &changed, &mut lives,
        );
        state.switch_active_sequence(child).unwrap();
        assert!(state.undo_timeline().unwrap());
        state.switch_active_sequence(parent_sequence).unwrap();
        verify_pair(
            runtime, &mut state, clip, id, child_id, 0.5, &initial, &mut lives,
        );
        state.switch_active_sequence(child).unwrap();
        assert!(state.redo_timeline().unwrap());
        state.switch_active_sequence(parent_sequence).unwrap();
        verify_pair(
            runtime, &mut state, clip, id, child_id, 0.5, &changed, &mut lives,
        );
        set_value(&mut state, clip, id, &parameter, 0.625);
        verify_pair(
            runtime, &mut state, clip, id, child_id, 0.625, &changed, &mut lives,
        );
        (lives.owners, changed)
    });
    let before = serde_json::to_value(state.export_sequences_snapshot()).unwrap();
    let saved = directory.path().join("native-child-reopened.mdp");
    state.save_project_file_as(saved.clone()).unwrap();
    state.close_project().unwrap();
    drop(state);
    let mut reopened = AppState::new();
    pin_standard_execution_resources(&mut reopened);
    reopened.open_project_file(saved).unwrap();
    assert_eq!(reopened.active_sequence().unwrap().id, parent_sequence);
    assert_eq!(
        serde_json::to_value(reopened.export_sequences_snapshot()).unwrap(),
        before
    );
    with_preview_runtime(|runtime| {
        let mut lives = Lifecycles {
            phase: "nested_native_reopened",
            ..Default::default()
        };
        verify_pair(
            runtime,
            &mut reopened,
            clip,
            id,
            child_id,
            0.625,
            &changed,
            &mut lives,
        );
        assert!(lives.owners.keys().all(|owner| !owners.contains_key(owner)));
    });
    reopened.close_project().unwrap();
}

/// Current child DSP belongs to the original asynchronous Timeline preparation,
/// before the root CPU-composition task exists. Observe that owned phase rather
/// than waiting for a Ready evaluation or submitting a second execution path.
fn await_prepared_child_render(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    frame: i64,
    gate: &NativeRenderGate,
) -> (
    FrameEvaluationKey,
    crate::app::preview_visual_execution_task::VisualExecutionTaskKey,
    [u8; 36],
) {
    state.seek(frame).unwrap();
    runtime.synchronize_transport_intent(state.preview_transport_intent());
    let snapshot = state.preview_execution_snapshot(Instant::now());
    let sequence = state.active_sequence().unwrap();
    let target = sequence.settings.resolution;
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
        runtime_scale: snapshot.transport().runtime_scale(),
        raster_requirement: PreviewRasterRequirement::Viewer,
        display_color_space: ColorSpace::Srgb,
        display_contract_identity: None,
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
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
            FrameResolutionOutcome::Pending(
                crate::app::preview_timeline_execution::PreviewTimelinePendingDependency::Execution {
                    key: work,
                },
            ) => {
                if let Some(owner) = gate.take_entry() {
                    assert!(runtime.cpu_fallback_in_flight.borrow().is_none());
                    assert!(!runtime.visual_ready.borrow().contains_key(&work));
                    assert!(!runtime.visual_failures.borrow().contains_key(&work));
                    return (key, work, owner);
                }
            }
            FrameResolutionOutcome::Pending(_) => {}
            FrameResolutionOutcome::Unavailable(reason) => {
                panic!("child Render preparation: {}", reason.detail());
            }
            FrameResolutionOutcome::Ready(_) | FrameResolutionOutcome::Empty => {
                panic!("child preparation completed before the native Render witness");
            }
        }
        assert!(
            Instant::now() < deadline,
            "child preparation Render entry never arrived"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore = "requires GeneralProbe render gate, matching normal Product/FFmpeg/OCIO; native child DSP"]
fn general_upstream_nested_seek_aborts_native_child_render_with_live_images() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification("general_upstream_nested_seek_aborts_native_child_render_with_live_images");
    let NestedFixture {
        mut state,
        clip,
        child,
        source_clip,
        id,
        parameter,
        directory: _directory,
        ..
    } = fixture();
    let parent_sequence = state.active_sequence().unwrap().id;
    let kind = effect(&state, clip, id).effect_type;
    let parent_value = 0.625;
    set_value(&mut state, clip, id, &parameter, parent_value);
    state.switch_active_sequence(child).unwrap();
    let (child_id, child_parameter) =
        connect_general_fixture(&mut state, source_clip, kind.clone());
    state.switch_active_sequence(parent_sequence).unwrap();
    let raw = raw_sources(&state, child, source_clip);
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let mut lives = Lifecycles {
            phase: "nested_native_child_render_recovery",
            ..Default::default()
        };
        for (frame, child_value) in [(FRAMES[2], 0.125), (FRAMES[1], 0.375), (FRAMES[2], 0.875)] {
            state.switch_active_sequence(child).unwrap();
            set_value(
                &mut state,
                source_clip,
                child_id,
                &child_parameter,
                child_value,
            );
            state.switch_active_sequence(parent_sequence).unwrap();
            let sources = child_references(&state, child, source_clip, child_value, &raw);
            let authored = serde_json::to_value(state.export_sequences_snapshot()).unwrap();
            // A distinct real child value and the child's own covering-frame
            // cell keep the parent or an older invocation from opening this
            // gate. Entry is inside child Render with all its image leases live.
            assert_ne!(child_value, parent_value);
            let gate = NativeRenderGate::arm(child_frame(frame * 4), child_value);
            let (evaluation, work, owner) =
                await_prepared_child_render(runtime, &mut state, frame, &gate);
            let old_epoch = state.preview_transport_intent().epoch();
            let old_cancel = runtime.execution.borrow().generation_cancellation();
            assert!(!old_cancel.is_canceled());
            state.seek(FRAMES[0]).unwrap();
            runtime.synchronize_transport_intent(state.preview_transport_intent());
            assert_ne!(state.preview_transport_intent().epoch(), old_epoch);
            assert!(old_cancel.is_canceled());
            assert!(runtime
                .evaluation_working_set
                .borrow_mut()
                .take_preparation(evaluation)
                .is_none());
            assert!(runtime.pending_processor_sources.borrow().is_empty());
            assert!(runtime.cpu_fallback_in_flight.borrow().is_none());
            let clear = runtime
                .poll_playback_work(None, state.preview_transport_intent())
                .processor_feedback
                .expect("Seek retires the prepared child feedback scope");
            assert!(clear.feedback.is_empty());
            assert_eq!(clear.scope.key, None);
            assert_eq!(clear.scope.epoch, state.preview_transport_intent().epoch());
            assert_eq!(
                clear.scope.generation,
                runtime.execution.borrow().generation()
            );
            gate.await_abort(owner);
            verify_pair(
                runtime,
                &mut state,
                clip,
                id,
                child_id,
                parent_value,
                &sources,
                &mut lives,
            );
            // A fresh evaluation may legitimately have the same content key;
            // the canceled execution attempt must never publish its completion.
            assert!(!runtime.visual_ready.borrow().contains_key(&work));
            assert!(!runtime.visual_failures.borrow().contains_key(&work));
            assert!(runtime.pending_processor_sources.borrow().is_empty());
            assert!(runtime.cpu_fallback_failure.borrow().is_none());
            assert!(
                !mondrian_effects::effect_extension_runtime_status(&kind.key()).unwrap().disabled
            );
            assert_eq!(
                serde_json::to_value(state.export_sequences_snapshot()).unwrap(),
                authored
            );
        }
    });
    state.close_project().unwrap();
}

#[test]
#[ignore = "requires GeneralProbe render gate, matching normal Product/FFmpeg/OCIO; deferred child DSP"]
fn general_upstream_nested_seek_aborts_deferred_historical_child_render() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification("general_upstream_nested_seek_aborts_deferred_historical_child_render");
    let NestedFixture {
        mut state,
        clip,
        child,
        source_clip,
        id,
        parameter,
        directory: _directory,
        ..
    } = fixture();
    let parent_sequence = state.active_sequence().unwrap().id;
    let kind = effect(&state, clip, id).effect_type;
    let parent_value = 0.625;
    set_value(&mut state, clip, id, &parameter, parent_value);
    state.switch_active_sequence(child).unwrap();
    let (child_id, child_parameter) =
        connect_general_fixture(&mut state, source_clip, kind.clone());
    state.switch_active_sequence(parent_sequence).unwrap();
    let raw = raw_sources(&state, child, source_clip);

    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let mut lives = Lifecycles {
            phase: "nested_historical_child_render_recovery",
            ..Default::default()
        };
        for (frame, quarter_offset, child_value) in [
            (FRAMES[1], -1, 0.125),
            (FRAMES[2], 2, 0.375),
            (FRAMES[1], -1, 0.875),
        ] {
            state.switch_active_sequence(child).unwrap();
            set_value(
                &mut state,
                source_clip,
                child_id,
                &child_parameter,
                child_value,
            );
            state.switch_active_sequence(parent_sequence).unwrap();
            let authored = serde_json::to_value(state.export_sequences_snapshot()).unwrap();
            let sources = child_references(&state, child, source_clip, child_value, &raw);

            // B at t+.5 and C at t-.25 can map to another child frame. Gate
            // that exact cell so the current child preparation and the outer
            // native Render cannot satisfy the witness.
            let current = child_frame(frame * 4);
            let historical = child_frame(frame * 4 + quarter_offset);
            assert_ne!(historical, current);
            assert_ne!(child_value, parent_value);
            let gate = NativeRenderGate::arm(historical, child_value);
            let owner = std::cell::Cell::new(None);
            cancel_working_invocation(
                runtime,
                &mut state,
                &kind,
                frame,
                FRAMES[0],
                |runtime, state| owner.set(Some(gate.await_entry(runtime, state))),
                |state| {
                    gate.await_abort(owner.get().unwrap());
                    verify_pair(
                        runtime,
                        state,
                        clip,
                        id,
                        child_id,
                        parent_value,
                        &sources,
                        &mut lives,
                    );
                },
            );
            assert_eq!(
                serde_json::to_value(state.export_sequences_snapshot()).unwrap(),
                authored
            );
        }
    });
    state.close_project().unwrap();
}
