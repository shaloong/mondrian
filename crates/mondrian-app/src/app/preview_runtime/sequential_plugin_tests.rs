use super::*;
use crate::app::exporting::{capture_timeline_export_snapshot, TimelineExportRequest};
use crate::openfx_host::OpenFxContext;
use mondrian_export::{
    preset::{
        ExportColorTarget, ExportOutputPolicy, ExportParameter, ExportPreset, TimelineExportRange,
    },
    queue::{export_visual_frame_validation, ExportPublicationState, JobStatus},
};
use mondrian_timeline::sequence::SequenceSettings;

#[test]
#[ignore = "requires normal Product and the OpenFX SessionProbe"]
fn single_instance_export_waits_for_idle_preview_owner() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::single_instance_export_waits_for_idle_preview_owner";
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "single_instance")],
    ) {
        return;
    }
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();
    let directory = tempfile::tempdir().unwrap();
    let (mut state, _, _) = single_instance_project(directory.path());

    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let (preview, feedback) = acquire_working(runtime, &mut state, 0);
        assert_eq!(feedback.len(), 1);
        let preview_owner = feedback.iter().next().unwrap().feedback.owner;
        let export = export_visual_frame_validation(
            &export_snapshot(&state),
            0,
            state.active_sequence().unwrap().settings.resolution,
        )
        .expect("Export must acquire the single-instance class after idle Preview");
        assert_eq!(export.working_frame, preview);
        let (resumed, feedback) = acquire_working(runtime, &mut state, 1);
        assert_eq!(resumed, preview);
        assert_eq!(feedback.len(), 1);
        assert_ne!(
            feedback.iter().next().unwrap().feedback.owner,
            preview_owner
        );
    });
}

fn single_instance_project(
    directory: &std::path::Path,
) -> (
    AppState,
    std::path::PathBuf,
    crate::openfx_adapter::OpenFxBinaryInspection,
) {
    let binary =
        std::path::PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").unwrap());
    let helper = crate::app::packaged_worker::discover_openfx_worker().unwrap();
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("uk.co.thefoundry.BasicGainPlugin").unwrap();
    let kind = mondrian_effects::EffectType::External(
        crate::openfx_effect::definition_key_for_plugin(&inspection, plugin, OpenFxContext::Filter)
            .unwrap(),
    );
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.join("single-instance.mdp"),
            "Single instance export",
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
        &directory.join("preferences.json"),
        OpenFxContext::Filter,
    );
    let effect_id = state.add_effect_to_clip(clip, kind).unwrap();
    let parameter = state
        .active_sequence()
        .unwrap()
        .find_clip(clip)
        .unwrap()
        .effects
        .iter()
        .find(|effect| effect.id == effect_id)
        .unwrap()
        .properties
        .iter()
        .find(|(_, value)| value.descriptor.display_name == "scale")
        .unwrap()
        .1
        .address();
    state
        .dispatch_action(
            ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(Box::new(
                VisualEffectSetParameterValuePayload {
                    clip_id: clip,
                    effect_id,
                    write: ParameterValueWrite::Value {
                        parameter,
                        value: PropertyValue::Double(2.0),
                    },
                },
            )))
            .into_external_action(),
        )
        .unwrap();

    (state, helper, inspection)
}

#[test]
#[ignore = "requires normal Product and the OpenFX SessionProbe"]
fn single_instance_contention_does_not_disable_the_project_effect() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::single_instance_contention_does_not_disable_the_project_effect";
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "single_instance")],
    ) {
        return;
    }
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();
    let directory = tempfile::tempdir().unwrap();
    let (mut state, helper, inspection) = single_instance_project(directory.path());
    let key = state.active_sequence().unwrap().video_tracks[0].clips[0].effects[0]
        .effect_type
        .key();
    let status = || mondrian_effects::effect_extension_runtime_status(&key).unwrap();
    let before = status();
    let snapshot = export_snapshot(&state);
    let resolution = state.active_sequence().unwrap().settings.resolution;
    let export = || export_visual_frame_validation(&snapshot, 0, resolution);
    let original = export().unwrap().working_frame;
    let (mut holder, timing, input) = prepare_single_instance_holder(&helper, &inspection);
    let render = |holder: &mut crate::openfx_host::OpenFxFilterSession| {
        holder
            .render(
                &timing,
                &std::collections::BTreeMap::new(),
                &input,
                &mut || Ok(()),
            )
            .unwrap()
    };
    let holder_pixels = render(&mut holder);
    assert!(
        export().is_err(),
        "a non-revocable class must refuse another owner"
    );
    // A frozen Export can still render on retry. Check the live definition's
    // failure record independently of the frozen working-frame result.
    assert_eq!(
        status(),
        before,
        "Export recorded a failure against the healthy definition"
    );
    assert_eq!(render(&mut holder).pixels(), holder_pixels.pixels());
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let evaluation = schedule_working(runtime, &mut state, 1, None);
        let deadline = Instant::now() + Duration::from_secs(10);
        let watch = runtime.work_watch();
        loop {
            let observed = watch.revision();
            runtime.poll_playback_work(None, state.preview_transport_intent());
            if runtime.cpu_fallback_failure.borrow().is_some() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Preview did not observe active contention"
            );
            watch.wait_for_change(observed, deadline.saturating_duration_since(Instant::now()));
        }
        assert_eq!(
            status(),
            before,
            "Preview recorded a failure against the healthy definition"
        );
        let waiting = runtime
            .cpu_fallback_failure
            .borrow()
            .as_ref()
            .unwrap()
            .1
            .native_wait
            .clone()
            .expect("Preview tracks the exact exclusive class");
        assert!(!waiting.is_ready());
        let observed = watch.revision();
        holder.shutdown().unwrap();
        assert!(
            waiting.is_ready(),
            "class exit must release the waiting frame"
        );
        assert_ne!(
            watch.wait_for_change(observed, Duration::from_secs(2)),
            observed,
            "class release must wake the original Preview scheduler",
        );
        runtime.poll_playback_work(None, state.preview_transport_intent());
        // Reuse the same immutable evaluation and transport without seeking
        // or editing. The class release must make this same frame schedulable.
        schedule_working_evaluation(runtime, &state, &evaluation);
        let snapshot = state.preview_execution_snapshot(Instant::now());
        let (preview, feedback, _) = await_working_with_preparation_feedback(runtime, &snapshot);
        assert_eq!(preview, original);
        assert_eq!(feedback.len(), 1);
        assert_eq!(status(), before);
    });
    let recovered = export().expect("the same effect must render after native contention clears");
    assert_eq!(recovered.working_frame, original);
}

fn prepare_single_instance_holder(
    helper: &std::path::Path,
    inspection: &crate::openfx_adapter::OpenFxBinaryInspection,
) -> (
    crate::openfx_host::OpenFxFilterSession,
    crate::openfx_host::OpenFxRenderTiming,
    mondrian_effects::EffectFloatFrame,
) {
    use crate::openfx_host::{OpenFxFilterSession, OpenFxRenderTiming};
    use mondrian_effects::{
        EffectColorDomain, EffectFloatFrame, EffectFrameExtent, EffectProjectGeometry,
        EffectValueFormat, EffectWorkingPrecision,
    };

    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightCoverage,
    );
    let extent = EffectFrameExtent::new(2, 1);
    let input = EffectFloatFrame::from_pixels(
        extent,
        format,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        vec![[0.25, 0.5, 0.125, 1.0]; 2],
    )
    .unwrap();
    let holder = OpenFxFilterSession::prepare(
        helper,
        inspection,
        "uk.co.thefoundry.BasicGainPlugin",
        2,
        1,
        format,
        EffectProjectGeometry::new(2, 1, mondrian_core::SampleAspectRatio::SQUARE).unwrap(),
        &mut || Ok(()),
    )
    .unwrap();
    let timing = OpenFxRenderTiming {
        frame: 0.0,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 1.0,
    };
    (holder, timing, input)
}

