//! Owned native Transition on the real Catalog/Preview/Export producer path.
use super::*;
use crate::app::preview_cpu_fallback_task::{PreviewCpuFallbackResult, PreviewCpuOutputTarget};
use mondrian_core::{Color, ColorFrameAlpha, TimelineTime, TimelineTimeRange};
use mondrian_timeline::{Track, VideoTransitionType};

#[path = "preview_native_transition_sources.rs"]
mod sources;

#[derive(Debug, Clone)]
struct ClockSource {
    side: usize,
    calls: Arc<AtomicUsize>,
}

impl EffectFloatProcessorFactory for ClockSource {
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        EffectFloatProcessorInputRole::NoImage
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::SOURCE_FLOAT
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(64, 16)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        control.check()?;
        Ok(Box::new(self.clone()))
    }
}
impl EffectFloatProcessorInstance for ClockSource {
    fn process(
        &mut self,
        output: &mut EffectFloatFrame,
        params: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        _: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        control.check()?;
        self.calls.fetch_add(1, Ordering::SeqCst);
        let t = params["time"].as_f64().unwrap() as f32;
        let k = self.side as f32;
        let width = output.extent().width() as usize;
        for (index, pixel) in output.pixels_mut().iter_mut().enumerate() {
            let x = (index % width) as f32;
            let y = (index / width) as f32;
            *pixel = [
                t + 10.0 * k + x / 8.0,
                -0.25 - k - y / 4.0,
                1.5 + k + (x + 3.0 * y) / 16.0,
                0.5 + 0.25 * k,
            ];
        }
        Ok(None)
    }
}

fn clock_source(side: usize, calls: Arc<AtomicUsize>) -> EffectNode {
    let key = format!("test.native.nle.clock.{}", mondrian_core::EffectId::new());
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Original Clip clock",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Nondeterministic,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_custom_float_processor_factory(
            Arc::new(|_, context| Ok(Some(serde_json::json!({"time": context.time.to_f64()})))),
            None,
            EffectCachePolicy::Uncacheable,
            Arc::new(ClockSource { side, calls }),
        ),
    )
    .unwrap();
    instantiate_effect_node(EffectType::External(key)).unwrap()
}

