//! Authored child-Sequence images on General's original source service and bank.
use super::*;
use mondrian_core::{Resolution, SequenceId};
use mondrian_effects::{convert_alpha_sample, EffectProcessorControl};

const CHILD_RATE: Rational = Rational::FPS_30;
const CHILD_CANVAS: Resolution = Resolution { width: 224, height: 144 };

#[path = "upstream_nested_native_tests.rs"]
mod native_child;

fn child_frame(tick: i64) -> i64 {
    // Quarter parent-frame ticks -> covering child-frame cells. This explicit
    // identity placement oracle never calls the production nested time mapper.
    (tick * CHILD_RATE.num * RATE.den).div_euclid(4 * RATE.num * CHILD_RATE.den)
}

fn set_position(state: &mut AppState, clip: ClipId, xy: [f64; 2]) {
    let bag = state
        .active_sequence()
        .unwrap()
        .find_clip(clip)
        .unwrap()
        .intrinsic_parameter_bag();
    let parameter = bag
        .address_for_path(mondrian_timeline::clip::Transform2D::POSITION_PATH)
        .unwrap();
    let property = bag.property_by_address(&parameter).unwrap().1;
    if !property.is_animated()
        && matches!(property.static_value(), PropertyValue::Vec2(value)
        if f64::from(value.x) == xy[0] && f64::from(value.y) == xy[1])
    {
        return;
    }
    state
        .dispatch_action(
            ProductAction::Clip(ClipProductAction::WriteParameterValues(Box::new(
                ClipWriteParameterValuesPayload {
                    clip_id: clip,
                    writes: vec![ParameterValueWrite::Channels {
                        parameter,
                        channel_values: xy.into_iter().enumerate().collect(),
                    }],
                },
            )))
            .into_external_action(),
        )
        .unwrap();
}

fn child_sources(
    state: &AppState,
    child: SequenceId,
) -> BTreeMap<i64, mondrian_renderer::CpuColorFrame> {
    let sequence = state.sequence_by_id(child).unwrap();
    assert_eq!(sequence.settings.frame_rate, CHILD_RATE);
    assert_eq!(sequence.settings.resolution, CHILD_CANVAS);
    let denominator = RATE.num * CHILD_RATE.den;
    let end =
        (i64::from(SOURCE_FRAMES) * CHILD_RATE.num * RATE.den + denominator - 1) / denominator;
    let snapshot = crate::app::exporting::capture_timeline_export_snapshot(
        state,
        sequence.clone(),
        vec![],
        mondrian_export::preset::TimelineExportRange::WorkArea {
            start_frame: 0,
            end_frame_exclusive: end,
        },
        false,
    )
    .unwrap();
    let times = FRAMES
        .into_iter()
        .flat_map(|frame| [frame * 4, frame * 4 + 2, frame * 4 - 1])
        .map(child_frame)
        .collect::<std::collections::BTreeSet<_>>();
    let frames = times
        .into_iter()
        .map(|frame| {
            (
                frame,
                mondrian_export::queue::export_visual_frame_validation(
                    &snapshot,
                    frame,
                    CHILD_CANVAS,
                )
                .unwrap()
                .working_frame,
            )
        })
        .collect::<BTreeMap<_, _>>();
    assert_ne!(
        child_frame(FRAMES[1] * 4),
        child_frame(FRAMES[1] * 4 - 1),
        "past port crosses a child cell"
    );
    assert_ne!(
        child_frame(FRAMES[2] * 4),
        child_frame(FRAMES[2] * 4 + 2),
        "future port crosses a child cell"
    );
    let values = frames.values().collect::<Vec<_>>();
    assert!(
        values.windows(2).all(|pair| pair[0] != pair[1]),
        "real decoded child pictures distinguish cells"
    );
    assert!(
        values.iter().any(|frame| frame
            .rgba_f32()
            .data
            .iter()
            .any(|pixel| pixel[3] > 0. && pixel[3] < 1.)),
        "child Clip opacity exercises non-opaque input association"
    );
    frames
}

