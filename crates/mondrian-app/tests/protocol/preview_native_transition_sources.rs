//! Real decoder/title producers behind the same native Transition occurrence.
use super::*;
use mondrian_core::{BasicTitle, Keyframe, PropertyMutation, PropertyValue};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Completion {
    Pixels,
    SourceErrorThenRecover,
    CancelThenSeek,
}

/// References render each endpoint without any Transition or native processor.
/// Explicit fixture clocks and associated-alpha algebra supply the independent
/// temporal/routing oracle; the native service never supplies reference pixels.
fn reference(
    state: &AppState,
    sequence: &Sequence,
    frame: i64,
) -> mondrian_renderer::CpuColorFrame {
    let render_endpoint = |index: usize, source_frame: i64| {
        let mut plain = sequence.clone();
        plain.video_transitions.clear();
        plain.video_tracks[0].clips = vec![sequence.video_tracks[0].clips[index].clone()].into();
        export_frame(state, plain, source_frame).unwrap()
    };
    // SampleOffset is -12 native frames on the explicit 24 fps Sequence.
    let from = render_endpoint(0, frame - 12);
    let to = render_endpoint(1, frame + 12);
    let from = from.rgba_f32();
    let to = to.rgba_f32();
    assert!(
        from.data.iter().any(|pixel| pixel[3] > 0.0),
        "actual decoded source"
    );
    assert!(
        to.data.iter().any(|pixel| pixel[3] > 0.0 && pixel[3] < 1.0),
        "actual translucent title glyphs"
    );
    let progress = frame as f32 / 24.0 - 0.5;
    let associated = |pixel, alpha| {
        mondrian_effects::convert_alpha_sample(pixel, alpha, ColorFrameAlpha::PremultipliedFloat)
            .unwrap()
    };
    let data = from
        .data
        .iter()
        .zip(&to.data)
        .map(|(a, b)| {
            let a = associated(*a, from.alpha);
            let b = associated(*b, to.alpha);
            std::array::from_fn(|lane| a[lane] * (1.0 - progress) + b[lane] * progress)
        })
        .collect();
    mondrian_renderer::CpuColorFrame::working(mondrian_core::WorkingRgbaF32Frame {
        width: from.width,
        height: from.height,
        sampling: from.sampling,
        color_space: from.color_space,
        alpha: ColorFrameAlpha::PremultipliedFloat,
        data,
    })
}

fn export_frame(
    state: &AppState,
    sequence: Sequence,
    frame: i64,
) -> Result<mondrian_renderer::CpuColorFrame, String> {
    let resolution = sequence.settings.resolution;
    let range = mondrian_export::preset::TimelineExportRange::WorkArea {
        start_frame: frame,
        end_frame_exclusive: frame + 1,
    };
    let snapshot = crate::app::exporting::capture_timeline_export_snapshot(
        state,
        sequence,
        vec![],
        range,
        false,
    )?;
    mondrian_export::queue::export_visual_frame_validation(&snapshot, frame, resolution)
        .map(|result| result.working_frame)
}

fn assert_pixels(
    actual: &mondrian_renderer::CpuColorFrame,
    expected: &mondrian_renderer::CpuColorFrame,
) {
    let actual = actual.rgba_f32();
    let expected = expected.rgba_f32();
    assert_eq!(
        (
            actual.width,
            actual.height,
            actual.sampling,
            actual.alpha,
            actual.color_space
        ),
        (
            expected.width,
            expected.height,
            expected.sampling,
            expected.alpha,
            expected.color_space
        )
    );
    assert_eq!(actual.data.len(), expected.data.len());
    for (a, e) in actual.data.iter().zip(&expected.data) {
        for lane in 0..4 {
            assert!(
                (a[lane] - e[lane]).abs() <= 3e-6,
                "native source pixel {a:?} != {e:?}"
            );
        }
    }
}