#[test]
#[ignore = "requires normal Product and the OpenFX SessionProbe"]
fn nested_visual_preview_retries_after_single_instance_release() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::nested_visual_preview_retries_after_single_instance_release";
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        TEST,
        &[("MONDRIAN_OPENFX_SESSION_PROBE_MODE", "single_instance")],
    ) {
        return;
    }
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();
    let directory = tempfile::tempdir().unwrap();
    let (mut state, helper, inspection) = single_instance_project(directory.path());
    let child = state.active_sequence_id().unwrap();
    let settings = state.active_sequence().unwrap().settings.clone();
    let parent = state.new_sequence("Nested singleton").unwrap();
    state
        .update_sequence_identity_and_settings(parent, "Nested singleton", settings)
        .unwrap();
    state.switch_active_sequence(parent).unwrap();
    state
        .commit_active_sequence_edit("Place singleton child", |sequence| {
            let clock = sequence.time_base();
            let placement = Clip::new_nested_sequence(child, tt(0, clock), tt(4, clock), None)?;
            sequence.video_tracks[0].add_clip(placement)?;
            Ok(())
        })
        .unwrap();
    state.seek(1).unwrap();

    let export_snapshot = export_snapshot(&state);
    let resolution = state.active_sequence().unwrap().settings.resolution;
    let export = || export_visual_frame_validation(&export_snapshot, 1, resolution);
    let export_reference = export().unwrap().working_frame;
    let raster = |runtime: &PreviewProductionRuntime<()>| {
        let deadline = Instant::now() + Duration::from_secs(10);
        let watch = runtime.work_watch();
        loop {
            let observed = watch.revision();
            runtime.poll_playback_work(None, state.preview_transport_intent());
            match execute_preview_presentation_for_test_app(runtime, &state) {
                PreviewPresentationState::Ready(frame) => {
                    let PreviewPresentationContent::Raster(raster) = frame.into_value() else {
                        panic!("expected nested CPU raster");
                    };
                    break raster;
                }
                PreviewPresentationState::Loading | PreviewPresentationState::Stale(_) => {}
                other => panic!("nested Preview failed: {other:?}"),
            }
            assert!(Instant::now() < deadline, "nested Preview did not settle");
            watch.wait_for_change(observed, deadline.saturating_duration_since(Instant::now()));
        }
    };
    let reference = with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let raster = raster(runtime);
        assert!(
            crate::openfx_host::class_has_live_instance("uk.co.thefoundry.BasicGainPlugin"),
            "nested Preview must still own a native instance before Export asks for the class"
        );
        let exported = export().expect("the idle visual worker must wake and relinquish the class");
        assert_eq!(exported.working_frame, export_reference);
        assert!(!crate::openfx_host::class_has_live_instance(
            "uk.co.thefoundry.BasicGainPlugin"
        ));
        raster
    });
    let (mut holder, timing, input) = prepare_single_instance_holder(&helper, &inspection);
    holder
        .render(
            &timing,
            &std::collections::BTreeMap::new(),
            &input,
            &mut || Ok(()),
        )
        .unwrap();
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let deadline = Instant::now() + Duration::from_secs(10);
        let watch = runtime.work_watch();
        let (key, waiting) = loop {
            let observed = watch.revision();
            runtime.poll_playback_work(None, state.preview_transport_intent());
            if let Some(wait) =
                runtime.visual_failures.borrow().iter().find_map(|(key, failure)| {
                    failure.native_wait.as_ref().map(|wait| (*key, wait.clone()))
                })
            {
                break wait;
            }
            match execute_preview_presentation_for_test_app(runtime, &state) {
                PreviewPresentationState::Loading | PreviewPresentationState::Stale(_) => {}
                other => panic!("expected a waiting visual attempt: {other:?}"),
            }
            assert!(
                Instant::now() < deadline,
                "visual work never reported native contention"
            );
            watch.wait_for_change(observed, deadline.saturating_duration_since(Instant::now()));
        };
        assert!(!waiting.is_ready());
        for _ in 0..3 {
            assert!(matches!(
                execute_preview_presentation_for_test_app(runtime, &state),
                PreviewPresentationState::Loading | PreviewPresentationState::Stale(_)
            ));
            assert!(Arc::ptr_eq(
                runtime
                    .visual_failures
                    .borrow()
                    .get(&key)
                    .unwrap()
                    .native_wait
                    .as_ref()
                    .unwrap(),
                &waiting,
            ));
        }
        let observed = watch.revision();
        holder.shutdown().unwrap();
        assert!(waiting.is_ready());
        assert_ne!(
            watch.wait_for_change(observed, Duration::from_secs(2)),
            observed
        );
        let recovered = raster(runtime);
        assert_eq!(
            (recovered.width, recovered.height, recovered.color_space),
            (reference.width, reference.height, reference.color_space)
        );
        assert_eq!(recovered.rgba, reference.rgba);
    });
}

#[test]
#[ignore = "requires the normal Product and the owned OpenFX SessionProbe"]
fn required_openfx_scrub_publishes_only_current_approximation() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_scrub_publishes_only_current_approximation";
    verify_required_openfx_scrub(TEST, false);
}

#[test]
#[ignore = "requires the normal Product and the owned OpenFX SessionProbe"]
fn required_openfx_scrub_presents_current_nested_approximation() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_scrub_presents_current_nested_approximation";
    verify_required_openfx_scrub(TEST, true);
}