fn reference(
    state: &AppState,
    clip: ClipId,
    frame: i64,
    authored: f64,
    sources: &BTreeMap<i64, mondrian_renderer::CpuColorFrame>,
) -> mondrian_renderer::CpuColorFrame {
    use mondrian_renderer::*;
    let ticks = [frame * 4, frame * 4 + 2, frame * 4 - 1];
    let inputs = ticks.map(|tick| sources[&child_frame(tick)].rgba_f32());
    let prefix_enabled = state
        .active_sequence()
        .unwrap()
        .find_clip(clip)
        .unwrap()
        .effects
        .iter()
        .find(|node| node.effect_type == mondrian_effects::EffectType::BasicCorrection)
        .unwrap()
        .is_enabled;
    let gains = ticks.map(|tick| {
        if prefix_enabled {
            2_f32.powf(tick as f32 / (4 * EXPOSURE_END) as f32)
        } else {
            1.
        }
    });
    let mut output = inputs[0].clone();
    output.alpha = ColorFrameAlpha::StraightFloat;
    for (i, pixel) in output.data.iter_mut().enumerate() {
        let samples = inputs.each_ref().map(|input| {
            convert_alpha_sample(input.data[i], input.alpha, ColorFrameAlpha::StraightFloat)
                .unwrap()
        });
        for lane in 0..3 {
            pixel[lane] = (samples[0][lane] * gains[0]
                + 2. * samples[1][lane] * gains[1]
                + 3. * samples[2][lane] * gains[2])
                * (1. + authored) as f32;
        }
        // GeneralProbe declares this alpha for the complete child canvas,
        // including transparent child padding. It does not inherit source alpha.
        pixel[3] = 0.6;
    }
    let output = CpuColorFrame::working(output);
    let mut plain = state.active_sequence().unwrap().clone();
    strip_fixture_effects(plain.find_clip_mut(clip).unwrap());
    let program = PreparedVisualProgram::prepare(&plain).unwrap();
    let plan = evaluate_prepared_visual_program(
        &program,
        TimelineEvaluationRequest::export(FramePosition::new(frame, plain.time_base())),
    )
    .unwrap();
    let [TimelineRenderPlanElement::NestedSequence(nested)] = plan.elements.as_slice() else {
        panic!("one canonical Nested Clip");
    };
    let target = plain.settings.resolution;
    let transform = project_affine_to_sampled_extents(
        nested.transform,
        CHILD_CANVAS,
        CHILD_CANVAS,
        target,
        target,
    )
    .unwrap();
    let color = plain
        .settings
        .root_program_color_context(state.project_color_environment())
        .unwrap();
    composite_timeline_elements_color_frame(
        target.width,
        target.height,
        &[TimelineCompositeElement::Media(TimelineMediaLayer {
            frame: &output,
            opacity: nested.opacity,
            blend_mode: nested.blend_mode,
            transform,
            effect_graph: nested.effect_graph.clone(),
            frame_seed: nested.frame_seed,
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
    .unwrap()
}

fn verify(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    clip: ClipId,
    id: EffectId,
    authored: f64,
    sources: &BTreeMap<i64, mondrian_renderer::CpuColorFrame>,
    lifecycles: &mut Lifecycles,
) {
    let before = serde_json::to_value(state.export_sequences_snapshot()).unwrap();
    let snapshot = super::snapshot(state);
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
        for (i, (actual, expected)) in
            preview.rgba_f32().data.iter().zip(&expected.rgba_f32().data).enumerate()
        {
            let actual = associated_sample(*actual, preview.descriptor().alpha);
            let expected = associated_sample(*expected, expected_alpha);
            for lane in 0..4 {
                assert!(
                    (actual[lane] - expected[lane]).abs() < 2e-5,
                    "nested frame={frame},pixel={i},lane={lane}: {actual:?} != {expected:?}"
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
            "original nested Preview/Export working pixels"
        );
        assert_eq!(feedback.len(), 1);
        let receipt = feedback.iter().next().unwrap();
        assert_eq!(receipt.occurrence_id(), id.into());
        assert_eq!(
            [receipt.preparation.width, receipt.preparation.height],
            [CHILD_CANVAS.width, CHILD_CANVAS.height],
            "bank retains child canvas, distinct from parent and media"
        );
        lifecycles.observe(receipt);
        assert_eq!(
            serde_json::to_value(state.export_sequences_snapshot()).unwrap(),
            before,
            "rendering cannot mutate the parent or reachable child author state"
        );
    }
    lifecycles.publish(runtime);
}

struct NestedFixture {
    state: AppState,
    clip: ClipId,
    child: SequenceId,
    source_clip: ClipId,
    id: EffectId,
    correction: EffectId,
    parameter: AnimationParameterAddress,
    directory: tempfile::TempDir,
}

fn fixture() -> NestedFixture {
    let (binary, kind) = register_general_fixture();
    let directory = tempfile::tempdir().unwrap();
    let source = encode_media(directory.path());
    let info = mondrian_media::probe_media_info(&source).unwrap();
    assert_eq!(info.primary_video().unwrap().frame_rate, RATE);
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.path().join("nested.mdp"),
            "General real nested source",
            CANVAS[0],
            CANVAS[1],
            RATE,
        )
        .unwrap();
    state
        .dispatch_action(
            ProductAction::Viewer(ViewerProductAction::SetPreviewResolutionScale(
                ViewerSetPreviewResolutionScalePayload { scale: 1. },
            ))
            .into_external_action(),
        )
        .unwrap();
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
    let source_clip = state.active_sequence().unwrap().video_tracks[0].clips[0].id;
    let bag = state
        .active_sequence()
        .unwrap()
        .find_clip(source_clip)
        .unwrap()
        .intrinsic_parameter_bag();
    let parameter = bag
        .address_for_path(mondrian_timeline::clip::Transform2D::OPACITY_PATH)
        .unwrap();
    let value = PropertyValue::Float(0.5);
    if bag.property_by_address(&parameter).unwrap().1.static_value() != &value {
        state
            .dispatch_action(
                ProductAction::Clip(ClipProductAction::WriteParameterValues(Box::new(
                    ClipWriteParameterValuesPayload {
                        clip_id: source_clip,
                        writes: vec![ParameterValueWrite::Value { parameter, value }],
                    },
                )))
                .into_external_action(),
            )
            .unwrap();
    }
    set_position(&mut state, source_clip, [0., 0.]);
    let selection = crate::app::selection::resolve_clip_selection(
        state.active_sequence().unwrap(),
        source_clip,
    )
    .unwrap();
    state.replace_clip_selection(vec![selection]);
    state
        .dispatch_action(
            ProductAction::Timeline(TimelineProductAction::PrecomposeSelection(
                TimelinePrecomposeSelectionPayload { name: "Actual source child".into() },
            ))
            .into_external_action(),
        )
        .unwrap();
    let clip = state.primary_selected_clip().unwrap().clip_id;
    let child = state
        .active_sequence()
        .unwrap()
        .find_clip(clip)
        .unwrap()
        .nested_sequence_id()
        .unwrap();
    let nested = state.sequence_by_id(child).unwrap();
    let mut settings = nested.settings.clone();
    settings.frame_rate = CHILD_RATE;
    settings.resolution = CHILD_CANVAS;
    settings.preview.resolution_scale = 1.;
    state
        .update_sequence_identity_and_settings(child, nested.name.clone(), settings)
        .unwrap();
    install_temporal_plugin_catalog(
        &mut state,
        &binary,
        &kind,
        &directory.path().join("preferences.json"),
        crate::openfx_host::OpenFxContext::General,
    );
    let correction = state
        .add_effect_to_clip(clip, mondrian_effects::EffectType::BasicCorrection)
        .unwrap();
    let node = effect(&state, clip, correction);
    for name in ["contrast", "saturation"] {
        let parameter = node
            .properties
            .unique_address_for_parameter_id(
                &mondrian_effects::EffectType::BasicCorrection.parameter_id(name).unwrap(),
            )
            .unwrap();
        let value = PropertyValue::Float(1.);
        if node.properties.property_by_address(&parameter).unwrap().1.static_value() != &value {
            state
                .dispatch_action(
                    ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(
                        Box::new(VisualEffectSetParameterValuePayload {
                            clip_id: clip,
                            effect_id: correction,
                            write: ParameterValueWrite::Value { parameter, value },
                        }),
                    ))
                    .into_external_action(),
                )
                .unwrap();
        }
    }
    let exposure = node
        .properties
        .unique_address_for_parameter_id(
            &mondrian_effects::EffectType::BasicCorrection.parameter_id("exposure").unwrap(),
        )
        .unwrap();
    for (frame, value) in [(0, 0.), (EXPOSURE_END, 1.)] {
        state
            .dispatch_action(
                ProductAction::VisualEffect(VisualEffectProductAction::EditNumericCurve(Box::new(
                    VisualEffectEditNumericCurvePayload {
                        clip_id: clip,
                        effect_id: correction,
                        parameter: exposure.clone(),
                        edit: ClipCurveEditPayload::Upsert {
                            keyframe_id: None,
                            point: ClipCurveAuthorPoint {
                                time: TimelineTime::new(frame * RATE.den, RATE.num).unwrap(),
                                value: AnimationChannelValue::Number(value),
                            },
                        },
                    },
                )))
                .into_external_action(),
            )
            .unwrap();
    }
    let node = effect(&state, clip, correction);
    let nonlinear = node
        .properties
        .property_by_address(&exposure)
        .unwrap()
        .1
        .channel(0)
        .unwrap()
        .keyframes()
        .iter()
        .filter(|key| {
            key.interp_in != KeyframeInterpolation::Linear
                || key.interp_out != KeyframeInterpolation::Linear
        })
        .map(|key| key.id)
        .collect::<Vec<_>>();
    if !nonlinear.is_empty() {
        state
            .dispatch_action(
                ProductAction::VisualEffect(VisualEffectProductAction::EditNumericCurve(Box::new(
                    VisualEffectEditNumericCurvePayload {
                        clip_id: clip,
                        effect_id: correction,
                        parameter: exposure,
                        edit: ClipCurveEditPayload::SetInterpolations {
                            keyframe_ids: nonlinear,
                            interpolation: mondrian_core::automation::InterpolationType::Linear,
                        },
                    },
                )))
                .into_external_action(),
            )
            .unwrap();
    }
    let (id, parameter) = connect_general_fixture(&mut state, clip, kind);
    if effect(&state, clip, correction).is_enabled {
        state
            .dispatch_action(
                ProductAction::VisualEffect(VisualEffectProductAction::SetEnabled(
                    VisualEffectSetEnabledPayload {
                        clip_id: clip,
                        effect_id: correction,
                        enabled: false,
                    },
                ))
                .into_external_action(),
            )
            .unwrap();
    }
    NestedFixture {
        state,
        clip,
        child,
        source_clip,
        id,
        correction,
        parameter,
        directory,
    }
}

#[test]
#[ignore = "requires same-source normal Product, FFmpeg and OCIO; actual current nested source"]
fn nested_current_source_materializes_cpu_working_pixels() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification("nested_current_source_materializes_cpu_working_pixels");
    let NestedFixture {
        mut state, clip, child, id, directory: _directory, ..
    } = fixture();
    state
        .dispatch_action(
            ProductAction::VisualEffect(VisualEffectProductAction::SetEnabled(
                VisualEffectSetEnabledPayload { clip_id: clip, effect_id: id, enabled: false },
            ))
            .into_external_action(),
        )
        .unwrap();
    let sources = child_sources(&state, child);
    let before = serde_json::to_value(state.export_sequences_snapshot()).unwrap();
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        for frame in FRAMES {
            let evaluation = resolve_evaluation(runtime, &mut state, frame, None);
            assert_eq!(evaluation.elements.len(), 1);
            let ResolvedPreviewElement::Media { frame: nested, .. } = &evaluation.elements[0]
            else {
                panic!("original materialized nested image");
            };
            let actual =
                nested.working_payload().expect("the CPU child producer owns working pixels");
            let expected = &sources[&child_frame(frame * 4)];
            assert_eq!(nested.logical_resolution(), CHILD_CANVAS);
            assert_eq!(
                [actual.descriptor().width, actual.descriptor().height],
                [CHILD_CANVAS.width, CHILD_CANVAS.height]
            );
            assert_eq!(actual.rgba_f32().sampling, expected.rgba_f32().sampling);
            assert_eq!(
                actual.rgba_f32().color_space,
                expected.rgba_f32().color_space
            );
            for (index, (a, b)) in
                actual.rgba_f32().data.iter().zip(&expected.rgba_f32().data).enumerate()
            {
                let a = associated_sample(*a, actual.descriptor().alpha);
                let b = associated_sample(*b, expected.descriptor().alpha);
                for lane in 0..4 {
                    assert!(
                        (a[lane] - b[lane]).abs() < 2e-5,
                        "current nested frame={frame},pixel={index},lane={lane}: {a:?} != {b:?}"
                    );
                }
            }
            assert_eq!(
                serde_json::to_value(state.export_sequences_snapshot()).unwrap(),
                before
            );
        }
    });
    state.close_project().unwrap();
}