pub(super) fn exercise_media_and_title(
    state: &mut AppState,
    original: &Sequence,
    log: &std::path::Path,
) {
    use crate::app::product_action::{
        ProductAction, VideoTransitionCreateRegisteredPayload, VideoTransitionHandlePolicy,
        VideoTransitionProductAction, VideoTransitionSetParameterValuePayload,
    };
    use crate::app::ui_actions::ParameterValueWrite;
    let VideoTransitionType::External { definition_id } =
        &original.video_transitions[0].transition_type
    else {
        panic!("Catalog native transition");
    };
    // Select an installed concrete family for this Latin-text fixture. Project
    // defaults and intentionally missing-family refusal tests are independent.
    let text = "Native temporal title";
    let mut fonts = fontdb::Database::new();
    fonts.load_system_fonts();
    let family = fonts
        .faces()
        .find_map(|candidate| {
            let family = &candidate.families.first()?.0;
            let face = fonts.query(&fontdb::Query {
                families: &[fontdb::Family::Name(family)],
                ..Default::default()
            })?;
            let covers_text = fonts
                .with_face_data(face, |bytes, index| {
                    ttf_parser::Face::parse(bytes, index).is_ok_and(|face| {
                        text.chars()
                            .filter(|c| !c.is_whitespace())
                            .all(|c| face.glyph_index(c).is_some())
                    })
                })
                .unwrap_or(false);
            covers_text.then(|| family.clone())
        })
        .expect("native title fixture requires an installed font covering its text");
    drop(fonts);
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("native-transition-history.mkv");
    std::fs::write(
        &path,
        include_bytes!("../fixtures/registered-preview-history.mkv"),
    )
    .unwrap();
    let path = path.canonicalize().unwrap();
    let library = AssetLibrary::open(root.path().join("library")).unwrap();
    let asset = commit_preview_test_media(
        &library,
        path.clone(),
        mondrian_media::probe_media_info(&path).unwrap(),
    );
    state.test_set_asset_library(Some(library));
    let renders = || {
        std::fs::read_to_string(log)
            .unwrap()
            .lines()
            .filter(|line| *line == "OfxImageEffectActionRender")
            .count()
    };
    for completion in [
        Completion::Pixels,
        Completion::SourceErrorThenRecover,
        Completion::CancelThenSeek,
    ] {
        let mut sequence = Sequence::new(format!("Native media/title {completion:?}"));
        sequence.settings = original.settings.clone();
        sequence.settings.resolution = Resolution { width: 320, height: 180 };
        // Retain the negotiated package/working-space pair inherited above.
        sequence.settings.color.input.auto_tone_map_media = false;
        let mut media = Clip::new(asset, TimelineTime::ZERO, TimelineTime::ONE).unwrap();
        media.media_interpretation_mut().unwrap().color_space_override = Some(ColorSpace::Rec709);
        let mut title = Clip::new_basic_title(
            text,
            &family,
            TimelineTime::ONE,
            TimelineTime::new(3, 1).unwrap(),
        )
        .unwrap();
        for (time, size) in [(TimelineTime::ZERO, 20.0), (TimelineTime::ONE, 56.0)] {
            title
                .apply_property_mutation(PropertyMutation::SetKeyframe {
                    path: BasicTitle::FONT_SIZE_PATH.into(),
                    keyframe: Keyframe::linear(time, PropertyValue::Float(size)),
                })
                .unwrap();
        }
        title
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: BasicTitle::FILL_PATH.into(),
                value: PropertyValue::Color(Color { r: 2.0, g: -0.25, b: 1.5, a: 0.6 }),
            })
            .unwrap();
        let (left_clip_id, right_clip_id) = (media.id, title.id);
        sequence.video_tracks[0].clips = vec![media, title].into();
        state.test_set_sequence(Some(sequence));
        state
            .dispatch_action(
                ProductAction::VideoTransition(VideoTransitionProductAction::CreateRegistered(
                    VideoTransitionCreateRegisteredPayload {
                        definition_key: definition_id.clone(),
                        left_clip_id,
                        right_clip_id,
                        requested_range: TimelineTimeRange::new(
                            TimelineTime::new(1, 2).unwrap(),
                            TimelineTime::ONE,
                        )
                        .unwrap(),
                        handle_policy: VideoTransitionHandlePolicy::Reject,
                    },
                ))
                .into_external_action(),
            )
            .unwrap();
        let transition = &state.active_sequence().unwrap().video_transitions[0];
        let occurrence = transition.id;
        let parameter = transition.properties.iter().next().unwrap().1.address();
        state
            .dispatch_action(
                ProductAction::VideoTransition(VideoTransitionProductAction::SetParameterValue(
                    Box::new(VideoTransitionSetParameterValuePayload {
                        transition_id: occurrence,
                        write: ParameterValueWrite::Value {
                            parameter,
                            value: PropertyValue::Double(-12.0),
                        },
                    }),
                ))
                .into_external_action(),
            )
            .unwrap();
        let sequence = state.active_sequence().unwrap().clone();
        let generation = state.project_author_generation();
        let runtime = PreviewProductionRuntime::<()>::try_new_boxed().unwrap();
        let frames: &[i64] = if completion == Completion::Pixels {
            &[18, 24, 30, 24]
        } else {
            &[18, 30]
        };
        for (attempt, &frame) in frames.iter().enumerate() {
            let before = renders();
            let expected = reference(state, &sequence, frame);
            assert_eq!(
                renders(),
                before,
                "endpoint reference contains no native processor"
            );
            state.seek(frame).unwrap();
            runtime.synchronize_transport_intent(state.preview_transport_intent());
            let snapshot = state.preview_execution_snapshot(Instant::now());
            let view = super::super::title::resolved(&runtime, state, &snapshot, frame);
            assert_eq!(renders(), before, "preparation never executes native DSP");
            let resolution = sequence.settings.resolution;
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
            let mut waited = false;
            let mut injected = false;
            loop {
                if let Some(result) = runtime.cpu_fallback_task.as_ref().unwrap().try_poll() {
                    match result {
                        PreviewCpuFallbackResult::SourceRequest(mut request) => {
                            waited = true;
                            assert_eq!(
                                renders(),
                                before + 1,
                                "one entered native invocation waits for its original producer"
                            );
                            if attempt == 0 && completion == Completion::SourceErrorThenRecover {
                                let done = request.poll(|_, _| {
                                    injected = true;
                                    crate::app::preview_timeline_execution::PreviewTimelineMediaFrame::Unavailable {
                                        reason: crate::app::preview_unavailability::PreviewUnavailability::failed(
                                            PreviewOutputStage::TimelineComposite, "owned native media producer failure"),
                                    }
                                }, |_| crate::app::preview_timeline_execution::PreviewTimelineTitleFrame::Pending,
                                |_| crate::app::preview_title_task::PreviewTitleMetadataOutcome::Pending);
                                if done {
                                    assert!(injected);
                                    continue;
                                }
                            }
                            runtime.execution.borrow_mut().set_pending(false);
                            runtime.observe_processor_source_request(*request);
                            if attempt == 0 && completion == Completion::CancelThenSeek {
                                runtime.invalidate_preview_generation();
                                break;
                            }
                        }
                        PreviewCpuFallbackResult::Ready(ready) => {
                            assert!(waited);
                            assert!(
                                !(attempt == 0 && completion == Completion::SourceErrorThenRecover)
                            );
                            let crate::app::preview_frame_store::PreviewViewerCpuFrame::Working(
                                actual,
                            ) = ready.frame
                            else {
                                panic!("working output");
                            };
                            assert_pixels(&actual, &expected);
                            assert_eq!(
                                ready
                                    .execution
                                    .processor_feedback
                                    .iter()
                                    .filter(|receipt| receipt.occurrence_id()
                                        == sequence.video_transitions[0].id.into())
                                    .count(),
                                1
                            );
                            assert!(ready.execution.processor_feedback.iter().any(
                                |receipt| receipt.occurrence_id()
                                    == sequence.video_transitions[0].id.into()
                                    && matches!(
                                        receipt.feedback.origin,
                                        EffectProcessorExecutionOrigin::SupervisedChild { .. }
                                    )
                            ));
                            break;
                        }
                        PreviewCpuFallbackResult::Failed(failed) => {
                            assert!(
                                attempt == 0 && completion == Completion::SourceErrorThenRecover,
                                "{}",
                                failed.reason
                            );
                            assert!(injected);
                            assert!(
                                failed.reason.contains("owned native media producer failure"),
                                "{}",
                                failed.reason
                            );
                            break;
                        }
                        _ => {}
                    }
                }
                runtime.poll_finished_outcome(None);
                runtime.pump_processor_source_requests();
                assert!(
                    Instant::now() < deadline,
                    "native media/title producer did not settle: {completion:?}"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
            runtime.retire_cpu_fallback_pending();
            assert_eq!(
                renders(),
                before + 1,
                "no DSP replay during source waiting/recovery"
            );
        }
        assert!(
            runtime.shutdown_and_wait().all_workers_terminated(),
            "all Preview owners must retire"
        );
        for &frame in frames {
            let before = renders();
            let expected = reference(state, &sequence, frame);
            let actual = export_frame(state, sequence.clone(), frame).unwrap();
            assert_pixels(&actual, &expected);
            assert_eq!(
                renders(),
                before + 1,
                "one Render per complete Export output"
            );
        }
        assert_eq!(
            state.project_author_generation(),
            generation,
            "processing never authors"
        );
        let actions = std::fs::read_to_string(log).unwrap();
        assert_eq!(
            actions.lines().filter(|line| *line == "OfxActionCreateInstance").count(),
            actions.lines().filter(|line| *line == "OfxActionDestroyInstance").count()
        );
    }
    state.test_set_asset_library(None);
    root.close().unwrap();
}