fn verify_required_openfx_scrub(test: &str, nested: bool) {
    use crate::app::product_action::{
        TimelineProductAction, TimelineSeekPayload, TimelineSeekSource,
    };
    use mondrian_playback::FramePresentationQuality;

    const ENDS: &str = "MONDRIAN_OPENFX_ORDERED_ENDS";
    let parent_receipt;
    let receipt = match std::env::var_os(ENDS) {
        Some(path) => std::path::PathBuf::from(path),
        None => {
            parent_receipt = tempfile::tempdir().unwrap();
            parent_receipt.path().join("interactive-ends")
        }
    };
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        test,
        &[
            (
                "MONDRIAN_OPENFX_SESSION_PROBE_MODE",
                "interactive_sequential",
            ),
            ("MONDRIAN_OPENFX_INTERACTIVE_REFUSE_FRAME", "1"),
            (ENDS, receipt.to_str().unwrap()),
        ],
    ) {
        return;
    }

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();
    let binary =
        std::path::PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").unwrap());
    let helper = crate::app::packaged_worker::discover_openfx_worker().unwrap();
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("uk.co.thefoundry.BasicGainPlugin").unwrap();
    let kind = mondrian_effects::EffectType::External(
        crate::openfx_effect::definition_key_for_plugin(&inspection, plugin, OpenFxContext::Filter)
            .unwrap(),
    );
    let directory = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.path().join("scrub.mdp"),
            "Interactive effect",
            SequenceSettings::MIN_WIDTH,
            SequenceSettings::MIN_HEIGHT,
            Rational::FPS_24,
        )
        .unwrap();
    let start = 5;
    let root = state.active_sequence_id().unwrap();
    let child = if nested {
        let settings = state.active_sequence().unwrap().settings.clone();
        let child = state.new_sequence("Interactive child").unwrap();
        state
            .update_sequence_identity_and_settings(child, "Interactive child", settings)
            .unwrap();
        Some(child)
    } else {
        None
    };
    let clip = state
        .commit_active_sequence_edit("Add Source", |sequence| {
            let clock = sequence.time_base();
            sequence.settings.preview.cache_enabled = true;
            let clip = Clip::new_solid_color(
                AssetId::new(),
                Color::from_hex(0x7592AA),
                tt(start, clock),
                tt(4, clock),
            )?;
            let id = clip.id;
            sequence.video_tracks[0].add_clip(clip)?;
            Ok(id)
        })
        .unwrap();
    if let Some(child) = child {
        state.switch_active_sequence(root).unwrap();
        state
            .commit_active_sequence_edit("Place the interactive child", |sequence| {
                let clock = sequence.time_base();
                let mut placement =
                    Clip::new_nested_sequence(child, tt(start, clock), tt(4, clock), None)?;
                placement.set_source_origin(tt(start, clock))?;
                sequence.settings.preview.cache_enabled = true;
                sequence.video_tracks[0].add_clip(placement)?;
                Ok(())
            })
            .unwrap();
    }
    let seek = |state: &mut AppState, frame, source| {
        let position = FramePosition::new(frame, state.active_sequence().unwrap().time_base());
        state
            .dispatch_action(
                ProductAction::Timeline(TimelineProductAction::Seek(TimelineSeekPayload {
                    position,
                    source,
                }))
                .into_external_action(),
            )
            .unwrap();
    };
    let runtime = PreviewProductionRuntime::<()>::new_without_workers_for_test();
    seek(&mut state, start, TimelineSeekSource::Settled);
    let baseline = {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            runtime.poll_playback_work(None, state.preview_transport_intent());
            match execute_preview_presentation_for_test_app(&runtime, &state) {
                PreviewPresentationState::Ready(frame) => break frame,
                PreviewPresentationState::Loading | PreviewPresentationState::Stale(_) => {}
                other => panic!("unprocessed reference frame: {other:?}"),
            }
            assert!(
                Instant::now() < deadline,
                "unprocessed reference frame timed out"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let PreviewPresentationContent::Raster(baseline) = baseline.into_value() else {
        panic!("CPU reference must publish a raster");
    };
    let sequence = state.active_sequence().unwrap();
    let baseline_snapshot = capture_timeline_export_snapshot(
        &state,
        sequence.clone(),
        state.export_sequences_snapshot(),
        TimelineExportRange::WorkArea { start_frame: start, end_frame_exclusive: start + 3 },
        false,
    )
    .unwrap();
    runtime
        .install_timeline_render_cache_for_test(
            mondrian_render_cache::TimelineRenderCacheConfig::new(
                directory.path().join("cache"),
                1024 * 1024,
                1024 * 1024,
                2,
            )
            .unwrap(),
        )
        .unwrap();
    install_temporal_plugin_catalog(
        &mut state,
        &binary,
        &kind,
        &directory.path().join("preferences.json"),
        OpenFxContext::Filter,
    );
    if let Some(child) = child {
        state.switch_active_sequence(child).unwrap();
    }
    let effect_id = state.add_effect_to_clip(clip, kind.clone()).unwrap();
    for (label, value) in [
        ("scale", PropertyValue::Double(1.0)),
        ("Scale Individual Components", PropertyValue::Bool(false)),
    ] {
        let effect = state
            .active_sequence()
            .unwrap()
            .find_clip(clip)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let property = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == label)
            .unwrap()
            .1;
        if property.static_value() != &value {
            state
                .dispatch_action(
                    ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(
                        Box::new(VisualEffectSetParameterValuePayload {
                            clip_id: clip,
                            effect_id,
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
    if child.is_some() {
        state.switch_active_sequence(root).unwrap();
    }
    let mut previous_key = None;
    for (index, frame) in [start + 2, start, start + 2].into_iter().enumerate() {
        seek(&mut state, frame, TimelineSeekSource::PointerDrag);
        if nested {
            assert!(
                matches!(
                    execute_preview_presentation_for_test_app(&runtime, &state),
                    PreviewPresentationState::Loading | PreviewPresentationState::Stale(_)
                ),
                "the child must first execute on the visual worker"
            );
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            runtime.poll_playback_work(None, state.preview_transport_intent());
            match execute_preview_presentation_for_test_app(&runtime, &state) {
                PreviewPresentationState::Ready(result) => {
                    let PreviewPresentationContent::Raster(raster) = result.into_value() else {
                        panic!("approximation must publish to the requested CPU carrier");
                    };
                    assert_eq!(raster.rgba, baseline.rgba);
                    assert_ne!(Some(&raster.resource_key), previous_key.as_ref());
                    previous_key = Some(raster.resource_key);
                    assert_eq!(
                        runtime.execution.borrow().presentation_quality(),
                        FramePresentationQuality::Degraded
                    );
                    break;
                }
                PreviewPresentationState::Loading | PreviewPresentationState::Stale(_) => {}
                other => panic!("interactive preview frame {frame}: {other:?}"),
            }
            assert!(Instant::now() < deadline, "interactive frame timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            std::fs::read_to_string(&receipt).unwrap().lines().count(),
            index + 1
        );
        let pending = runtime.cpu_fallback_in_flight.borrow();
        let attempt = pending.as_ref().expect("current raster retains its attempt authority");
        assert!(attempt.completion.is_some() && !attempt.attempt.reusable);
        assert_ne!(attempt.attempt.output_key, attempt.attempt.semantic_key);
        assert_eq!(
            runtime.timeline_render_cache.borrow().diagnostics().publication_submissions,
            0
        );
    }

    let PreviewPresentationState::Ready(same_attempt) =
        execute_preview_presentation_for_test_app(&runtime, &state)
    else {
        panic!("repaint should retain the current attempt");
    };
    let PreviewPresentationContent::Raster(same_attempt) = same_attempt.into_value() else {
        panic!("repaint should return the same raster");
    };
    assert_eq!(Some(same_attempt.resource_key), previous_key);
    assert_eq!(
        std::fs::read_to_string(&receipt).unwrap().lines().count(),
        3
    );

    seek(&mut state, start + 1, TimelineSeekSource::PointerDrag);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        runtime.poll_playback_work(None, state.preview_transport_intent());
        match execute_preview_presentation_for_test_app(&runtime, &state) {
            PreviewPresentationState::Unavailable(reason) => {
                assert!(
                    reason.detail().contains("could not approximate"),
                    "{}",
                    reason.detail()
                );
                break;
            }
            PreviewPresentationState::Loading | PreviewPresentationState::Stale(_) => {}
            other => panic!("declined interactive preview: {other:?}"),
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(mondrian_effects::effect_library_types().contains(&kind));
    assert_eq!(
        std::fs::read_to_string(&receipt).unwrap().lines().count(),
        4
    );

    seek(&mut state, start + 2, TimelineSeekSource::PointerDrag);
    {
        let candidate = if nested {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                runtime.poll_playback_work(None, state.preview_transport_intent());
                match execute_gpu_preview_for_test_app(&runtime, &state) {
                    PreviewGpuFrameState::Ready(frame) => break frame,
                    PreviewGpuFrameState::Loading | PreviewGpuFrameState::Prepared => {}
                    PreviewGpuFrameState::Unavailable(reason) => {
                        panic!("nested Viewer upload: {}", reason.detail())
                    }
                    _ => panic!("nested Viewer upload lost the current attempt"),
                }
                assert!(Instant::now() < deadline, "nested Viewer upload timed out");
                std::thread::sleep(Duration::from_millis(1));
            }
        } else {
            await_cpu_working_candidate(&runtime, &state).frame
        };
        assert_eq!(candidate.frame, start + 2);
        assert_eq!(
            candidate.presentation_quality(),
            FramePresentationQuality::Degraded
        );
        let PreviewGpuWorkingInput::GpuComposite { layers } = &candidate.working_input;
        let [layer] = layers.as_slice() else {
            panic!("Viewer upload must carry one complete CPU working frame");
        };
        let Some(ViewerGpuSourceLayer::Media { frame: Some(working), .. }) =
            viewer_gpu_source_layer(layer)
        else {
            panic!("Viewer upload must contain the approximated working pixels");
        };
        // Compare working pixels at the Viewer's actual scale. Authored
        // program resolution may differ from the Preview execution extent.
        let resolution = Resolution { width: candidate.width, height: candidate.height };
        let reference = export_visual_frame_validation(&baseline_snapshot, start + 2, resolution)
            .unwrap()
            .working_frame;
        let pixels = working.rgba_f32();
        let reference = reference.rgba_f32();
        assert_eq!(pixels.color_space, reference.color_space);
        assert_eq!(
            (pixels.width, pixels.height),
            (reference.width, reference.height)
        );
        assert_eq!(pixels.data.len(), reference.data.len());
        for (index, (pixel, expected)) in pixels.data.iter().zip(&reference.data).enumerate() {
            assert_eq!(pixel, expected, "working pixel {index}");
        }
    }
    assert_eq!(
        runtime.timeline_render_cache.borrow().diagnostics().publication_submissions,
        0
    );

    seek(&mut state, start + 2, TimelineSeekSource::Settled);
    assert!(
        !matches!(
            execute_preview_presentation_for_test_app(&runtime, &state),
            PreviewPresentationState::Ready(_)
        ),
        "settled demand must retire the approximation before exact execution"
    );
    assert_eq!(
        std::fs::read_to_string(&receipt).unwrap().lines().count(),
        5
    );
    drop(runtime);
    state.close_project().unwrap();
}

#[test]
#[ignore = "requires the normal Product, owned OpenFX SessionProbe, FFmpeg and Float32 EXR"]
fn required_openfx_publishes_only_complete_ordered_exports() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_publishes_only_complete_ordered_exports";
    verify_complete_ordered_export(TEST, false);
}

#[test]
#[ignore = "requires the normal Product, owned OpenFX SessionProbe, FFmpeg and Float32 EXR"]
fn required_openfx_keeps_overlapping_nested_placements_independent() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_keeps_overlapping_nested_placements_independent";
    verify_complete_ordered_export(TEST, true);
}

#[test]
#[ignore = "requires the normal Product and the owned OpenFX SessionProbe"]
fn required_openfx_uses_upstream_ordered_output_for_previous_source() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_uses_upstream_ordered_output_for_previous_source";
    verify_stacked_ordered_export(
        TEST,
        Resolution {
            width: SequenceSettings::MIN_WIDTH,
            height: SequenceSettings::MIN_HEIGHT,
        },
        4,
        Default::default(),
        None,
        "ordered_source_history",
    );
}

#[test]
#[ignore = "requires the normal Product and the owned OpenFX SessionProbe"]
fn required_openfx_stacked_history_survives_hd_export_pressure() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_stacked_history_survives_hd_export_pressure";
    let target = Resolution { width: 1920, height: 1080 };
    let raster_bytes = target.width as usize * target.height as usize * size_of::<[f32; 4]>();
    let policy = mondrian_export::ExportExecutionResourcePolicy::default();
    // Retaining every upstream output would alone exceed this Export's grant.
    let frames = i64::try_from(policy.effect_working_bytes / raster_bytes + 4).unwrap();
    verify_stacked_ordered_export(TEST, target, frames, policy, None, "ordered_source_history");
}

#[test]
#[ignore = "requires the normal Product and the owned OpenFX SessionProbe"]
fn required_openfx_stacked_history_obeys_the_export_working_grant() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_stacked_history_obeys_the_export_working_grant";
    let target = Resolution { width: 320, height: 180 };
    let raster_bytes = target.width as usize * target.height as usize * size_of::<[f32; 4]>();
    let native = ordered_complete_image_residency(target);
    let policy = mondrian_export::ExportExecutionResourcePolicy {
        effect_working_bytes: 2 * native + 12 * raster_bytes,
        ..Default::default()
    };
    // An earlier native instance and its history can fit in isolation, but
    // the second instance must fit concurrently with them.
    verify_stacked_ordered_export(
        TEST,
        target,
        16,
        policy,
        Some(native + native / 2),
        "ordered_source_history",
    );
}

#[test]
#[ignore = "requires the normal Product and the owned OpenFX SessionProbe"]
fn required_openfx_stacked_history_remains_bounded_across_extended_export() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_stacked_history_remains_bounded_across_extended_export";
    let target = Resolution { width: 64, height: 64 };
    let raster_bytes = target.width as usize * target.height as usize * size_of::<[f32; 4]>();
    let native = ordered_complete_image_residency(target);
    let policy = mondrian_export::ExportExecutionResourcePolicy {
        effect_working_bytes: 2 * native + 64 * raster_bytes,
        ..Default::default()
    };
    // The range is longer than the grant can retain alongside two live owners.
    verify_stacked_ordered_export(TEST, target, 240, policy, None, "ordered_source_history");
}

#[test]
#[ignore = "requires the normal Product and the owned OpenFX SessionProbe"]
fn required_openfx_stacked_history_delivers_a_requested_region() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_stacked_history_delivers_a_requested_region";
    verify_stacked_ordered_export(
        TEST,
        Resolution {
            width: SequenceSettings::MIN_WIDTH,
            height: SequenceSettings::MIN_HEIGHT,
        },
        4,
        Default::default(),
        None,
        "ordered_source_region",
    );
}

fn ordered_complete_image_residency(target: Resolution) -> usize {
    use std::num::NonZeroUsize;

    use crate::openfx_host::{OpenFxFilterSession, OpenFxFrameTransport, OpenFxInputLayout};

    let layout = OpenFxInputLayout::for_context(OpenFxContext::Filter).unwrap();
    let export_policy = mondrian_renderer::TimelineCpuExecutionPolicy::default();
    let parallelism = NonZeroUsize::new(export_policy.worker_threads()).unwrap();
    OpenFxFilterSession::storage_for_transport(
        target.width,
        target.height,
        &layout,
        OpenFxFrameTransport::CompleteImage,
        crate::openfx_effect::openfx_callback_workers(parallelism),
    )
    .unwrap()
    .retained_bytes()
}