#[test]
#[ignore = "requires GeneralProbe upstream, same-source normal Product, FFmpeg and OCIO; actual nested sources"]
fn general_upstream_real_nested_sequence_uses_original_preview_and_export_sources() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification(
        "general_upstream_real_nested_sequence_uses_original_preview_and_export_sources",
    );
    let NestedFixture {
        mut state,
        clip,
        child,
        source_clip,
        id,
        correction,
        parameter,
        directory,
    } = fixture();
    let parent = state.active_sequence().unwrap().id;
    let sources = child_sources(&state, child);
    let (owners, changed) = with_preview_runtime(|runtime| {
        let mut lifecycles = Lifecycles { phase: "nested_live", ..Default::default() };
        // Bare child input retains its declared alpha. Enabling the existing
        // exposure consumer then exercises its explicit input conversion.
        verify(
            runtime,
            &mut state,
            clip,
            id,
            0.5,
            &sources,
            &mut lifecycles,
        );
        state
            .dispatch_action(
                ProductAction::VisualEffect(VisualEffectProductAction::SetEnabled(
                    VisualEffectSetEnabledPayload {
                        clip_id: clip,
                        effect_id: correction,
                        enabled: true,
                    },
                ))
                .into_external_action(),
            )
            .unwrap();
        verify(
            runtime,
            &mut state,
            clip,
            id,
            0.5,
            &sources,
            &mut lifecycles,
        );
        set_value(&mut state, clip, id, &parameter, 0.875);
        verify(
            runtime,
            &mut state,
            clip,
            id,
            0.875,
            &sources,
            &mut lifecycles,
        );
        state.switch_active_sequence(child).unwrap();
        set_position(&mut state, source_clip, [13., -7.]);
        state.switch_active_sequence(parent).unwrap();
        let changed = child_sources(&state, child);
        assert_ne!(
            sources, changed,
            "child author edit changes the independent source pictures"
        );
        verify(
            runtime,
            &mut state,
            clip,
            id,
            0.875,
            &changed,
            &mut lifecycles,
        );
        state.switch_active_sequence(child).unwrap();
        assert!(state.undo_timeline().unwrap());
        state.switch_active_sequence(parent).unwrap();
        verify(
            runtime,
            &mut state,
            clip,
            id,
            0.875,
            &sources,
            &mut lifecycles,
        );
        state.switch_active_sequence(child).unwrap();
        assert!(state.redo_timeline().unwrap());
        state.switch_active_sequence(parent).unwrap();
        verify(
            runtime,
            &mut state,
            clip,
            id,
            0.875,
            &changed,
            &mut lifecycles,
        );
        (lifecycles.owners, changed)
    });
    let before = serde_json::to_value(state.export_sequences_snapshot()).unwrap();
    let saved = directory.path().join("reopened.mdp");
    state.save_project_file_as(saved.clone()).unwrap();
    state.close_project().unwrap();
    drop(state);
    let mut reopened = AppState::new();
    pin_standard_execution_resources(&mut reopened);
    reopened.open_project_file(saved).unwrap();
    assert_eq!(reopened.active_sequence().unwrap().id, parent);
    assert_eq!(
        serde_json::to_value(reopened.export_sequences_snapshot()).unwrap(),
        before
    );
    with_preview_runtime(|runtime| {
        let mut lifecycles = Lifecycles { phase: "nested_reopened", ..Default::default() };
        verify(
            runtime,
            &mut reopened,
            clip,
            id,
            0.875,
            &changed,
            &mut lifecycles,
        );
        assert!(
            lifecycles.owners.keys().all(|owner| !owners.contains_key(owner)),
            "fresh Runtime cannot reuse retired nested processor owners"
        );
    });
    reopened.close_project().unwrap();
}

