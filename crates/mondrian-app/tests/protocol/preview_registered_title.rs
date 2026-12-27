//! Original registered title inputs on the actual Runtime/CPU source handoff.
use super::*;
use crate::app::preview_cpu_fallback_task::{PreviewCpuFallbackResult, PreviewCpuOutputTarget};
use mondrian_core::{
    BasicTitle, Keyframe, PropertyMutation, PropertyValue, TimelineTime, TimelineTimeRange,
};
use mondrian_effects::{EffectRenderOp, EffectTemporalInputExtent, EffectTemporalSpan};
use mondrian_timeline::{Track, VideoTransition, VideoTransitionType};

pub(super) fn resolved(
    runtime: &PreviewProductionRuntime<()>,
    state: &AppState,
    snapshot: &PreviewExecutionSnapshot<'_>,
    frame: i64,
) -> ResolvedPlanView {
    let sequence = state.active_sequence().unwrap();
    let size = sequence.settings.resolution;
    let color = sequence
        .settings
        .root_program_color_context(state.project_color_environment())
        .unwrap();
    let key = FrameEvaluationKey {
        sequence_id: sequence.id,
        sequence_revision: sequence.revision,
        author_generation: snapshot.authoring().unwrap().author_generation(),
        frame,
        width: size.width,
        height: size.height,
        runtime_scale: snapshot.transport().runtime_scale(),
        raster_requirement: PreviewRasterRequirement::Viewer,
        display_color_space: ColorSpace::Srgb,
        display_contract_identity: None,
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let evaluation =
        loop {
            runtime.poll_playback_work(None, snapshot.transport().intent());
            match runtime.acquire_frame_evaluation(
                snapshot,
                state,
                sequence,
                frame,
                size.width,
                size.height,
                color.clone(),
                key,
            ) {
                FrameResolutionOutcome::Ready(value) => break value,
                FrameResolutionOutcome::Pending(_) => {}
                FrameResolutionOutcome::Unavailable(reason) => {
                    panic!("title resolution: {}", reason.detail())
                }
                FrameResolutionOutcome::Empty => panic!("nonempty title fixture"),
            }
            assert!(Instant::now() < deadline,
            "frame {frame} preparation timed out; source waits={}, title={:?}, native actions={}",
            runtime.pending_processor_sources.borrow().len(), runtime.title_task.borrow(),
            std::env::var_os("MONDRIAN_OPENFX_SOURCE_DELIVERY_LOG")
                .and_then(|path| std::fs::read_to_string(path).ok()).unwrap_or_default());
            std::thread::sleep(Duration::from_millis(1));
        };
    ResolvedPlanView::from_evaluation(
        &evaluation,
        evaluation.output_key.clone(),
        evaluation.output_key.clone(),
        false,
    )
}

#[test]
fn registered_transition_title_history_uses_original_task_without_replay_or_ui_authority() {
    assert_registered_title_history(false, false);
}

#[test]
fn registered_transition_temporal_title_history_keeps_original_workers_and_recovers() {
    assert_registered_title_history(true, false);
}

#[test]
fn registered_transition_temporal_title_child_keeps_original_workers_and_recovers() {
    assert_registered_title_history(true, true);
}

#[test]
#[ignore = "requires current SourceDeliveryProbe and normal Product worker; actual title source geometry and pixels"]
fn native_title_history_uses_original_preview_and_export_producers() {
    let test = concat!(
        module_path!(),
        "::native_title_history_uses_original_preview_and_export_producers"
    );
    let test = test.strip_prefix("mondrian_app::").expect("libtest path");
    if !crate::openfx_host::shared_frame_tests::qualification_child(
        test,
        &[("MONDRIAN_OPENFX_SOURCE_DELIVERY_TITLE", "1")],
    ) {
        return;
    }
    ensure_test_ocio_loaded();
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SOURCE_DELIVERY_BINARY").unwrap());
    let log = tempfile::NamedTempFile::new().unwrap();
    // The qualification child owns this process environment. Production never
    // selects behavior by plugin name or by these test-only fixture switches.
    unsafe {
        std::env::set_var("MONDRIAN_OPENFX_SOURCE_DELIVERY_LOG", log.path());
    }
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let kind = crate::openfx_effect::register_selected_openfx_filter(
        &helper,
        &inspection,
        "org.mondrian.fixture.source-delivery",
    )
    .unwrap();
    std::fs::write(log.path(), []).unwrap();
    let resolution = Resolution { width: 317, height: 179 };
    let past = TimelineTime::new(3, 8).unwrap();
    use NativeTitleUpstream::*;
    let cases = [
        Raw,
        Temporal,
        Generated,
        GeneratedMissingFont,
        GeneratedCurrentMissingFont,
        GeneratedCurrent,
    ];
    // Both producers per graph, except the explicit conservative font-capture
    // refusal: that case must stop Export before native processing.
    let expected_outputs: usize = cases
        .iter()
        .map(|case| {
            if matches!(case, GeneratedMissingFont | GeneratedCurrentMissingFont) {
                1
            } else {
                2
            }
        })
        .sum();
    for case in cases {
        let temporal_prefix = matches!(case, Temporal | Generated | GeneratedMissingFont);
        let source_free = matches!(
            case,
            Generated | GeneratedMissingFont | GeneratedCurrent | GeneratedCurrentMissingFont
        );
        let missing_font = matches!(case, GeneratedMissingFont | GeneratedCurrentMissingFont);
        let renders = || {
            std::fs::read_to_string(log.path())
                .unwrap()
                .lines()
                .filter(|action| *action == "OfxImageEffectActionRender")
                .count()
        };
        let before = renders();
        let mut sequence = Sequence::new(format!("Native historical title {case:?}"));
        sequence.settings.frame_rate = Rational::new(4, 1);
        sequence.settings.resolution = resolution;
        sequence.settings.preview.resolution_scale = 1.;
        sequence.settings.color.input.auto_tone_map_media = false;
        let mut clip = Clip::new_basic_title(
            "Original native glyph",
            if missing_font {
                "Uninstalled font: source-free title must not acquire glyphs"
            } else {
                mondrian_core::default_basic_title_font_family()
            },
            TimelineTime::new(5, 1).unwrap(),
            TimelineTime::new(3, 1).unwrap(),
        )
        .unwrap();
        for (time, size) in [
            (TimelineTime::ZERO, 20.),
            (TimelineTime::new(2, 1).unwrap(), 44.),
        ] {
            clip.apply_property_mutation(PropertyMutation::SetKeyframe {
                path: BasicTitle::FONT_SIZE_PATH.into(),
                keyframe: Keyframe::linear(time, PropertyValue::Float(size)),
            })
            .unwrap();
        }
        clip.apply_property_mutation(PropertyMutation::SetStaticValue {
            path: BasicTitle::FILL_PATH.into(),
            value: PropertyValue::Color(Color { r: 2., g: -0.25, b: 1.5, a: 0.6 }),
        })
        .unwrap();
        let raw = clip.clone();
        if source_free {
            let key = format!("test.native.title.generator.{}", AssetId::new());
            register_effect_definition(
                EffectDefinition::new(
                    &key,
                    "Original NoImage value",
                    Default::default(),
                    EffectColorDomainContract::SCENE_LINEAR,
                )
                .with_execution_contract(EffectExecutionContract {
                    execution_modes: EffectExecutionModes::CPU_F32,
                    determinism: mondrian_effects::EffectDeterminism::Nondeterministic,
                    roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                    ..EffectExecutionContract::IDENTITY
                })
                .with_custom_float_processor_factory(
                    Arc::new(|_, context| {
                        Ok(Some(serde_json::json!({"time":context.time.to_f64()})))
                    }),
                    None,
                    mondrian_effects::EffectCachePolicy::Uncacheable,
                    Arc::new(NativeTitleGenerator),
                ),
            )
            .unwrap();
            clip.add_effect_node(
                mondrian_effects::instantiate_effect_node(EffectType::External(key)).unwrap(),
            );
        }
        if temporal_prefix {
            let prefix =
                EffectType::External(format!("test.native.title.prefix.{}", AssetId::new()));
            register_effect_definition(
                EffectDefinition::new(
                    prefix.key(),
                    "Original title temporal prefix",
                    Default::default(),
                    EffectColorDomainContract::SCENE_LINEAR,
                )
                .with_execution_contract(EffectExecutionContract {
                    execution_modes: EffectExecutionModes::CPU_F32,
                    temporal_input: EffectTemporalInputExtent {
                        past: EffectTemporalSpan::Finite(past),
                        future: EffectTemporalSpan::None,
                    },
                    roi_propagation: EffectRoiPropagation::PixelLocal,
                    ..EffectExecutionContract::IDENTITY
                })
                .with_graph_builder(Arc::new(move |_, _, graph| {
                    graph.append_unary(EffectRenderOp::TemporalFrameBlend {
                        sample_offset: TimelineTime::ZERO.checked_sub(past).unwrap(),
                        mix: 0.25,
                    });
                    Ok(())
                })),
            )
            .unwrap();
            clip.add_effect_node(EffectNode::new(prefix));
        }
        let native = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
        let occurrence = native.id;
        clip.add_effect_node(native);
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let mut state = AppState::new();
        pin_standard_execution_resources(&mut state);
        state.test_set_sequence(Some(sequence.clone()));
        state.seek(24).unwrap(); // Sequence 6s, original Clip 1s.
        let runtime = PreviewProductionRuntime::<()>::try_new_boxed().unwrap();
        runtime.synchronize_transport_intent(state.preview_transport_intent());
        let snapshot = state.preview_execution_snapshot(Instant::now());
        let view = resolved(&runtime, &state, &snapshot, 24);
        // The original Visual worker executes extracted complete temporal Clip
        // work before Ready; the ordinary Clip executes on the CPU fallback
        // worker. Both retain their original source transport and resource bank.
        assert_eq!(renders() - before, usize::from(temporal_prefix));
        assert!(matches!(
            runtime.schedule_cpu_fallback(
                &snapshot,
                &view,
                resolution.width,
                resolution.height,
                false,
                PreviewCpuOutputTarget::WorkingGpu,
            ),
            PreviewGpuFrameState::Loading
        ));
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut waited = false;
        let actual =
            loop {
                if let Some(result) = runtime.cpu_fallback_task.as_ref().unwrap().try_poll() {
                    match result {
                        PreviewCpuFallbackResult::SourceRequest(request) => {
                            waited = true;
                            runtime.execution.borrow_mut().set_pending(false);
                            runtime.observe_processor_source_request(*request);
                        }
                        PreviewCpuFallbackResult::Ready(ready) => {
                            assert_eq!(
                                waited,
                                !temporal_prefix && !source_free,
                                "only source-dependent ordinary work needs a fallback source wait"
                            );
                            let feedback = ready.execution.processor_feedback;
                            assert_eq!(feedback.iter().count(), usize::from(!temporal_prefix),
                            "complete temporal work must not replay or duplicate worker feedback");
                            if let Some(receipt) = feedback.iter().next() {
                                assert_eq!(receipt.occurrence_id(), occurrence.into());
                                assert!(matches!(
                                    receipt.feedback.origin,
                                    EffectProcessorExecutionOrigin::SupervisedChild { .. }
                                ));
                            }
                            assert_eq!(
                                renders() - before,
                                1,
                                "one actual native DSP per Clip output"
                            );
                            let crate::app::preview_frame_store::PreviewViewerCpuFrame::Working(
                                frame,
                            ) = ready.frame
                            else {
                                panic!("working title output");
                            };
                            break frame;
                        }
                        PreviewCpuFallbackResult::Failed(failed) => panic!("{}", failed.reason),
                        _ => {}
                    }
                }
                runtime.poll_finished_outcome(None);
                runtime.pump_processor_source_requests();
                if waited {
                    assert!(!runtime.execution.borrow().is_pending());
                }
                assert!(
                    Instant::now() < deadline,
                    "native title source wait did not settle"
                );
                std::thread::sleep(Duration::from_millis(1));
            };
        let expected = native_title_reference(
            &sequence,
            &raw,
            &view.color_context,
            temporal_prefix,
            source_free,
        );
        assert_title_pixels(&actual, &expected);
        runtime.retire_cpu_fallback_pending();
        runtime.shutdown_and_wait();
        let range = mondrian_export::preset::TimelineExportRange::WorkArea {
            start_frame: 24,
            end_frame_exclusive: 25,
        };
        let prepared =
            mondrian_export::prepare_timeline_export_dependencies(&sequence, &[], range, false)
                .unwrap();
        let snapshot = mondrian_export::preset::TimelineExportSnapshot::captured(
            state.project_color_environment().clone(),
            sequence,
            vec![],
            Default::default(),
            range,
            prepared.execution_snapshot().clone(),
        );
        let exported =
            mondrian_export::queue::export_visual_frame_validation(&snapshot, 24, resolution);
        if missing_font {
            let Err(error) = exported else {
                panic!("range capture still freezes declared title fonts");
            };
            assert!(
                error.contains("failed to freeze Basic Title font dependencies"),
                "{error}"
            );
            assert_eq!(
                renders() - before,
                1,
                "capture refusal precedes native Export DSP"
            );
            continue;
        }
        let exported = exported.unwrap();
        assert_title_pixels(&exported.working_frame, &expected);
    }
    let actions = std::fs::read_to_string(log.path()).unwrap();
    assert_eq!(
        actions.lines().filter(|x| *x == "title-source-pixels").count(),
        expected_outputs
    );
    assert_eq!(
        actions.lines().filter(|x| *x == "OfxImageEffectActionRender").count(),
        expected_outputs
    );
    assert!(actions.lines().any(|x| x == "title-source-geometry"));
    assert_eq!(
        actions.lines().filter(|x| *x == "OfxActionCreateInstance").count(),
        actions.lines().filter(|x| *x == "OfxActionDestroyInstance").count()
    );
}

#[derive(Debug, Clone, Copy)]
enum NativeTitleUpstream {
    Raw,
    Temporal,
    Generated,
    GeneratedMissingFont,
    GeneratedCurrent,
    GeneratedCurrentMissingFont,
}

#[derive(Debug, Clone, Copy)]
struct NativeTitleGenerator;

impl mondrian_effects::EffectFloatProcessorFactory for NativeTitleGenerator {
    fn input_role(&self) -> mondrian_effects::EffectFloatProcessorInputRole {
        mondrian_effects::EffectFloatProcessorInputRole::NoImage
    }
    fn alpha_contract(&self) -> mondrian_effects::EffectAlphaContract {
        mondrian_effects::EffectAlphaContract::SOURCE_FLOAT
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: mondrian_effects::EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<mondrian_effects::EffectFloatProcessorStorage> {
        mondrian_effects::EffectFloatProcessorStorage::new(64, 16)
    }
    fn prepare(
        &self,
        _: mondrian_effects::EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn mondrian_effects::EffectFloatProcessorInstance>> {
        control.check()?;
        Ok(Box::new(*self))
    }
}

impl mondrian_effects::EffectFloatProcessorInstance for NativeTitleGenerator {
    fn process(
        &mut self,
        frame: &mut mondrian_effects::EffectFloatFrame,
        params: &serde_json::Value,
        _: i64,
        _: &mut EffectProcessorControl<'_>,
        _: &mut mondrian_effects::EffectProcessorResources<'_>,
    ) -> Result<
        Option<mondrian_effects::EffectProcessorFeedback>,
        mondrian_effects::EffectProcessorInvocationError,
    > {
        let time = params["time"].as_f64().unwrap() as f32;
        frame.pixels_mut().fill([time, -0.25, 1.5, 0.5]);
        Ok(None)
    }
}

fn native_title_reference(
    sequence: &Sequence,
    raw: &Clip,
    color: &mondrian_timeline::sequence::ProgramColorContext,
    temporal: bool,
    source_free: bool,
) -> mondrian_renderer::CpuColorFrame {
    use mondrian_renderer::*;
    let mut plain = sequence.clone();
    plain.video_tracks[0].clips[0] = raw.clone();
    let program = PreparedVisualProgram::prepare(&plain).unwrap();
    let plan = evaluate_prepared_visual_program(
        &program,
        TimelineEvaluationRequest::export(mondrian_core::FramePosition::new(24, plain.time_base())),
    )
    .unwrap();
    let TimelineRenderPlanElement::BasicTitle(title_plan) = &plan.elements[0] else {
        panic!("title");
    };
    let mondrian_core::timeline_data::ClipContent::BasicTitle { title } = &raw.content else {
        panic!("title");
    };
    let contract = program.materialization_contract();
    let resolution = sequence.settings.resolution;
    let (frame, transform) = if source_free {
        // Independent original-Clip time oracle: native Source is 3/8s before
        // Clip1s; the finite prefix also reads 3/8s before that value.
        let time = if temporal {
            (5. / 8.) * 0.75 + (1. / 4.) * 0.25
        } else {
            5. / 8.
        };
        (
            CpuColorFrame::working(mondrian_core::WorkingRgbaF32Frame {
                width: resolution.width,
                height: resolution.height,
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                color_space: color.working_color_space(),
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                data: vec![
                    [time, -0.25, 1.5, 0.5];
                    (resolution.width * resolution.height) as usize
                ],
            }),
            title_plan.transform,
        )
    } else {
        let mut rasterizer = BasicTitleRasterizer::new();
        let times = if temporal {
            vec![
                TimelineTime::new(5, 8).unwrap(),
                TimelineTime::new(1, 4).unwrap(),
            ]
        } else {
            vec![TimelineTime::new(5, 8).unwrap()]
        };
        let rasters = times
            .into_iter()
            .map(|time| {
                rasterizer
                    .rasterize(
                        &title.evaluate(time).unwrap(),
                        contract.author_resolution(),
                        contract.title_safe_margin(),
                        resolution,
                        color.working_color_space(),
                        contract.sample_aspect_ratio(),
                    )
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let domain = BasicTitleImageDomain::from_rasters(&rasters).unwrap();
        let mut frames = rasters
            .iter()
            .map(|raster| {
                domain
                    .materialize::<BasicTitleRasterError>(raster, |_| Ok(()), || Ok(()))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let mut working = frames.remove(0).rgba_f32().clone();
        if temporal {
            for (pixel, earlier) in working.data.iter_mut().zip(&frames[0].rgba_f32().data) {
                // Independent coverage algebra: interpolate associated energy and
                // coverage, then recover straight RGB. A straight RGB lerp would
                // attenuate transparent glyph edges for a second time.
                let current_coverage = pixel[3] * 0.75;
                let past_coverage = earlier[3] * 0.25;
                let alpha = current_coverage + past_coverage;
                for lane in 0..3 {
                    pixel[lane] = if alpha > 0. {
                        (pixel[lane] * current_coverage + earlier[lane] * past_coverage) / alpha
                    } else {
                        0.
                    };
                }
                pixel[3] = alpha;
            }
        }
        let frame = CpuColorFrame::working(working);
        let transform = project_basic_title_transform(
            title_plan.transform,
            domain.sampled_source_to_author(),
            contract.author_resolution(),
            resolution,
        )
        .unwrap();
        (frame, transform)
    };
    let layer = TimelineCompositeElement::Media(TimelineMediaLayer {
        frame: &frame,
        opacity: title_plan.opacity,
        blend_mode: title_plan.blend_mode,
        transform,
        effect_graph: title_plan.effect_graph.clone(),
        frame_seed: title_plan.frame_seed,
        processor_input_plan: None,
    });
    composite_timeline_elements_color_frame(
        resolution.width,
        resolution.height,
        &[layer],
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

fn assert_title_pixels(
    actual: &mondrian_renderer::CpuColorFrame,
    expected: &mondrian_renderer::CpuColorFrame,
) {
    assert_eq!(actual.descriptor().width, expected.descriptor().width);
    assert_eq!(actual.descriptor().height, expected.descriptor().height);
    assert!(
        expected.rgba_f32().data.iter().any(|p| p[3] > 0.),
        "visible reference glyphs"
    );
    for (a, b) in actual.rgba_f32().data.iter().zip(&expected.rgba_f32().data) {
        let a = convert_alpha_sample(
            *a,
            actual.descriptor().alpha,
            mondrian_core::ColorFrameAlpha::PremultipliedFloat,
        )
        .unwrap();
        let b = convert_alpha_sample(
            *b,
            expected.descriptor().alpha,
            mondrian_core::ColorFrameAlpha::PremultipliedFloat,
        )
        .unwrap();
        for (a, b) in a.into_iter().zip(b) {
            assert!((a - b).abs() < 1e-5, "{a} != {b}");
        }
    }
}

fn assert_registered_title_history(temporal: bool, nested: bool) {
    ensure_test_ocio_loaded();
    for completion in [
        Completion::Pixels,
        Completion::Metadata,
        Completion::SourceErrorThenRecover,
        Completion::Cancel,
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let live = Arc::new(AtomicUsize::new(0));
        let history = TimelineTime::new(7, 4).unwrap();
        let definition = format!("test.preview.title.{}", AssetId::new());
        register_effect_definition(
            EffectDefinition::new(
                &definition,
                "Original title source reader",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                determinism: EffectDeterminism::Nondeterministic,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..EffectExecutionContract::IDENTITY
            })
            .with_video_transition_processor_factory(
                Arc::new(|_, _| Ok(serde_json::json!({}))),
                Arc::new(NamedFactory {
                    calls: calls.clone(),
                    live: live.clone(),
                    metadata: completion == Completion::Metadata,
                    time: history,
                    right_weight: 0.25,
                }),
                0,
            ),
        )
        .unwrap();
        let mut sequence = Sequence::new("Actual named title source wait");
        sequence.settings.frame_rate = Rational::new(4, 1);
        sequence.settings.resolution = Resolution { width: 317, height: 179 };
        sequence.video_tracks.clear();
        let mut lower = Track::new_video("Original HDR background");
        lower
            .add_clip(
                Clip::new_solid_color(
                    AssetId::new(),
                    Color { r: 2.0, g: -0.5, b: 1.0, a: 1.0 },
                    TimelineTime::ZERO,
                    TimelineTime::new(4, 1).unwrap(),
                )
                .unwrap(),
            )
            .unwrap();
        let mut left = Clip::new_basic_title(
            "Named crop",
            mondrian_core::default_basic_title_font_family(),
            TimelineTime::ZERO,
            TimelineTime::new(2, 1).unwrap(),
        )
        .unwrap();
        for (time, size) in [
            (TimelineTime::ZERO, 20.0),
            (TimelineTime::new(2, 1).unwrap(), 44.0),
        ] {
            left.apply_property_mutation(PropertyMutation::SetKeyframe {
                path: BasicTitle::FONT_SIZE_PATH.into(),
                keyframe: Keyframe::linear(time, PropertyValue::Float(size)),
            })
            .unwrap();
        }
        left.apply_property_mutation(PropertyMutation::SetStaticValue {
            path: BasicTitle::FILL_PATH.into(),
            value: PropertyValue::Color(Color { r: 2.0, g: -0.25, b: 1.5, a: 0.6 }),
        })
        .unwrap();
        if temporal {
            let kind =
                EffectType::External(format!("test.preview.finite-title.{}", AssetId::new()));
            let past = TimelineTime::new(3, 8).unwrap();
            register_effect_definition(
                EffectDefinition::new(
                    kind.key(),
                    "Exact title history",
                    Default::default(),
                    EffectColorDomainContract::SCENE_LINEAR,
                )
                .with_execution_contract(EffectExecutionContract {
                    execution_modes: EffectExecutionModes::CPU_F32,
                    temporal_input: EffectTemporalInputExtent {
                        past: EffectTemporalSpan::Finite(past),
                        future: EffectTemporalSpan::None,
                    },
                    roi_propagation: EffectRoiPropagation::PixelLocal,
                    ..EffectExecutionContract::IDENTITY
                })
                .with_graph_builder(Arc::new(move |_, _, graph| {
                    graph.append_unary(EffectRenderOp::TemporalFrameBlend {
                        sample_offset: TimelineTime::ZERO.checked_sub(past).unwrap(),
                        mix: 0.25,
                    });
                    Ok(())
                })),
            )
            .unwrap();
            left.add_effect_node(mondrian_effects::EffectNode::new(kind));
        }
        let mut right = Clip::new_solid_color(
            AssetId::new(),
            Color { r: -1.0, g: 3.0, b: 0.25, a: 1.0 },
            TimelineTime::new(2, 1).unwrap(),
            TimelineTime::new(2, 1).unwrap(),
        )
        .unwrap();
        for (clip, opacity) in [(&mut left, 0.5), (&mut right, 0.25)] {
            clip.apply_property_mutation(PropertyMutation::SetStaticValue {
                path: mondrian_timeline::clip::Transform2D::OPACITY_PATH.into(),
                value: PropertyValue::Float(opacity),
            })
            .unwrap();
        }
        let mut children = Vec::new();
        if nested {
            let mut child = Sequence::new("Original finite-title child");
            child.settings = sequence.settings.clone();
            let original_id = left.id;
            left.id = mondrian_core::ClipId::new();
            child.video_tracks[0].add_clip(left).unwrap();
            left = Clip::new_nested_sequence(
                child.id,
                TimelineTime::ZERO,
                TimelineTime::new(2, 1).unwrap(),
                None,
            )
            .unwrap();
            left.id = original_id;
            children.push(child);
        }
        let mut transition = VideoTransition::cross_dissolve(
            left.id,
            right.id,
            TimelineTimeRange::new(
                TimelineTime::new(3, 2).unwrap(),
                TimelineTime::new(1, 1).unwrap(),
            )
            .unwrap(),
        );
        transition.transition_type = VideoTransitionType::External { definition_id: definition };
        let mut track = Track::new_video("Original title and Solid endpoints");
        track.add_clip(left).unwrap();
        track.add_clip(right).unwrap();
        sequence.video_tracks.extend([lower, track]);
        sequence.video_transitions.push(transition);
        let mut reference_sequence = sequence.clone();
        reference_sequence.video_transitions[0].transition_type =
            VideoTransitionType::CrossDissolve;
        let mut state = AppState::new();
        pin_standard_execution_resources(&mut state);
        state.test_set_sequence(Some(sequence));
        for child in &children {
            state.test_add_sequence(child.clone());
        }
        state.seek(8).unwrap();
        let runtime = PreviewProductionRuntime::<()>::try_new_boxed().unwrap();
        runtime.synchronize_transport_intent(state.preview_transport_intent());
        let snapshot = state.preview_execution_snapshot(Instant::now());
        let view = resolved(&runtime, &state, &snapshot, 8);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "root resolution executes no DSP"
        );
        let attempts = if completion == Completion::SourceErrorThenRecover {
            2
        } else {
            1
        };
        let mut actual = None;
        for attempt in 0..attempts {
            assert!(matches!(
                runtime.schedule_cpu_fallback(
                    &snapshot,
                    &view,
                    317,
                    179,
                    false,
                    PreviewCpuOutputTarget::WorkingGpu
                ),
                PreviewGpuFrameState::Loading
            ));
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut waiting = false;
            loop {
                if let Some(result) = runtime.cpu_fallback_task.as_ref().unwrap().try_poll() {
                    match result {
                        PreviewCpuFallbackResult::SourceRequest(mut request) => {
                            assert_ne!(
                                completion,
                                Completion::Metadata,
                                "empty ROI has no title job"
                            );
                            waiting = true;
                            assert_eq!(calls.load(Ordering::SeqCst), attempt + 1);
                            // A retained live source wait cannot republish the current UI pending state.
                            runtime.execution.borrow_mut().set_pending(false);
                            if completion == Completion::SourceErrorThenRecover && attempt == 0 {
                                assert!(request.poll(|_, _| crate::app::preview_timeline_execution::PreviewTimelineMediaFrame::Unavailable {
                                    reason: crate::app::preview_unavailability::PreviewUnavailability::failed(
                                        PreviewOutputStage::GeneratedSource, "owned original title failure"),
                                },
                                    |_| crate::app::preview_timeline_execution::PreviewTimelineTitleFrame::Unavailable {
                                        reason: crate::app::preview_unavailability::PreviewUnavailability::failed(
                                            PreviewOutputStage::GeneratedSource, "owned original title failure"),
                                    },
|_| panic!("pixel fixture must not request title geometry"),
));
                            } else {
                                runtime.observe_processor_source_request(*request);
                                if completion == Completion::Cancel {
                                    runtime.invalidate_preview_generation();
                                    break;
                                }
                            }
                        }
                        PreviewCpuFallbackResult::Ready(ready) => {
                            assert!(completion == Completion::Metadata || waiting);
                            assert!(
                                completion != Completion::SourceErrorThenRecover || attempt == 1
                            );
                            let crate::app::preview_frame_store::PreviewViewerCpuFrame::Working(
                                frame,
                            ) = ready.frame
                            else {
                                panic!("original working output")
                            };
                            actual = Some(frame);
                            break;
                        }
                        PreviewCpuFallbackResult::Failed(failed) => {
                            assert!(
                                completion == Completion::SourceErrorThenRecover && attempt == 0,
                                "{}",
                                failed.reason
                            );
                            assert!(failed.reason.contains("owned original title failure"));
                            break;
                        }
                        _ => {}
                    }
                }
                runtime.poll_finished_outcome(None);
                runtime.pump_processor_source_requests();
                if waiting {
                    assert!(
                        !runtime.execution.borrow().is_pending(),
                        "source polling must not claim the current candidate's UI authority"
                    );
                }
                assert!(
                    Instant::now() < deadline,
                    "title source wait did not settle: {completion:?}, attempt={attempt}, waiting={waiting}, calls={}, live={}, queued_sources={}, title={:?}",
                    calls.load(Ordering::SeqCst), live.load(Ordering::SeqCst),
                    runtime.pending_processor_sources.borrow().len(), runtime.title_task.borrow()
                );
                std::thread::sleep(Duration::from_millis(1));
            }
            runtime.retire_cpu_fallback_pending();
        }
        runtime.shutdown_and_wait();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            attempts,
            "one DSP entry per actual attempt"
        );
        assert_eq!(
            live.load(Ordering::SeqCst),
            0,
            "original bank releases its instance"
        );
        if matches!(
            completion,
            Completion::Pixels | Completion::SourceErrorThenRecover
        ) {
            // A separate original Runtime creates the reference only after the cold source wait.
            let mut reference = AppState::new();
            pin_standard_execution_resources(&mut reference);
            reference.test_set_sequence(Some(reference_sequence));
            for child in &children {
                reference.test_add_sequence(child.clone());
            }
            reference.seek(7).unwrap();
            let reference_runtime = PreviewProductionRuntime::<()>::try_new_boxed().unwrap();
            reference_runtime.synchronize_transport_intent(reference.preview_transport_intent());
            let snapshot = reference.preview_execution_snapshot(Instant::now());
            let view = resolved(&reference_runtime, &reference, &snapshot, 7);
            let expected = crate::app::preview_cpu_execution::composite_resolved_preview_working(
                317,
                179,
                &view.elements,
                &view.color_context,
                view.sampling,
                &mut reference_runtime.scratch.borrow_mut(),
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap()
            .frame;
            assert!(
                expected.rgba_f32().data.iter().any(|p| p != &expected.rgba_f32().data[0]),
                "reference title must contribute visible glyphs"
            );
            let actual = actual.unwrap();
            assert_eq!(actual.rgba_f32().data.len(), expected.rgba_f32().data.len());
            for (a, b) in actual.rgba_f32().data.iter().zip(&expected.rgba_f32().data) {
                let a = convert_alpha_sample(
                    *a,
                    actual.descriptor().alpha,
                    mondrian_core::ColorFrameAlpha::PremultipliedFloat,
                )
                .unwrap();
                let b = convert_alpha_sample(
                    *b,
                    expected.descriptor().alpha,
                    mondrian_core::ColorFrameAlpha::PremultipliedFloat,
                )
                .unwrap();
                for (a, b) in a.into_iter().zip(b) {
                    assert!((a - b).abs() < 1e-5, "{a} != {b}");
                }
            }
            reference_runtime.shutdown_and_wait();
        }
    }
}