fn verify_stacked_ordered_export(
    test: &str,
    target: Resolution,
    frames: i64,
    policy: mondrian_export::ExportExecutionResourcePolicy,
    refused_working_bytes: Option<usize>,
    fixture_mode: &str,
) {
    const ENDS: &str = "MONDRIAN_OPENFX_ORDERED_ENDS";
    let receipt_directory;
    let receipt = match std::env::var_os(ENDS) {
        Some(path) => std::path::PathBuf::from(path),
        None => {
            receipt_directory = tempfile::tempdir().unwrap();
            receipt_directory.path().join("upstream-history-ends")
        }
    };
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        test,
        &[
            ("MONDRIAN_OPENFX_SESSION_PROBE_MODE", fixture_mode),
            ("MONDRIAN_OPENFX_ORDERED_LAST", &(frames - 1).to_string()),
            (ENDS, receipt.to_str().unwrap()),
        ],
    ) {
        return;
    }

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();
    let binary =
        std::path::PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").unwrap());
    let helper = crate::app::packaged_worker::discover_openfx_worker().unwrap();
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("uk.co.thefoundry.BasicGainPlugin").unwrap();
    let kind = mondrian_effects::EffectType::External(
        crate::openfx_effect::definition_key_for_plugin(&inspection, plugin, OpenFxContext::Filter)
            .unwrap(),
    );
    let directory = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.path().join("ordered-history.mdp"),
            "Ordered effect history",
            target.width,
            target.height,
            Rational::FPS_24,
        )
        .unwrap();
    let clip_id = state
        .commit_active_sequence_edit("Add the ordered source", |sequence| {
            let time_base = sequence.time_base();
            let clip = Clip::new_solid_color(
                AssetId::new(),
                Color::from_hex(0x336699),
                tt(0, time_base),
                tt(frames, time_base),
            )?;
            let id = clip.id;
            sequence.video_tracks[0].add_clip(clip)?;
            Ok(id)
        })
        .unwrap();
    let snapshot = |state: &AppState| {
        capture_timeline_export_snapshot(
            state,
            state.active_sequence().unwrap().clone(),
            state.export_sequences_snapshot(),
            TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: frames },
            false,
        )
        .unwrap()
    };
    let source = export_visual_frame_validation(&snapshot(&state), 0, target)
        .unwrap()
        .working_frame;
    let source_image = source.rgba_f32();
    let red = source_image.data[0][0];
    assert!(red > 0.0);
    assert!(source_image.data.iter().all(|pixel| pixel[0] == red));

    install_temporal_plugin_catalog(
        &mut state,
        &binary,
        &kind,
        &directory.path().join("preferences.json"),
        OpenFxContext::Filter,
    );
    let upstream = add_ordered_gain(&mut state, clip_id, kind.clone());
    let downstream = add_ordered_gain(&mut state, clip_id, kind);
    assert_ne!(upstream, downstream);
    let frozen = snapshot(&state);
    if let Some(effect_working_bytes) = refused_working_bytes {
        let restricted =
            mondrian_export::ExportExecutionResourcePolicy { effect_working_bytes, ..policy };
        let error = mondrian_export::queue::export_ordered_working_frame_validation(
            &frozen,
            frames - 1,
            target,
            restricted,
        )
        .expect_err("the smaller working grant must refuse the ordered export");
        let ends = std::fs::read_to_string(&receipt).unwrap_or_default().lines().count();
        println!("Ordered Export refusal at {effect_working_bytes} bytes: {error}, Ends={ends}");
        assert!(error.contains("CustomProcessorBudgetExceeded"), "{error}");
        assert_eq!(ends, 1, "the started upstream instance must end on refusal");
        std::fs::remove_file(&receipt).unwrap();
    }
    let started = Instant::now();
    let output = mondrian_export::queue::export_ordered_working_frame_validation(
        &frozen,
        frames - 1,
        target,
        policy,
    )
    .expect("the downstream previous Source must come from the earlier upstream output");
    let expected = ordered_history_red((0..frames).map(|_| red), 2);
    let actual = output.rgba_f32();
    let tolerance = f32::EPSILON * expected.abs().max(1.0) * frames as f32;
    assert_eq!(actual.data.len(), source_image.data.len());
    for (pixel, source_pixel) in actual.data.iter().zip(source_image.data.iter()) {
        assert!(
            (pixel[0] - expected).abs() <= tolerance,
            "{} != {expected}",
            pixel[0]
        );
        assert_eq!(pixel[1..], source_pixel[1..]);
    }
    assert_eq!(std::fs::read_to_string(receipt).unwrap().lines().count(), 2);
    println!(
        "OpenFX stacked ordered Export: {}x{}, {frames} frames, {:.3}s",
        target.width,
        target.height,
        started.elapsed().as_secs_f64(),
    );
    state.close_project().unwrap();
}

#[test]
#[ignore = "requires the normal Product and the owned OpenFX SessionProbe"]
fn required_openfx_paused_working_pixels_match_ordered_export() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_paused_working_pixels_match_ordered_export";
    verify_ordered_export_or_preview(TEST, false, true, None, 5);
}

#[test]
#[ignore = "requires the normal Product and the owned OpenFX SessionProbe"]
fn required_openfx_nested_paused_working_pixels_match_ordered_export() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_nested_paused_working_pixels_match_ordered_export";
    verify_ordered_export_or_preview(TEST, true, true, None, 5);
}

#[test]
#[ignore = "requires the normal Product and the owned OpenFX SessionProbe"]
fn required_openfx_paused_preserves_ranges_after_a_long_leader() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_paused_preserves_ranges_after_a_long_leader";
    verify_ordered_export_or_preview(TEST, true, true, None, 180_000);
}

#[test]
#[ignore = "requires the normal Product, SessionProbe and FFmpeg"]
fn required_openfx_paused_streams_varying_media() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_paused_streams_varying_media";
    let [width, height] = super::upstream_plugin_tests::MEDIA;
    verify_ordered_export_or_preview(TEST, false, true, Some(Resolution { width, height }), 5);
}

#[test]
#[ignore = "requires the normal Product, SessionProbe and FFmpeg"]
fn required_openfx_paused_and_export_share_source_before_canvas_scaling() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_paused_and_export_share_source_before_canvas_scaling";
    verify_ordered_export_or_preview(
        TEST,
        false,
        true,
        Some(Resolution {
            width: SequenceSettings::MIN_WIDTH,
            height: SequenceSettings::MIN_HEIGHT,
        }),
        5,
    );
}

#[test]
#[ignore = "requires the normal Product, SessionProbe and FFmpeg"]
fn required_openfx_routes_previous_source_inside_the_ordered_render() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_routes_previous_source_inside_the_ordered_render";
    let [width, height] = super::upstream_plugin_tests::MEDIA;
    verify_ordered_case(
        TEST,
        false,
        OrderedConsumer::Paused,
        Some(Resolution { width, height }),
        5,
        Some(OrderedHistory { source_origin: 0, filters: 1 }),
    );
}

#[test]
#[ignore = "requires the normal Product, SessionProbe and FFmpeg"]
fn required_openfx_routes_slipped_history_before_canvas_scaling() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_routes_slipped_history_before_canvas_scaling";
    verify_ordered_case(
        TEST,
        false,
        OrderedConsumer::Paused,
        Some(Resolution {
            width: SequenceSettings::MIN_WIDTH,
            height: SequenceSettings::MIN_HEIGHT,
        }),
        5,
        Some(OrderedHistory { source_origin: 3, filters: 1 }),
    );
}

#[test]
#[ignore = "requires the normal Product and the owned OpenFX SessionProbe"]
fn required_openfx_delivers_the_current_playback_working_frame() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_delivers_the_current_playback_working_frame";
    verify_ordered_case(TEST, false, OrderedConsumer::Playback, None, 5, None);
}

#[test]
#[ignore = "requires the normal Product, SessionProbe and FFmpeg"]
fn required_openfx_delivers_contiguous_media_playback_working_frames() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_delivers_contiguous_media_playback_working_frames";
    let [width, height] = super::upstream_plugin_tests::MEDIA;
    verify_ordered_case(
        TEST,
        false,
        OrderedConsumer::Playback,
        Some(Resolution { width, height }),
        5,
        None,
    );
}

#[test]
#[ignore = "requires the normal Product, owned OpenFX SessionProbe, and a real local GPU"]
fn required_openfx_primes_and_promotes_an_offscreen_successor() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_primes_and_promotes_an_offscreen_successor";
    verify_ordered_case(
        TEST,
        false,
        OrderedConsumer::Presentation(OrderedPresentation::Forward),
        None,
        5,
        None,
    );
}

#[test]
#[ignore = "requires the normal Product, owned OpenFX SessionProbe, and a real local GPU"]
fn nested_required_openfx_playback_coexists_with_independent_lookahead() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::nested_required_openfx_playback_coexists_with_independent_lookahead";
    verify_ordered_case(
        TEST,
        true,
        OrderedConsumer::Presentation(OrderedPresentation::Forward),
        None,
        5,
        None,
    );
}

#[test]
#[ignore = "requires the normal Product, owned OpenFX SessionProbe, and a real local GPU"]
fn nested_required_openfx_hands_off_the_last_render_across_the_playback_boundary() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::nested_required_openfx_hands_off_the_last_render_across_the_playback_boundary";
    verify_ordered_case(
        TEST,
        true,
        OrderedConsumer::Presentation(OrderedPresentation::NestedFinalHandoff),
        None,
        5,
        None,
    );
}

#[test]
#[ignore = "requires the normal Product, owned OpenFX SessionProbe, and a real local GPU"]
fn required_openfx_expired_successor_does_not_strand_priming() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_expired_successor_does_not_strand_priming";
    verify_ordered_case(
        TEST,
        false,
        OrderedConsumer::Presentation(OrderedPresentation::PrerollExpiry),
        None,
        5,
        None,
    );
}

#[test]
#[ignore = "requires the normal Product, SessionProbe, FFmpeg, and a real local GPU"]
fn required_openfx_rebuilds_after_backward_seek_during_native_render() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_rebuilds_after_backward_seek_during_native_render";
    let [width, height] = super::upstream_plugin_tests::MEDIA;
    verify_ordered_case(
        TEST,
        false,
        OrderedConsumer::Presentation(OrderedPresentation::BackwardSeek),
        Some(Resolution { width, height }),
        5,
        None,
    );
}

#[derive(Clone, Copy)]
struct OrderedHistory {
    source_origin: i64,
    filters: usize,
}