#[test]
#[ignore = "requires current normal Product and TransitionProbe NLE profile; actual Preview/Export pixels"]
fn native_catalog_transition_uses_original_nle_preview_and_export() {
    use crate::app::product_action::{
        ProductAction, VideoTransitionHandlePolicy, VideoTransitionProductAction,
        VideoTransitionSetRangePayload, VisualEffectInstallOpenFxBundlePayload,
        VisualEffectProductAction,
    };
    let test = concat!(
        module_path!(),
        "::native_catalog_transition_uses_original_nle_preview_and_export"
    );
    let test = test.strip_prefix("mondrian_app::").unwrap();
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        test,
        &[("MONDRIAN_OPENFX_TRANSITION_MODE", "nle")],
    ) {
        return;
    }
    ensure_test_ocio_loaded();
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    assert_eq!(
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_WORKER_PATH").unwrap()),
        helper
    );
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TRANSITION_BINARY").unwrap());
    let log = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TRANSITION_RENDER_LOG").unwrap());
    std::fs::write(&log, "").unwrap();
    let renders = || {
        std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|line| *line == "OfxImageEffectActionRender")
            .count()
    };
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("org.mondrian.fixture.transition").unwrap();
    let key = crate::openfx_effect::definition_key_for_plugin(
        &inspection,
        plugin,
        crate::openfx_host::OpenFxContext::Transition,
    )
    .unwrap();
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    let generation = state.project_author_generation();
    state
        .dispatch_action(
            ProductAction::VisualEffect(VisualEffectProductAction::InstallOpenFxBundle(
                VisualEffectInstallOpenFxBundlePayload {
                    path: binary,
                    context: crate::openfx_host::OpenFxContext::Transition,
                },
            ))
            .into_external_action(),
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while state.take_completed_openfx_installs().is_empty() {
        state.poll_openfx_catalog();
        assert!(
            !state.status_hint.as_ref().is_some_and(|(_, failed)| *failed),
            "{:?}",
            state.status_hint
        );
        assert!(
            Instant::now() < deadline,
            "native Catalog installation did not settle"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(state.project_author_generation(), generation);
    let resolution = Resolution {
        width: mondrian_timeline::SequenceSettings::MIN_WIDTH,
        height: mondrian_timeline::SequenceSettings::MIN_HEIGHT,
    };
    let calls = [Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))];
    let mut sequence = Sequence::new("Native Catalog Transition NLE");
    sequence.settings.frame_rate = Rational::FPS_24;
    sequence.settings.resolution = resolution;
    // Numeric sources use the project's negotiated working RGB space; this is
    // not a test of package defaults or a different color-engine configuration.
    sequence.settings.preview.resolution_scale = 1.0;
    sequence.video_tracks.clear();
    let mut track = Track::new_video("Original endpoints");
    let mut left = Clip::new_solid_color(
        mondrian_core::AssetId::new(),
        Color::BLACK,
        TimelineTime::ZERO,
        TimelineTime::new(2, 1).unwrap(),
    )
    .unwrap();
    let mut right = Clip::new_solid_color(
        mondrian_core::AssetId::new(),
        Color::WHITE,
        TimelineTime::new(2, 1).unwrap(),
        TimelineTime::new(3, 1).unwrap(),
    )
    .unwrap();
    left.add_effect_node(clock_source(0, calls[0].clone()));
    right.add_effect_node(clock_source(1, calls[1].clone()));
    let (left_clip_id, right_clip_id) = (left.id, right.id);
    track.add_clip(left).unwrap();
    track.add_clip(right).unwrap();
    sequence.video_tracks.push(track);
    state.test_set_sequence(Some(sequence));
    state.select_clip_by_id(right_clip_id).unwrap();
    state
        .select_clip_unit_by_id(left_clip_id, crate::app::ClipSelectionMode::Toggle)
        .unwrap();
    let browser = crate::app_ui::panels::PanelListModel::from_app_effect_registry(&state);
    let create = browser.items.into_iter().filter_map(|row| row.activate_action).find(|action| {
        matches!(ProductAction::decode_external(action).unwrap(),
            Some(ProductAction::VideoTransition(VideoTransitionProductAction::CreateRegistered(payload)))
                if payload.definition_key == key)
    }).expect("native Transition must have its Sequence browser action");
    state.dispatch_action(create).unwrap();
    let occurrence = state.selected_video_transition().unwrap().transition_id;
    assert!(state.undo_timeline().unwrap());
    assert!(state.active_sequence().unwrap().video_transitions.is_empty());
    assert!(state.redo_timeline().unwrap());
    state
        .dispatch_action(
            ProductAction::VideoTransition(VideoTransitionProductAction::SetRange(
                VideoTransitionSetRangePayload {
                    transition_id: occurrence,
                    requested_range: TimelineTimeRange::new(
                        TimelineTime::ONE,
                        TimelineTime::new(2, 1).unwrap(),
                    )
                    .unwrap(),
                    handle_policy: VideoTransitionHandlePolicy::Reject,
                },
            ))
            .into_external_action(),
        )
        .unwrap();
    use crate::app::parameter_gesture::{
        ParameterCurveGestureTarget, ParameterGestureAction, ParameterGestureEdit,
    };
    use crate::app::product_action::{
        ClipCurveEditPayload, VideoTransitionEditNumericCurvePayload,
    };
    use crate::app::ui_actions::ClipCurveAuthorPoint;
    use mondrian_core::automation::AnimationChannelValue;
    let transition = &state.active_sequence().unwrap().video_transitions[0];
    assert_eq!(transition.id, occurrence);
    assert_eq!(
        transition.transition_type,
        VideoTransitionType::External { definition_id: key }
    );
    assert_eq!(
        transition.properties.iter().count(),
        1,
        "only SampleOffset, no host progress"
    );
    let parameter = transition.properties.iter().next().unwrap().1.address();
    // Keys use the real Sequence clock, not a fabricated Clip or Transition-local clock.
    state.seek(24).unwrap();
    let first_time = state.current_timeline_time().unwrap().unwrap();
    state
        .dispatch_action(
            ProductAction::VideoTransition(VideoTransitionProductAction::EditNumericCurve(
                Box::new(VideoTransitionEditNumericCurvePayload {
                    transition_id: occurrence,
                    parameter: parameter.clone(),
                    edit: ClipCurveEditPayload::Upsert {
                        keyframe_id: None,
                        point: ClipCurveAuthorPoint {
                            time: first_time,
                            value: AnimationChannelValue::Number(0.0),
                        },
                    },
                }),
            ))
            .into_external_action(),
        )
        .unwrap();
    let first_key = state.active_sequence().unwrap().video_transitions[0]
        .properties
        .property_by_address(&parameter)
        .unwrap()
        .1
        .keyframe_at(first_time)
        .unwrap()
        .id;
    let edit = |value| {
        ParameterGestureEdit::VideoTransitionCurve(VideoTransitionEditNumericCurvePayload {
            transition_id: occurrence,
            parameter: parameter.clone(),
            edit: ClipCurveEditPayload::Move {
                keyframe_id: first_key,
                time: None,
                value: Some(AnimationChannelValue::Number(value)),
            },
        })
    };
    let history = state.authoring_history().unwrap().diagnostics().undo_entries;
    let gesture_id = mondrian_core::AuthoringGestureId::new();
    state
        .dispatch_action(
            ParameterGestureAction::BeginCurve {
                gesture_id,
                target: ParameterCurveGestureTarget::VideoTransition {
                    transition_id: occurrence,
                    parameter: parameter.clone(),
                },
            }
            .action(),
        )
        .unwrap();
    state
        .dispatch_action(ParameterGestureAction::Update { gesture_id, edit: edit(2.0) }.action())
        .unwrap();
    state
        .dispatch_action(ParameterGestureAction::Update { gesture_id, edit: edit(1.0) }.action())
        .unwrap();
    state
        .dispatch_action(ParameterGestureAction::Finish { gesture_id }.action())
        .unwrap();
    assert_eq!(
        state.authoring_history().unwrap().diagnostics().undo_entries,
        history + 1
    );
    state.seek(72).unwrap();
    let second_time = state.current_timeline_time().unwrap().unwrap();
    state
        .dispatch_action(
            ProductAction::VideoTransition(VideoTransitionProductAction::EditNumericCurve(
                Box::new(VideoTransitionEditNumericCurvePayload {
                    transition_id: occurrence,
                    parameter: parameter.clone(),
                    edit: ClipCurveEditPayload::Upsert {
                        keyframe_id: None,
                        point: ClipCurveAuthorPoint {
                            time: second_time,
                            value: AnimationChannelValue::Number(5.0),
                        },
                    },
                }),
            ))
            .into_external_action(),
        )
        .unwrap();
    assert!(state.undo_timeline().unwrap());
    assert!(state.redo_timeline().unwrap());
    state.seek(24).unwrap();
    let before_ui_renders = renders();
    exercise_native_transition_curve_widget_clipboard(&mut state, occurrence, &parameter);
    assert_eq!(
        renders(),
        before_ui_renders,
        "UI authoring must not run native DSP"
    );
    state.seek(72).unwrap();
    let sequence = state.active_sequence().unwrap();
    let sequence: Sequence =
        serde_json::from_slice(&serde_json::to_vec(&sequence).unwrap()).unwrap();
    state.test_set_sequence(Some(sequence.clone()));
    let author_generation = state.project_author_generation();
    assert_eq!(
        sequence.video_transitions[0]
            .properties
            .property_by_address(&parameter)
            .unwrap()
            .1
            .keyframe_times(),
        vec![TimelineTime::ONE, TimelineTime::new(3, 1).unwrap()]
    );
    let expected_offset = |frame| {
        let property = sequence.video_transitions[0]
            .properties
            .property_by_address(&parameter)
            .unwrap()
            .1;
        let mondrian_core::PropertyValue::Double(value) =
            property.evaluate(TimelineTime::new(frame, 24).unwrap())
        else {
            panic!("Double offset");
        };
        value as f32 / 24.0
    };
    let runtime = PreviewProductionRuntime::<()>::try_new_boxed().unwrap();
    let mut outputs = 0;
    for frame in [30, 48, 66, 48] {
        state.seek(frame).unwrap();
        runtime.synchronize_transport_intent(state.preview_transport_intent());
        let snapshot = state.preview_execution_snapshot(Instant::now());
        let view = super::title::resolved(&runtime, &state, &snapshot, frame);
        assert_eq!(renders(), outputs, "preparation must not run native DSP");
        assert!(matches!(
            runtime.schedule_cpu_fallback(
                &snapshot,
                &view,
                resolution.width,
                resolution.height,
                false,
                PreviewCpuOutputTarget::WorkingGpu
            ),
            PreviewGpuFrameState::Loading
        ));
        let deadline = Instant::now() + Duration::from_secs(10);
        let actual = loop {
            if let Some(result) = runtime.cpu_fallback_task.as_ref().unwrap().try_poll() {
                match result {
                    PreviewCpuFallbackResult::SourceRequest(request) => {
                        runtime.execution.borrow_mut().set_pending(false);
                        runtime.observe_processor_source_request(*request);
                    }
                    PreviewCpuFallbackResult::Ready(ready) => {
                        let receipt = ready
                            .execution
                            .processor_feedback
                            .iter()
                            .find(|receipt| receipt.occurrence_id() == occurrence.into())
                            .unwrap();
                        assert!(matches!(
                            receipt.feedback.origin,
                            EffectProcessorExecutionOrigin::SupervisedChild { .. }
                        ));
                        let crate::app::preview_frame_store::PreviewViewerCpuFrame::Working(actual) =
                            ready.frame
                        else {
                            panic!("working output");
                        };
                        break actual;
                    }
                    PreviewCpuFallbackResult::Failed(failed) => panic!("{}", failed.reason),
                    _ => {}
                }
            }
            runtime.poll_finished_outcome(None);
            runtime.pump_processor_source_requests();
            assert!(
                Instant::now() < deadline,
                "native NLE source wait did not settle"
            );
            std::thread::sleep(Duration::from_millis(1));
        };
        outputs += 1;
        assert_native_pixels(&actual, frame, resolution, expected_offset(frame));
        assert_eq!(renders(), outputs, "one native Render per Preview output");
        for count in &calls {
            assert_eq!(
                count.load(Ordering::SeqCst),
                outputs,
                "each original endpoint once per output"
            );
        }
        runtime.retire_cpu_fallback_pending();
    }
    runtime.shutdown_and_wait();
    for frame in [30, 48, 66, 48] {
        let range = mondrian_export::preset::TimelineExportRange::WorkArea {
            start_frame: frame,
            end_frame_exclusive: frame + 1,
        };
        let prepared =
            mondrian_export::prepare_timeline_export_dependencies(&sequence, &[], range, false)
                .unwrap();
        let snapshot = mondrian_export::preset::TimelineExportSnapshot::captured(
            state.project_color_environment().clone(),
            sequence.clone(),
            vec![],
            Default::default(),
            range,
            prepared.execution_snapshot().clone(),
        );
        let result =
            mondrian_export::queue::export_visual_frame_validation(&snapshot, frame, resolution)
                .unwrap();
        outputs += 1;
        assert_native_pixels(
            &result.working_frame,
            frame,
            resolution,
            expected_offset(frame),
        );
        assert_eq!(renders(), outputs, "one native Render per Export output");
        for count in &calls {
            assert_eq!(
                count.load(Ordering::SeqCst),
                outputs,
                "no source replay or foreign cache"
            );
        }
    }
    assert_eq!(state.project_author_generation(), author_generation);
    let actions = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        actions.lines().filter(|a| *a == "OfxActionCreateInstance").count(),
        actions.lines().filter(|a| *a == "OfxActionDestroyInstance").count()
    );
    sources::exercise_media_and_title(&mut state, &sequence, &log);
}