#[test]
#[ignore = "requires GeneralProbe upstream, same-source normal Product, FFmpeg and OCIO; actual nested source-wait cancellation"]
fn general_upstream_nested_seek_cancels_original_child_source_wait_and_recovers() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification(
        "general_upstream_nested_seek_cancels_original_child_source_wait_and_recovers",
    );
    let NestedFixture {
        mut state,
        clip,
        child,
        id,
        correction,
        directory: _directory,
        ..
    } = fixture();
    assert_eq!(
        state.active_sequence().unwrap().find_clip(clip).unwrap().nested_sequence_id(),
        Some(child)
    );
    state
        .dispatch_action(
            ProductAction::VisualEffect(VisualEffectProductAction::SetEnabled(
                VisualEffectSetEnabledPayload {
                    clip_id: clip,
                    effect_id: correction,
                    enabled: true,
                },
            ))
            .into_external_action(),
        )
        .unwrap();
    let sources = child_sources(&state, child);
    let kind = effect(&state, clip, id).effect_type.clone();
    let authored = serde_json::to_value(state.export_sequences_snapshot()).unwrap();
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let mut lifecycles = Lifecycles {
            phase: "nested_seek_recovery",
            ..Default::default()
        };
        let canceled_frames = [FRAMES[2], FRAMES[1], FRAMES[2]];
        for frame in canceled_frames {
            // This fixture's only physical source belongs to the child Sequence.
            // The original helper withholds a real media dependency response
            // from the native invocation, then retires it through public Seek.
            // This does not claim cancellation inside running child plugin DSP.
            cancel_temporal_source_wait(runtime, &mut state, &kind, frame, FRAMES[0], |state| {
                verify(runtime, state, clip, id, 0.5, &sources, &mut lifecycles);
            });
            assert_eq!(
                serde_json::to_value(state.export_sequences_snapshot()).unwrap(),
                authored,
                "nested source cancellation preserves every frozen Sequence's author state"
            );
        }
        assert_eq!(lifecycles.calls, canceled_frames.len() * FRAMES.len());
    });
    state.close_project().unwrap();
}