#[test]
#[ignore = "requires the normal Product, SessionProbe and FFmpeg"]
fn required_openfx_stacked_history_rebuilds_paused_media_preview() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_stacked_history_rebuilds_paused_media_preview";
    verify_stacked_media_history(TEST, OrderedConsumer::Paused);
}

#[test]
#[ignore = "requires the normal Product, SessionProbe and FFmpeg"]
fn required_openfx_stacked_history_keeps_media_playback_contiguous() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_stacked_history_keeps_media_playback_contiguous";
    verify_stacked_media_history(TEST, OrderedConsumer::Playback);
}

#[test]
#[ignore = "requires the normal Product, SessionProbe and FFmpeg"]
fn required_openfx_nested_stacked_history_keeps_placements_independent() {
    const TEST: &str = "app::preview_runtime::tests::temporal_plugin_tests::sequential_plugin_tests::required_openfx_nested_stacked_history_keeps_placements_independent";
    let [width, height] = super::upstream_plugin_tests::MEDIA;
    verify_ordered_case(
        TEST,
        true,
        OrderedConsumer::Paused,
        Some(Resolution { width, height }),
        5,
        Some(OrderedHistory { source_origin: 3, filters: 2 }),
    );
}

fn verify_stacked_media_history(test: &str, consumer: OrderedConsumer) {
    let [width, height] = super::upstream_plugin_tests::MEDIA;
    verify_ordered_case(
        test,
        false,
        consumer,
        Some(Resolution { width, height }),
        5,
        Some(OrderedHistory { source_origin: 3, filters: 2 }),
    );
}