fn exercise_native_transition_curve_widget_clipboard(
    state: &mut crate::app::AppState,
    occurrence: mondrian_core::VideoTransitionId,
    parameter: &mondrian_core::automation::AnimationParameterAddress,
) {
    use crate::app::product_action::{
        CurveClipboardOperation, ProductAction, VideoTransitionProductAction,
    };
    use crate::app_ui::panels::{build_dock_tree, AppUiPanelModels};
    use mondrian_ui_core::tree::WidgetTreeView;
    use mondrian_ui_core::types::{KeyCode, Modifiers, MouseButton, Rect};
    use mondrian_ui_core::{UiEvent, Widget};
    use mondrian_ui_events::EventRouter;
    use mondrian_ui_widgets::CurveEditor;
    use std::cell::RefCell;
    fn curve(widget: &dyn Widget) -> Option<&CurveEditor> {
        if let Some(editor) = widget.as_any().and_then(|any| any.downcast_ref()) {
            return Some(editor);
        }
        (0..widget.child_count()).find_map(|index| curve(widget.child(index)?))
    }
    let _theme = crate::app_ui::test_utils::theme_test_guard();
    assert!(state.selected_clips().is_empty());
    assert_eq!(
        state.selected_video_transition().unwrap().transition_id,
        occurrence
    );
    let before = state.active_sequence().unwrap().clone();
    let original = before.video_transitions[0]
        .properties
        .property_by_address(parameter)
        .unwrap()
        .1
        .channel(0)
        .unwrap()
        .keyframes()
        .to_vec();
    let history = state.authoring_history().unwrap().diagnostics().undo_entries;
    let mut dock = build_dock_tree(AppUiPanelModels::from_app_state(state));
    dock.layout(Rect::new(0.0, 0.0, 1280.0, 1600.0));
    let editor = curve(&dock).expect("actual native parameter Inspector curve");
    assert_eq!(editor.points().len(), original.len());
    let curve_id = editor.id();
    let point = editor.point_position(editor.points()[0]);
    let mut router = EventRouter::new(dock.id());
    let pending = RefCell::new(Vec::new());
    let dispatch = |action| pending.borrow_mut().push(action);
    let mut commands = Vec::new();
    // The FocusManager setter only changes routing metadata. A real pointer
    // route must also deliver FocusGained to the widget before selection keys.
    let events = [
        UiEvent::MouseDown {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    ]
    .into_iter()
    .chain(
        [KeyCode::A, KeyCode::C, KeyCode::X, KeyCode::V]
            .map(|key| UiEvent::KeyDown { key, modifiers: Modifiers::ctrl() }),
    );
    for event in events {
        router.route(event, &mut WidgetTreeView::new(&mut dock), &dispatch);
        for action in pending.take() {
            if let Some(ProductAction::VideoTransition(
                VideoTransitionProductAction::CurveClipboard(payload),
            )) = ProductAction::decode_external(&action).unwrap()
            {
                assert_eq!(payload.transition_id, occurrence);
                assert_eq!(&payload.parameter, parameter);
                commands.push(payload.operation);
            }
            state.dispatch_action(action).unwrap();
        }
    }
    assert_eq!(router.focused(), Some(curve_id));
    assert!(
        matches!(commands.as_slice(), [
        CurveClipboardOperation::Copy { keyframe_ids: copied },
        CurveClipboardOperation::Cut { keyframe_ids: cut },
        CurveClipboardOperation::Paste {},
    ] if copied.len() == original.len() && copied == cut),
        "actual clipboard commands: {commands:?}"
    );
    assert_eq!(
        state.authoring_history().unwrap().diagnostics().undo_entries,
        history + 2
    );
    let after = state.active_sequence().unwrap().clone();
    let pasted = after.video_transitions[0]
        .properties
        .property_by_address(parameter)
        .unwrap()
        .1
        .channel(0)
        .unwrap()
        .keyframes();
    assert_eq!(pasted.len(), original.len());
    for (source, actual) in original.iter().zip(pasted) {
        assert_ne!(source.id, actual.id);
        let mut expected = source.clone();
        expected.id = actual.id;
        assert_eq!(
            actual, &expected,
            "real native parameter keeps raw values, exact times and metadata"
        );
    }
    assert!(state.undo_timeline().unwrap());
    assert!(state.undo_timeline().unwrap());
    assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&before));
    assert!(state.redo_timeline().unwrap());
    assert!(state.redo_timeline().unwrap());
    assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&after));
}