/// Mirrors the owned GeneralProbe gate, not a production control/parameter API.
struct NativeRenderGate {
    path: PathBuf,
    entered: PathBuf,
    aborted: PathBuf,
    arm: Vec<u8>,
}

impl NativeRenderGate {
    fn arm(frame: i64, authored: f64) -> Self {
        let path = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERAL_RENDER_GATE").unwrap());
        let token = uuid::Uuid::new_v4();
        let suffix = token.simple().to_string();
        let witness_path = |extension: &str| {
            let mut name = path.as_os_str().to_os_string();
            name.push(format!(".{suffix}.{extension}"));
            PathBuf::from(name)
        };
        let mut arm = b"MOFXGATE".to_vec();
        arm.extend_from_slice(token.as_bytes());
        arm.extend_from_slice(&(frame as f64).to_le_bytes());
        arm.extend_from_slice(&authored.to_le_bytes());
        std::fs::write(&path, &arm).unwrap();
        Self {
            entered: witness_path("entered"),
            aborted: witness_path("aborted"),
            path,
            arm,
        }
    }

    fn witness(&self, path: &std::path::Path, magic: &[u8; 8]) -> Option<[u8; 36]> {
        use std::io::Read;
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => panic!("native gate witness: {error}"),
        };
        // A partially written record may be observed before its writer closes.
        // Never read an unbounded plugin file, including a malformed record.
        let mut bytes = Vec::with_capacity(77);
        file.take(77).read_to_end(&mut bytes).unwrap();
        if bytes.len() < 76 {
            return None;
        }
        assert_eq!(bytes.len(), 76);
        assert_eq!(&bytes[..8], magic);
        assert_eq!(&bytes[8..40], &self.arm[8..]);
        Some(bytes[40..].try_into().unwrap())
    }

    fn take_entry(&self) -> Option<[u8; 36]> {
        let owner = self.witness(&self.entered, b"MOFXENTR")?;
        assert!(self.witness(&self.aborted, b"MOFXABRT").is_none());
        assert_eq!(std::fs::read(&self.path).unwrap(), self.arm);
        std::fs::remove_file(&self.path).unwrap();
        Some(owner)
    }

    fn await_entry(&self, runtime: &PreviewProductionRuntime<()>, state: &AppState) -> [u8; 36] {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            runtime.poll_playback_work(None, state.preview_transport_intent());
            if let Some(owner) = self.take_entry() {
                return owner;
            }
            assert!(
                runtime.cpu_fallback_failure.borrow().is_none(),
                "native Render failed before entry witness"
            );
            assert!(
                runtime.cpu_fallback_in_flight.borrow().is_some(),
                "native invocation completed before the Render gate"
            );
            assert!(
                Instant::now() < deadline,
                "native Render entry never arrived"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn await_abort(&self, expected_owner: [u8; 36]) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(owner) = self.witness(&self.aborted, b"MOFXABRT") {
                assert_eq!(
                    owner, expected_owner,
                    "the entered native worker must observe abort"
                );
                return;
            }
            assert!(
                Instant::now() < deadline,
                "entered Render did not acknowledge cooperative abort"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
#[ignore = "requires GeneralProbe render gate, same-source normal Product, FFmpeg and OCIO"]
fn general_upstream_nested_seek_aborts_entered_native_render_with_live_images() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    enter_qualification(
        "general_upstream_nested_seek_aborts_entered_native_render_with_live_images",
    );
    let NestedFixture {
        mut state,
        clip,
        child,
        id,
        correction,
        parameter,
        directory: _directory,
        ..
    } = fixture();
    state
        .dispatch_action(
            ProductAction::VisualEffect(VisualEffectProductAction::SetEnabled(
                VisualEffectSetEnabledPayload {
                    clip_id: clip,
                    effect_id: correction,
                    enabled: true,
                },
            ))
            .into_external_action(),
        )
        .unwrap();
    let sources = child_sources(&state, child);
    let kind = effect(&state, clip, id).effect_type.clone();
    with_preview_runtime(|runtime| {
        runtime.apply_resource_decision(&state.execution_resource_decision().preview);
        let mut lifecycles = Lifecycles {
            phase: "nested_render_recovery",
            ..Default::default()
        };
        // Each tag is a real, unique author value. Even a late older worker
        // cannot produce a witness for the next invocation's frame/tag/token.
        let cases = [(FRAMES[2], 0.25), (FRAMES[1], 0.5), (FRAMES[2], 0.75)];
        for (frame, value) in cases {
            set_value(&mut state, clip, id, &parameter, value);
            let authored = serde_json::to_value(state.export_sequences_snapshot()).unwrap();
            let gate = NativeRenderGate::arm(frame, value);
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
                    verify(runtime, state, clip, id, value, &sources, &mut lifecycles);
                },
            );
            assert_eq!(
                serde_json::to_value(state.export_sequences_snapshot()).unwrap(),
                authored
            );
        }
        assert_eq!(lifecycles.calls, cases.len() * FRAMES.len());
    });
    state.close_project().unwrap();
}