fn ordered_history_red(samples: impl IntoIterator<Item = f32>, filters: usize) -> f32 {
    let mut samples: Vec<_> = samples.into_iter().collect();
    for _ in 0..filters {
        let mut previous = 0.0;
        let mut sum = 0.0;
        for current in &mut samples {
            sum += previous;
            sum += *current;
            previous = *current;
            *current = sum;
        }
    }
    *samples.last().unwrap()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OrderedConsumer {
    Export,
    Paused,
    Playback,
    Presentation(OrderedPresentation),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OrderedPresentation {
    Forward,
    PrerollExpiry,
    BackwardSeek,
    NestedFinalHandoff,
}

fn verify_complete_ordered_export(test: &str, nested: bool) {
    verify_ordered_export_or_preview(test, nested, false, None, 5);
}

fn verify_ordered_export_or_preview(
    test: &str,
    nested: bool,
    preview: bool,
    media_canvas: Option<Resolution>,
    start: i64,
) {
    let consumer = if preview {
        OrderedConsumer::Paused
    } else {
        OrderedConsumer::Export
    };
    verify_ordered_case(test, nested, consumer, media_canvas, start, None);
}

struct OrderedPresentationSignals<'a> {
    hold: &'a std::path::Path,
    entered: &'a std::path::Path,
    release: &'a std::path::Path,
    aborted: &'a std::path::Path,
}

fn verify_independent_lookahead(
    preview: &crate::app::headless_preview_presentation::HeadlessPreviewRuntime,
    state: &AppState,
    target: i64,
    deadline: Instant,
) {
    let offset = usize::try_from(target - state.current_frame()).unwrap();
    loop {
        preview.poll_playback_work(
            state.pending_playback_frame_demand_identity(),
            state.preview_transport_intent(),
        );
        let request = state.preview_lookahead_execution_request(Instant::now(), offset).unwrap();
        match preview.gpu_preview_frame(request) {
            PreviewGpuFrameState::Ready(frame) => {
                assert_eq!(frame.frame, target);
                assert_eq!(frame.playback_intent().epoch, state.playback_epoch());
                assert!(frame.presentation_ticket().is_none());
                break;
            }
            PreviewGpuFrameState::Unavailable(reason) => panic!("{}", reason.detail()),
            PreviewGpuFrameState::Loading => {}
            _ => panic!("independent lookahead must deliver an unpublished working frame"),
        }
        assert!(
            Instant::now() < deadline,
            "independent nested lookahead did not resolve"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn verify_ordered_playback_presentation(
    mut state: AppState,
    wanted: i64,
    mode: OrderedPresentation,
    independent_lookahead: Option<i64>,
    signals: OrderedPresentationSignals<'_>,
    seek: impl FnOnce(&mut AppState, i64),
) {
    use crate::app::headless_preview_presentation::{
        prepare_headless_preview_successor, present_headless_preview_candidate,
        HeadlessPresentedOutput, HeadlessPreviewCandidate, HeadlessPreviewRuntime,
    };
    use crate::app::headless_viewer_gpu::{
        HeadlessGpuCompletionDeadline, HeadlessViewerGpuAdapter,
    };
    use crate::app::playback_preview::pump_playback_preview;

    let OrderedPresentationSignals { hold, entered, release, aborted } = signals;
    let preview = HeadlessPreviewRuntime::try_new_boxed().unwrap();
    let mut gpu = HeadlessViewerGpuAdapter::new().expect("real GPU adapter");
    let watch = preview.work_watch();
    gpu.install_completion_waker(watch.completion_waker());
    state.play().unwrap();
    assert_eq!(state.current_frame(), wanted);
    let current = state.pending_playback_frame_demand_identity().unwrap();
    let deadline = state.playback_priming_work_deadline_at(Instant::now()).unwrap();
    let completion_deadline = HeadlessGpuCompletionDeadline::at(deadline);
    loop {
        pump_playback_preview(&mut state, &*preview);
        match present_headless_preview_candidate(
            &preview,
            &mut state,
            &mut gpu,
            completion_deadline,
        )
        .unwrap()
        {
            HeadlessPreviewCandidate::Presented {
                completed_presentation: Some(receipt), ..
            } => {
                assert_eq!(receipt.delivery().identity(), current);
                break;
            }
            HeadlessPreviewCandidate::Unavailable(reason) => panic!("{}", reason.detail()),
            HeadlessPreviewCandidate::DroppedLate => panic!("initial picture missed priming"),
            _ => {}
        }
        assert!(Instant::now() < deadline, "initial picture did not present");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(state.is_playback_priming());
    let (visible, _) = preview.registered_gpu_output_artifact().unwrap();

    if let Some(target) = independent_lookahead {
        verify_independent_lookahead(&preview, &state, target, deadline);
        assert!(gpu.has_current_physical_output_for_key(&visible));
    }

    if mode == OrderedPresentation::PrerollExpiry {
        std::fs::write(hold, []).unwrap();
        while !entered.is_file() {
            pump_playback_preview(&mut state, &*preview);
            assert!(prepare_headless_preview_successor(
                &preview,
                &mut state,
                &mut gpu,
                completion_deadline,
                true,
            )
            .unwrap()
            .is_none());
            assert!(
                Instant::now() < deadline,
                "the native successor did not enter Render"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(state.is_playback_priming());
        assert!(state.pending_playback_frame_demand_identity().is_none());
        // The native fixture waits for abort; it cannot finish a picture
        // unless the fixture receives a release, which this case never sends.
        let guard_deadline = deadline + Duration::from_secs(2);
        while state.is_playback_priming() {
            pump_playback_preview(&mut state, &*preview);
            assert!(
                prepare_headless_preview_successor(
                    &preview,
                    &mut state,
                    &mut gpu,
                    HeadlessGpuCompletionDeadline::at(guard_deadline),
                    true,
                )
                .unwrap()
                .is_none(),
                "expired Render supplied successor readiness"
            );
            assert!(gpu.has_current_physical_output_for_key(&visible));
            let observed_at = Instant::now();
            state.advance_playback_clock_at(observed_at);
            assert!(
                observed_at < guard_deadline,
                "Playback remained in Priming after the required successor expired",
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        shutdown_ordered_playback_presentation(state, preview, gpu);
        return;
    }

    let prepared = loop {
        pump_playback_preview(&mut state, &*preview);
        if gpu.has_submission_in_flight() {
            present_headless_preview_candidate(&preview, &mut state, &mut gpu, completion_deadline)
                .unwrap();
        }
        if let Some(intent) = prepare_headless_preview_successor(
            &preview,
            &mut state,
            &mut gpu,
            completion_deadline,
            true,
        )
        .unwrap()
        {
            break preview.registered_relevant_prepared_gpu_output_key(intent, None).unwrap();
        }
        assert!(
            Instant::now() < deadline,
            "ordered successor did not finish priming"
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(!state.is_playback_priming());
    assert_eq!(state.current_frame(), wanted);
    assert!(state.pending_playback_frame_demand_identity().is_none());
    assert_ne!(prepared, visible);
    assert!(gpu.has_prepared_physical_output_for_key(&prepared));
    assert!(gpu.has_current_physical_output_for_key(&visible));

    let boundary = state.playback_next_wake_deadline().unwrap();
    std::thread::sleep(boundary.saturating_duration_since(Instant::now()));
    state.advance_playback_clock_at(Instant::now().max(boundary));
    let next = state.pending_playback_frame_demand_identity().unwrap();
    assert_eq!(next.epoch, current.epoch);
    assert_eq!(next.target_frame, wanted + 1);
    let result =
        present_headless_preview_candidate(&preview, &mut state, &mut gpu, completion_deadline)
            .unwrap();
    let HeadlessPreviewCandidate::Presented {
        output: HeadlessPresentedOutput::CurrentGpu,
        completed_presentation: Some(receipt),
    } = result
    else {
        panic!("successor was not promoted through current presentation: {result:?}");
    };
    assert_eq!(receipt.delivery().identity(), next);
    assert!(gpu.has_current_physical_output_for_key(&prepared));
    assert!(!gpu.has_prepared_physical_output_for_key(&prepared));

    if independent_lookahead.is_some() && mode != OrderedPresentation::NestedFinalHandoff {
        // The interleaving case proves that both retained child occurrences
        // survive independent lookahead and can advance and present. Do not
        // also hold the last frame of one child inside its deadline.
        shutdown_ordered_playback_presentation(state, preview, gpu);
        return;
    }

    // Hold the following native Render before it can acquire a current ticket.
    // This lets the test distinguish clock advancement from a real backward Seek.
    std::fs::write(hold, []).unwrap();
    let boundary = state.playback_next_wake_deadline().unwrap();
    while !entered.is_file() {
        pump_playback_preview(&mut state, &*preview);
        if gpu.has_submission_in_flight() {
            present_headless_preview_candidate(&preview, &mut state, &mut gpu, completion_deadline)
                .unwrap();
        }
        assert!(prepare_headless_preview_successor(
            &preview,
            &mut state,
            &mut gpu,
            completion_deadline,
            false,
        )
        .unwrap()
        .is_none());
        assert!(
            Instant::now() < deadline,
            "next Render did not enter the native probe"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    if mode == OrderedPresentation::BackwardSeek {
        seek(&mut state, wanted);
        assert!(state.is_playing());
        let replacement = state.pending_playback_frame_demand_identity().unwrap();
        assert_eq!(replacement.target_frame, current.target_frame);
        assert_ne!(replacement.epoch, current.epoch);
        let deadline = state.playback_priming_work_deadline_at(Instant::now()).unwrap();
        let completion_deadline = HeadlessGpuCompletionDeadline::at(deadline);
        loop {
            pump_playback_preview(&mut state, &*preview);
            match present_headless_preview_candidate(
                &preview,
                &mut state,
                &mut gpu,
                completion_deadline,
            )
            .unwrap()
            {
                HeadlessPreviewCandidate::Presented {
                    completed_presentation: Some(receipt),
                    ..
                } => {
                    assert_eq!(receipt.delivery().identity(), replacement);
                    let (rebuilt, _) = preview.registered_gpu_output_artifact().unwrap();
                    assert_ne!(rebuilt, prepared);
                    assert_ne!(rebuilt, visible, "ordered history must be rendered again");
                    assert!(gpu.has_current_physical_output_for_key(&rebuilt));
                    break;
                }
                HeadlessPreviewCandidate::Unavailable(reason) => panic!("{}", reason.detail()),
                HeadlessPreviewCandidate::DroppedLate => panic!("backward Seek missed priming"),
                _ => {}
            }
            assert!(Instant::now() < deadline, "backward Seek did not present");
            std::thread::sleep(Duration::from_millis(1));
        }
        shutdown_ordered_playback_presentation(state, preview, gpu);
        let original = std::fs::read_to_string(entered).unwrap();
        let retired = std::fs::read_to_string(aborted).unwrap();
        assert_eq!(original.lines().count(), 1);
        assert_eq!(
            retired, original,
            "only the superseded native Render was canceled"
        );
        return;
    }
    std::thread::sleep(boundary.saturating_duration_since(Instant::now()));
    state.advance_playback_clock_at(Instant::now().max(boundary));
    let joined = state.pending_playback_frame_demand_identity().unwrap();
    assert_eq!(joined.epoch, current.epoch);
    assert_eq!(joined.target_frame, wanted + 2);
    assert!(matches!(
        present_headless_preview_candidate(&preview, &mut state, &mut gpu, completion_deadline)
            .unwrap(),
        HeadlessPreviewCandidate::Loading
    ));
    assert!(gpu.has_current_physical_output_for_key(&prepared));
    std::fs::write(release, []).unwrap();
    let deadline = state.playback_frame_deadline_at(Instant::now()).unwrap();
    loop {
        let revision = watch.revision();
        let pump = pump_playback_preview(&mut state, &*preview);
        match present_headless_preview_candidate(
            &preview,
            &mut state,
            &mut gpu,
            completion_deadline,
        )
        .unwrap()
        {
            HeadlessPreviewCandidate::Presented {
                completed_presentation: Some(receipt), ..
            } => {
                assert_eq!(receipt.delivery().identity(), joined);
                break;
            }
            HeadlessPreviewCandidate::Unavailable(reason) => panic!("{}", reason.detail()),
            HeadlessPreviewCandidate::DroppedLate => panic!("joined successor missed its ticket"),
            _ => {}
        }
        assert!(
            Instant::now() < deadline,
            "the original native Render did not reach the current demand"
        );
        crate::app::headless_realtime_playback::wait_for_headless_preview_revision(
            &watch,
            revision,
            deadline,
            pump.needs_follow_up_poll,
        );
    }

    shutdown_ordered_playback_presentation(state, preview, gpu);
}

fn shutdown_ordered_playback_presentation(
    mut state: AppState,
    preview: Box<crate::app::headless_preview_presentation::HeadlessPreviewRuntime>,
    mut gpu: crate::app::headless_viewer_gpu::HeadlessViewerGpuAdapter,
) {
    state.pause().unwrap();
    crate::app::playback_preview::pump_playback_preview(&mut state, &*preview);
    let shutdown_deadline = Instant::now() + Duration::from_secs(15);
    assert!(gpu.release_preview_decoder_dependencies_until(shutdown_deadline).is_complete());
    assert!(preview.shutdown_until(shutdown_deadline).all_workers_terminated());
    assert!(gpu.shutdown_until(shutdown_deadline).qualifies_normal_runtime());
    assert!(state.shutdown_for_endurance(shutdown_deadline).all_resources_released());
}

fn add_ordered_gain(
    state: &mut AppState,
    clip_id: mondrian_core::ClipId,
    kind: mondrian_effects::EffectType,
) -> mondrian_core::EffectId {
    let effect_id = state.add_effect_to_clip(clip_id, kind).unwrap();
    for (label, value) in [
        ("scale", PropertyValue::Double(1.0)),
        ("Scale Individual Components", PropertyValue::Bool(false)),
    ] {
        let effect = state
            .active_sequence()
            .unwrap()
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let property = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == label)
            .unwrap()
            .1;
        if property.static_value() != &value {
            let parameter = property.address();
            state
                .dispatch_action(
                    ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(
                        Box::new(VisualEffectSetParameterValuePayload {
                            clip_id,
                            effect_id,
                            write: ParameterValueWrite::Value { parameter, value },
                        }),
                    ))
                    .into_external_action(),
                )
                .unwrap();
        }
    }
    effect_id
}

fn verify_ordered_case(
    test: &str,
    nested: bool,
    consumer: OrderedConsumer,
    media_canvas: Option<Resolution>,
    start: i64,
    history: Option<OrderedHistory>,
) {
    let preview = consumer != OrderedConsumer::Export;
    let playback_presentation = matches!(consumer, OrderedConsumer::Presentation(_));
    let media_backed = media_canvas.is_some();
    const ENDS: &str = "MONDRIAN_OPENFX_ORDERED_ENDS";
    const FRAMES: i64 = 4;
    let rate = if media_backed {
        Rational::FPS_50
    } else {
        Rational::FPS_24
    };
    let parent_receipt;
    let receipt_path = match std::env::var_os(ENDS) {
        Some(path) => std::path::PathBuf::from(path),
        None => {
            parent_receipt = tempfile::tempdir().unwrap();
            parent_receipt.path().join("sequence-ends")
        }
    };
    let test_paths = receipt_path.parent().unwrap();
    let arm = test_paths.join("arm-native-abort");
    let entered = test_paths.join("native-render-entered");
    let aborted = test_paths.join("native-render-aborted");
    let hold = test_paths.join("arm-native-hold");
    let release = test_paths.join("release-native-hold");
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        test,
        &[
            (
                "MONDRIAN_OPENFX_SESSION_PROBE_MODE",
                if history.is_some() {
                    "ordered_source_history"
                } else {
                    "ordered_accumulation"
                },
            ),
            ("MONDRIAN_OPENFX_ORDERED_LAST", &(FRAMES - 1).to_string()),
            (ENDS, receipt_path.to_str().unwrap()),
            ("MONDRIAN_OPENFX_ORDERED_ABORT_ONCE", arm.to_str().unwrap()),
            ("MONDRIAN_OPENFX_ORDERED_HOLD_ONCE", hold.to_str().unwrap()),
            (
                "MONDRIAN_OPENFX_COOPERATIVE_RELEASE",
                release.to_str().unwrap(),
            ),
            (
                "MONDRIAN_OPENFX_COOPERATIVE_STARTED",
                entered.to_str().unwrap(),
            ),
            (
                "MONDRIAN_OPENFX_COOPERATIVE_ABORTED",
                aborted.to_str().unwrap(),
            ),
        ],
    ) {
        return;
    }

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    ensure_test_ocio_loaded();
    let binary =
        std::path::PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").unwrap());
    let helper = std::path::PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    assert_eq!(
        crate::app::packaged_worker::discover_openfx_worker().unwrap(),
        helper
    );
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("uk.co.thefoundry.BasicGainPlugin").unwrap();
    let kind = mondrian_effects::EffectType::External(
        crate::openfx_effect::definition_key_for_plugin(&inspection, plugin, OpenFxContext::Filter)
            .unwrap(),
    );

    let directory = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    let Resolution { width, height } = media_canvas.unwrap_or(Resolution {
        width: SequenceSettings::MIN_WIDTH,
        height: SequenceSettings::MIN_HEIGHT,
    });
    state
        .create_new_project_at(
            directory.path().join("ordered.mdp"),
            "Ordered effect",
            width,
            height,
            rate,
        )
        .unwrap();
    let root = state.active_sequence_id().unwrap();
    let duration = FRAMES + i64::from(nested);
    let child = if nested {
        let settings = state.active_sequence().unwrap().settings.clone();
        let child = state.new_sequence("Ordered child").unwrap();
        state
            .update_sequence_identity_and_settings(child, "Ordered child", settings)
            .unwrap();
        Some(child)
    } else {
        None
    };
    let media_asset = media_backed.then(|| {
        let path = super::upstream_plugin_tests::encode_media(directory.path());
        let info = mondrian_media::probe_media_info(&path).unwrap();
        assert_eq!(info.primary_video().unwrap().frame_rate, rate);
        commit_preview_test_media(state.asset_library().unwrap(), path, info)
    });
    let clip_id = state
        .commit_active_sequence_edit("Add the ordered effect source", |sequence| {
            let clock = sequence.time_base();
            let position = tt(start, clock);
            let duration = tt(FRAMES, clock);
            let clip = if let Some(asset) = media_asset {
                let mut clip = Clip::new(asset, position, duration)?;
                if let Some(history) = history {
                    clip.set_source_origin(tt(history.source_origin, clock))?;
                }
                clip
            } else {
                Clip::new_solid_color(
                    AssetId::new(),
                    Color::from_hex(0xFFFFFF),
                    position,
                    duration,
                )?
            };
            let id = clip.id;
            sequence.video_tracks[0].add_clip(clip)?;
            if playback_presentation {
                // Keep the transport running through the last sample of the
                // effect, so its ticket is a timed Playback demand.
                let continuation = Clip::new_solid_color(
                    AssetId::new(),
                    Color::from_hex(0x000000),
                    tt(start + FRAMES, clock),
                    tt(FRAMES, clock),
                )?;
                sequence.video_tracks[0].add_clip(continuation)?;
            }
            Ok(id)
        })
        .unwrap();
    if let Some(child) = child {
        state.switch_active_sequence(root).unwrap();
        state
            .commit_active_sequence_edit("Place two overlapping child occurrences", |sequence| {
                let clock = sequence.time_base();
                let first_length = if playback_presentation {
                    FRAMES * 2
                } else {
                    FRAMES
                };
                let mut first = Clip::new_nested_sequence(
                    child,
                    tt(start, clock),
                    tt(first_length, clock),
                    None,
                )?;
                let mut second = Clip::new_nested_sequence(
                    child,
                    tt(start + 1, clock),
                    tt(FRAMES, clock),
                    None,
                )?;
                for placement in [&mut first, &mut second] {
                    placement.set_source_origin(tt(start, clock))?;
                }
                // Both images contribute during the overlap; the second
                // placement must start from native frame zero on its own owner.
                if preview {
                    first.transform.apply_property_mutation(
                        mondrian_core::PropertyMutation::SetStaticValue {
                            path: mondrian_timeline::clip::Transform2D::OPACITY_PATH.into(),
                            value: PropertyValue::Float(0.75),
                        },
                    )?;
                }
                second.transform.apply_property_mutation(
                    mondrian_core::PropertyMutation::SetStaticValue {
                        path: mondrian_timeline::clip::Transform2D::OPACITY_PATH.into(),
                        value: PropertyValue::Float(0.5),
                    },
                )?;
                let mut upper = mondrian_timeline::track::Track::new_video("Second occurrence");
                sequence.video_tracks[0].add_clip(first)?;
                upper.add_clip(second)?;
                sequence.video_tracks.push(upper);
                Ok(())
            })
            .unwrap();
    }
    let range = |offset| TimelineExportRange::WorkArea {
        start_frame: start + offset,
        end_frame_exclusive: start + duration,
    };
    let snapshot = |state: &AppState| {
        capture_timeline_export_snapshot(
            state,
            state.active_sequence().unwrap().clone(),
            state.export_sequences_snapshot(),
            range(0),
            false,
        )
        .unwrap()
    };
    let target = state.active_sequence().unwrap().settings.resolution;
    let (before, source_reference_extent) = if history.is_some() {
        // Isolate the source before any placement or canvas projection.
        let [width, height] = super::upstream_plugin_tests::MEDIA;
        let extent = Resolution { width, height };
        let mut reference_sequence = if let Some(child) = child {
            state
                .export_sequences_snapshot()
                .into_iter()
                .find(|sequence| sequence.id == child)
                .expect("nested source sequence")
        } else {
            state.active_sequence().unwrap().clone()
        };
        reference_sequence.settings.resolution = extent;
        reference_sequence.find_clip_mut(clip_id).unwrap().transform =
            mondrian_timeline::clip::Transform2D::identity();
        let before =
            capture_timeline_export_snapshot(&state, reference_sequence, vec![], range(0), false)
                .unwrap();
        (before, extent)
    } else {
        (snapshot(&state), target)
    };
    let baselines: Vec<_> = (0..duration)
        .map(|index| {
            export_visual_frame_validation(&before, start + index, source_reference_extent)
                .unwrap()
                .working_frame
        })
        .collect();
    let color_space = match baselines[0].rgba_f32().color_space {
        WorkingColorSpace::LinearRec709 => ColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020 => ColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65 => ColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg => ColorSpace::AcesCg,
    };
    if media_backed {
        assert_ne!(
            baselines[0], baselines[1],
            "source frames must contain different samples"
        );
    }
    install_temporal_plugin_catalog(
        &mut state,
        &binary,
        &kind,
        &directory.path().join("preferences.json"),
        OpenFxContext::Filter,
    );
    assert_eq!(
        mondrian_effects::effect_definition(&kind)
            .unwrap()
            .execution_contract()
            .state_model,
        mondrian_effects::EffectStateModel::StatefulSequential,
    );
    if let Some(child) = child {
        state.switch_active_sequence(child).unwrap();
    }
    let filter_count = history.map_or(1, |history| history.filters);
    for _ in 0..filter_count {
        add_ordered_gain(&mut state, clip_id, kind.clone());
    }
    if child.is_some() {
        state.switch_active_sequence(root).unwrap();
    }
    if preview {
        use crate::app::product_action::{
            TimelineProductAction, TimelineSeekPayload, TimelineSeekSource,
        };
        if media_backed {
            assert_eq!(
                crate::app::packaged_worker::discover_preview_demux_worker().unwrap(),
                helper
            );
        }
        let seek = |state: &mut AppState, frame| {
            let position = FramePosition::new(frame, state.active_sequence().unwrap().time_base());
            state
                .dispatch_action(
                    ProductAction::Timeline(TimelineProductAction::Seek(TimelineSeekPayload {
                        position,
                        source: TimelineSeekSource::Settled,
                    }))
                    .into_external_action(),
                )
                .unwrap();
        };
        let frozen = snapshot(&state);
        let wanted = start + 1;
        let reference = mondrian_export::queue::export_ordered_working_frame_validation(
            &frozen,
            wanted,
            target,
            Default::default(),
        )
        .unwrap();
        let count = || std::fs::read_to_string(&receipt_path).unwrap().lines().count();
        let reference_ends = count();
        assert_eq!(reference_ends, filter_count * (1 + usize::from(nested)));
        if let OrderedConsumer::Presentation(mode) = consumer {
            seek(&mut state, wanted);
            verify_ordered_playback_presentation(
                state,
                wanted,
                mode,
                nested.then_some(start + FRAMES + 1),
                OrderedPresentationSignals {
                    hold: &hold,
                    entered: &entered,
                    release: &release,
                    aborted: &aborted,
                },
                seek,
            );
            if matches!(
                mode,
                OrderedPresentation::Forward | OrderedPresentation::NestedFinalHandoff
            ) {
                assert_eq!(
                    count(),
                    reference_ends * 2,
                    "one additional native range per placement"
                );
            }
            return;
        }
        let runtime = PreviewProductionRuntime::<()>::try_new_boxed().unwrap();
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        runtime.set_raster_requirement(
            crate::app::preview_quality::PreviewRasterRequirement::CanonicalProgram,
        );
        if consumer == OrderedConsumer::Playback {
            state.play().unwrap();
            state.pause().unwrap();
            seek(&mut state, wanted);
            state.play().unwrap();
            assert!(state.is_playing());
            assert_eq!(state.current_frame(), wanted);
            let demand = state.pending_playback_frame_demand_identity().unwrap();
            assert_eq!(demand.target_frame, wanted);
            assert_eq!(demand.epoch, state.playback_epoch());
        } else {
            if media_backed {
                std::fs::write(&arm, []).unwrap();
            }
            // Dispatch an earlier attempt, then replace it before there can be a
            // presentation. Only the superseding coordinate may become Ready.
            seek(&mut state, start);
            assert!(matches!(
                execute_gpu_preview_for_test_app(&runtime, &state),
                PreviewGpuFrameState::Loading | PreviewGpuFrameState::Prepared,
            ));
            if media_backed {
                let deadline = Instant::now() + Duration::from_secs(15);
                while !entered.is_file() {
                    runtime.poll_playback_work(None, state.preview_transport_intent());
                    match execute_gpu_preview_for_test_app(&runtime, &state) {
                        PreviewGpuFrameState::Loading | PreviewGpuFrameState::Prepared => {}
                        PreviewGpuFrameState::Unavailable(reason) => panic!("{}", reason.detail()),
                        _ => panic!("ordered Preview presented before native range completion"),
                    }
                    assert!(
                        Instant::now() < deadline,
                        "ordered native Render did not start"
                    );
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            seek(&mut state, wanted);
        }
        let resolve_current = |state: &AppState| {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                runtime.poll_playback_work(
                    state.pending_playback_frame_demand_identity(),
                    state.preview_transport_intent(),
                );
                match execute_gpu_preview_for_test_app(&runtime, state) {
                    PreviewGpuFrameState::Ready(frame) => break frame,
                    PreviewGpuFrameState::Loading | PreviewGpuFrameState::Prepared => {}
                    PreviewGpuFrameState::Unavailable(reason) => panic!("{}", reason.detail()),
                    _ => panic!("ordered preview failed to resolve its current working frame"),
                }
                assert!(Instant::now() < deadline, "ordered preview timed out");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let candidate = resolve_current(&state);
        assert_eq!(candidate.frame, wanted);
        assert_eq!(
            candidate.presentation_quality(),
            mondrian_playback::FramePresentationQuality::Ready
        );
        let PreviewGpuWorkingInput::GpuComposite { layers } = &candidate.working_input;
        let [layer] = layers.as_slice() else {
            panic!("expected the selected working frame")
        };
        let Some(ViewerGpuSourceLayer::Media { frame: Some(actual), .. }) =
            viewer_gpu_source_layer(layer)
        else {
            panic!("expected CPU working pixels")
        };
        let reference_descriptor = reference.descriptor();
        assert_eq!(
            mondrian_renderer::ColorFrameDescriptor {
                alpha: reference_descriptor.alpha,
                ..actual.descriptor()
            },
            reference_descriptor
        );
        let associated = |frame: &mondrian_renderer::CpuColorFrame, mut pixel: [f32; 4]| {
            if !frame.descriptor().alpha.is_premultiplied() {
                let coverage = pixel[3];
                pixel[..3].iter_mut().for_each(|component| *component *= coverage);
            }
            pixel
        };
        let actual_pixels = &actual.rgba_f32().data;
        let reference_pixels = &reference.rgba_f32().data;
        assert_eq!(actual_pixels.len(), reference_pixels.len());
        if nested {
            assert!(reference_pixels[0][3] > 0.0 && reference_pixels[0][3] < 1.0);
        }
        // OFX exposes its lower-left pixel first. The separately decoded
        // unprocessed frames store their top row first.
        let source_red = |index: usize| {
            let image = baselines[index].rgba_f32();
            let Resolution { width, height } = source_reference_extent;
            assert_eq!(image.data.len(), (width * height) as usize);
            image.data[((height - 1) * width) as usize][0]
        };
        let expected_red = |frames: usize| {
            let source = (0..frames).map(source_red);
            if history.is_some() {
                ordered_history_red(source, filter_count)
            } else {
                source.sum()
            }
        };
        if history.is_some() {
            assert_ne!(
                source_red(0),
                source_red(1),
                "the media samples must differ"
            );
            let expected = if nested {
                // At the overlap boundary the first placement has rendered two
                // frames and the second starts its own history. Compare the
                // associated result of the same source-over composition.
                assert_eq!(baselines[0].rgba_f32().data[0][3], 1.0);
                assert_eq!(baselines[1].rgba_f32().data[0][3], 1.0);
                assert_eq!(actual_pixels[0][3], 0.875);
                expected_red(2) * 0.75 * 0.5 + expected_red(1) * 0.5
            } else {
                expected_red(2)
            };
            let observed = associated(actual, actual_pixels[0])[0];
            assert!(
                (observed - expected).abs() <= f32::EPSILON * expected.abs().max(1.0),
                "ordered accumulation was {observed}, expected {expected}",
            );
        }
        for (actual_pixel, reference_pixel) in actual_pixels.iter().zip(reference_pixels) {
            let actual = associated(actual, *actual_pixel);
            let expected = associated(&reference, *reference_pixel);
            assert_eq!(actual[3], expected[3]);
            for (actual, expected) in actual[..3].iter().zip(&expected[..3]) {
                // Straight working RGB may have been divided by coverage and
                // associated again for comparison. Preserve Float32 HDR values.
                let tolerance = f32::EPSILON * expected.abs().max(1.0);
                assert!(
                    (actual - expected).abs() <= tolerance,
                    "{actual} != {expected}"
                );
            }
        }
        if consumer == OrderedConsumer::Playback {
            assert_eq!(count(), reference_ends, "native range remains open");
            let epoch = state.playback_epoch();
            let now = Instant::now();
            crate::app::playback::tests::current_playback_ready_at(&mut state, now);
            let period = state.playback_engine.frame_period().unwrap();
            state.advance_playback_clock_at(now + period);
            assert_eq!(state.playback_epoch(), epoch);
            assert_eq!(state.current_frame(), wanted + 1);
            let successor = resolve_current(&state);
            assert_eq!(successor.frame, wanted + 1);
            assert_eq!(successor.playback_intent().epoch, epoch);
            let PreviewGpuWorkingInput::GpuComposite { layers } = &successor.working_input;
            let [layer] = layers.as_slice() else {
                panic!("expected one ordered composite")
            };
            let Some(ViewerGpuSourceLayer::Media { frame: Some(actual), .. }) =
                viewer_gpu_source_layer(layer)
            else {
                panic!("expected ordered working pixels")
            };
            let coordinates = usize::try_from(successor.frame - start + 1).unwrap();
            let red = expected_red(coordinates);
            assert!(actual
                .rgba_f32()
                .data
                .iter()
                .all(|pixel| { (pixel[0] - red).abs() <= f32::EPSILON * red.abs().max(1.0) }));
            assert_eq!(
                count(),
                reference_ends,
                "successor kept the original native range"
            );
            state.pause().unwrap();
            runtime.poll_playback_work(
                state.pending_playback_frame_demand_identity(),
                state.preview_transport_intent(),
            );
            let deadline = Instant::now() + Duration::from_secs(15);
            while count() < reference_ends + filter_count {
                assert!(
                    Instant::now() < deadline,
                    "pause failed to end the native range"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(count(), reference_ends + filter_count);
        } else {
            assert!(
                count() >= 2 * reference_ends,
                "selected attempt completed its ordered ranges"
            );
        }
        if media_backed && consumer != OrderedConsumer::Playback {
            let entered = std::fs::read_to_string(entered).unwrap();
            let aborted = std::fs::read_to_string(aborted).unwrap();
            assert_eq!(
                entered.split_whitespace().next(),
                aborted.split_whitespace().next()
            );
            assert_eq!(entered.lines().count(), 1);
            assert_eq!(aborted.lines().count(), 1);
        }
        drop(candidate);
        runtime.shutdown_and_wait();
        state.close_project().unwrap();
        return;
    }
    let Err(reason) = export_visual_frame_validation(&snapshot(&state), start + 1, target) else {
        panic!("a single working-frame request cannot advance a required sequence");
    };
    assert!(reason.contains("ordered continuity session"), "{reason}");

    let run = |state: &mut AppState, name: &str, frame_rate, selection| {
        let mut preset = ExportPreset::open_exr_float_sequence();
        preset.frame_rate = ExportParameter::Explicit(frame_rate);
        preset.color_target = ExportColorTarget::Colorimetric(color_space);
        let output = directory.path().join(name);
        let id = state
            .enqueue_timeline_export(TimelineExportRequest {
                preset,
                sequence_id: None,
                range: selection,
                output_path: output.clone(),
                output_policy: ExportOutputPolicy::CreateNew,
                broadcast_qc: None,
                regulatory_pse: None,
                frozen_ancillary: None,
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            state.poll_export_queue();
            let job = state.export_jobs_snapshot().into_iter().find(|job| job.id == id).unwrap();
            if job.status.is_terminal() {
                break (output, job);
            }
            assert!(
                Instant::now() < deadline,
                "ordered export did not settle: {job:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    for (name, rate, selection, error_detail) in [
        ("missing-first.exrseq", rate, range(1), "expected frame"),
        (
            "repeated.exrseq",
            Rational::FPS_50,
            range(0),
            "expected frame",
        ),
        (
            "skipped.exrseq",
            Rational::FPS_12,
            range(0),
            "expected frame",
        ),
        (
            "missing-last.exrseq",
            rate,
            TimelineExportRange::WorkArea {
                start_frame: start,
                end_frame_exclusive: start + duration - 1,
            },
            "still needs frames",
        ),
    ] {
        let (output, job) = run(&mut state, name, rate, selection);
        assert!(
            matches!(&job.status, JobStatus::Failed(error) if error.detail.contains(error_detail)),
            "{job:?}"
        );
        assert_ne!(job.publication, ExportPublicationState::Published);
        assert!(!output.exists());
    }
    assert!(
        !receipt_path.exists(),
        "preflight refusal must precede native rendering"
    );

    for (attempt, name) in ["ordered.exrseq", "ordered-repeat.exrseq"].into_iter().enumerate() {
        let (output, job) = run(&mut state, name, rate, range(0));
        assert!(matches!(job.status, JobStatus::Completed), "{job:?}");
        assert!(
            job.diagnostics.visual.independent_cpu_materialization_peak_bytes.is_none(),
            "required sequential export admitted independent owners: {job:?}",
        );
        assert_eq!(job.publication, ExportPublicationState::Published);
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(output.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["alpha_association"], "premultiplied");
        let frames = manifest["frames"].as_array().unwrap();
        assert_eq!(frames.len(), duration as usize);
        for (index, entry) in frames.iter().enumerate() {
            let baseline = baselines[index].rgba_f32();
            let first_count = index as f32 + 1.;
            let red_scale = if !nested || index == 0 {
                first_count
            } else if index == FRAMES as usize {
                index as f32
            } else {
                // Opaque first placement plus the half-opacity second one,
                // staggered by one frame and rendered on separate histories.
                first_count - 0.5
            };
            let path = output.join(entry["file_name"].as_str().unwrap());
            let decoded = exr::prelude::read_all_flat_layers_from_file(&path).unwrap();
            let layer = &decoded.layer_data[0];
            for (lane, name) in ["R", "G", "B", "A"].into_iter().enumerate() {
                let channel =
                    layer.channel_data.list.iter().find(|c| c.name.to_string() == name).unwrap();
                let exr::image::FlatSamples::F32(samples) = &channel.sample_data else {
                    panic!("ordered export must preserve Float32 {name}");
                };
                assert_eq!(samples.len(), baseline.data.len());
                for (&sample, pixel) in samples.iter().zip(&baseline.data) {
                    let expected = match lane {
                        0 => pixel[0] * red_scale * pixel[3],
                        1 | 2 => pixel[lane] * pixel[3],
                        _ => pixel[3],
                    };
                    assert!(
                        (sample - expected).abs() < 2e-5,
                        "frame {index} {name}: {sample} != {expected}"
                    );
                }
            }
        }
        let ends = std::fs::read_to_string(&receipt_path).unwrap();
        assert_eq!(
            ends.lines().count(),
            (attempt + 1) * (1 + usize::from(nested)),
            "one native End per ordered placement and export"
        );
    }
    state.close_project().unwrap();
}