fn assert_native_pixels(
    actual: &mondrian_renderer::CpuColorFrame,
    frame: i64,
    resolution: Resolution,
    offset_seconds: f32,
) {
    let actual = actual.rgba_f32();
    // Independent author-clock/association oracle; no graph or source-service replay.
    let time = frame as f32 / 24.0;
    let progress = (time - 1.0) / 2.0;
    assert_eq!(
        (actual.width, actual.height),
        (resolution.width, resolution.height)
    );
    assert_eq!(actual.alpha, ColorFrameAlpha::PremultipliedFloat);
    for (index, pixel) in actual.data.iter().enumerate() {
        let x = (index % resolution.width as usize) as f32;
        let y = (index / resolution.width as usize) as f32;
        let a = [
            0.5 * (time + offset_seconds + x / 8.0),
            0.5 * (-0.25 - y / 4.0),
            0.5 * (1.5 + (x + 3.0 * y) / 16.0),
            0.5,
        ];
        let b = [
            0.75 * (time - offset_seconds - 2.0 + 10.0 + x / 8.0),
            0.75 * (-1.25 - y / 4.0),
            0.75 * (2.5 + (x + 3.0 * y) / 16.0),
            0.75,
        ];
        let expected: [f32; 4] = std::array::from_fn(|i| a[i] * (1.0 - progress) + b[i] * progress);
        for (value, expected) in pixel.iter().zip(expected) {
            assert!(
                (value - expected).abs() <= 2e-6,
                "frame{frame}: {pixel:?} expected{expected}"
            );
        }
    }
}
