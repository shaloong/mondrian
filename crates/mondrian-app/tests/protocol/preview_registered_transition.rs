//! Owned registered processor on the actual Preview/decoder/CPU workers.
#[path = "preview_native_transition.rs"]
mod native;
#[path = "preview_registered_title.rs"]
mod title;

use super::*;
use mondrian_core::automation::PropertyHost;
use mondrian_effects::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Clone)]
struct NamedFactory {
    calls: Arc<AtomicUsize>,
    live: Arc<AtomicUsize>,
    metadata: bool,
    time: mondrian_core::TimelineTime,
    right_weight: f32,
}

#[derive(Debug)]
struct NamedInstance(NamedFactory);
impl Drop for NamedInstance {
    fn drop(&mut self) {
        self.0.live.fetch_sub(1, Ordering::SeqCst);
    }
}
impl EffectFloatProcessorFactory for NamedFactory {
    fn occurrence_kind(&self) -> EffectProcessorOccurrenceKind {
        EffectProcessorOccurrenceKind::VideoTransition
    }
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        EffectFloatProcessorInputRole::NamedImages(std::num::NonZeroU16::new(2).unwrap())
    }
    fn requires_input_service(&self) -> bool {
        true
    }
    fn image_scale_requirement(&self) -> EffectImageScaleRequirement {
        EffectImageScaleRequirement::Unit
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::NATIVE_FLOAT
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(0, 0)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        control.check()?;
        self.live.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(NamedInstance(self.clone())))
    }
}
impl EffectFloatProcessorInstance for NamedInstance {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        self.0.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            std::thread::current().name(),
            Some("mondrian-preview-cpu-fallback")
        );
        let scope = control
            .input_scope::<mondrian_renderer::TimelineTransitionInputScope>()
            .unwrap();
        assert_ne!(scope.sequence_time(), self.0.time);
        let request = EffectProcessorInputRequest {
            time: self.0.time,
            frame_extent: frame.extent(),
            sampling: frame.sampling(),
            format: frame.format(),
            region: if self.0.metadata {
                EffectProcessorInputRegion::PixelBounds { min: [0, 0], max: [0, 0] }
            } else {
                EffectProcessorInputRegion::FullFrame
            },
            deadline: Instant::now() + Duration::from_secs(10),
        };
        let failure = |source| {
            EffectProcessorInvocationError::InputFailed(Box::new(
                EffectExecutionError::TemporalInput { source: Box::new(source) },
            ))
        };
        let (left, _) = resources
            .resolve_named_input_f32(0, request, 0, control)
            .map_err(failure)?
            .into_image()
            .unwrap();
        let (right, _) = resources
            .resolve_named_input_f32(1, request, left.retained_bytes(), control)
            .map_err(failure)?
            .into_image()
            .unwrap();
        assert_eq!(left.time(), self.0.time);
        assert_eq!(
            left.format().alpha(),
            mondrian_core::ColorFrameAlpha::PremultipliedFloat
        );
        assert_eq!(right.format(), left.format());
        assert!(
            control.resolves_named_processor_inputs(),
            "original bank/service restored"
        );
        if self.0.metadata {
            assert!(left.pixels().is_empty() && right.pixels().is_empty());
        } else {
            for ((out, a), b) in
                frame.pixels_mut().iter_mut().zip(left.pixels()).zip(right.pixels())
            {
                // Asymmetric weights independently detect swapped port routing.
                *out = std::array::from_fn(|i| {
                    a[i] * (1.0 - self.0.right_weight) + b[i] * self.0.right_weight
                });
            }
        }
        Ok(None)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Completion {
    Pixels,
    Metadata,
    SourceErrorThenRecover,
    Cancel,
}

#[derive(Debug, Clone, Copy)]
enum SourceGraph {
    Media,
    NestedMedia,
    RegisteredChild(mondrian_core::WorkingColorSpace),
    TemporalChild,
    TemporalNestedChild,
    TemporalNestedChildDomain,
}

#[test]
fn registered_transition_real_media_uses_original_preview_and_cpu_workers_without_replay() {
    run_registered_preview_media_handoff(SourceGraph::Media);
}

#[test]
fn registered_transition_real_media_in_runtime_child_keeps_original_owner_and_recovers() {
    run_registered_preview_media_handoff(SourceGraph::NestedMedia);
}

#[test]
fn registered_transition_real_media_child_provider_reentry_keeps_color_and_original_workers() {
    for space in [
        mondrian_core::WorkingColorSpace::LinearRec709,
        mondrian_core::WorkingColorSpace::LinearRec2020,
    ] {
        run_registered_preview_media_handoff(SourceGraph::RegisteredChild(space));
    }
}

#[test]
fn registered_transition_real_media_temporal_child_keeps_original_batches_and_workers() {
    run_registered_preview_media_handoff(SourceGraph::TemporalChild);
}

#[test]
fn registered_transition_real_media_temporal_nested_child_keeps_original_samples_and_workers() {
    run_registered_preview_media_handoff(SourceGraph::TemporalNestedChild);
}

#[test]
fn registered_transition_real_media_temporal_child_domain_keeps_original_pixels_and_workers() {
    run_registered_preview_media_handoff(SourceGraph::TemporalNestedChildDomain);
}

fn register_named_factory(factory: NamedFactory) -> String {
    let definition = format!("test.preview.registered-worker.{}", AssetId::new());
    register_effect_definition(
        EffectDefinition::new(
            &definition,
            "Owned original Preview named processor",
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
            Arc::new(factory),
            0,
        ),
    )
    .unwrap();
    definition
}

/// Independent spatial reference: ordinary F32 composition only. The temporal
/// source instants and blend are supplied explicitly by the test, so this never
/// consumes the runtime child's extracted temporal batch or source service.
fn compose_child_reference(
    program: &Arc<mondrian_renderer::PreparedVisualProgram>,
    frame_index: i64,
    source: &mondrian_renderer::CpuColorFrame,
    source_authoring: Resolution,
    source_to_display: [f32; 6],
    color: &mondrian_timeline::sequence::ProgramColorContext,
) -> mondrian_renderer::CpuColorFrame {
    use mondrian_renderer::*;
    let resolution = program.materialization_contract().author_resolution();
    let extent = EffectFrameExtent::new(resolution.width, resolution.height);
    let frame = prepare_timeline_frame_execution_uncached(
        program,
        TimelineFrameExecutionRequest::new(
            TimelineEvaluationRequest::analysis(mondrian_core::FramePosition::new(
                frame_index,
                program.evaluation_time_base(),
            )),
            1,
            EffectExecutionContinuity::Discontinuous,
            extent,
            extent.full_frame_roi(),
            mondrian_core::ExecutionCancellationToken::new(),
        ),
    )
    .unwrap();
    let (transform, opacity, blend_mode, effect_graph, frame_seed) =
        match frame.execution_plan().elements.as_slice() {
            [TimelineRenderPlanElement::Media(p)] => (
                p.transform,
                p.opacity,
                p.blend_mode,
                p.effect_graph.clone(),
                p.frame_seed,
            ),
            [TimelineRenderPlanElement::NestedSequence(p)] => (
                p.transform,
                p.opacity,
                p.blend_mode,
                p.effect_graph.clone(),
                p.frame_seed,
            ),
            _ => panic!("reference requires one original image placement"),
        };
    let source_extent = source.rgba_f32();
    let transform = project_affine_to_sampled_extents(
        mondrian_core::compose_picture_affine(transform, source_to_display).unwrap(),
        source_authoring,
        Resolution {
            width: source_extent.width,
            height: source_extent.height,
        },
        resolution,
        resolution,
    )
    .unwrap();
    composite_timeline_elements_color_frame(
        resolution.width,
        resolution.height,
        &[TimelineCompositeElement::Media(TimelineMediaLayer {
            frame: source,
            opacity,
            blend_mode,
            transform,
            effect_graph,
            frame_seed,
            processor_input_plan: None,
        })],
        TimelineCompositeOptions {
            background: TimelineCompositeBackground::Transparent,
        },
        TimelineEffectColorRuntime::new(
            color.engine(),
            color.working_color_space(),
            program.materialization_contract().image_sampling(resolution).unwrap(),
        ),
        &mut TimelineCompositeScratch::default(),
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap()
}

fn run_registered_preview_media_handoff(graph: SourceGraph) {
    use crate::app::preview_cpu_fallback_task::{PreviewCpuFallbackResult, PreviewCpuOutputTarget};
    use crate::app::preview_timeline_execution::PreviewTimelineMediaRequest;
    use mondrian_core::{SourceSampleTarget, TimelineTime, TimelineTimeRange};
    use mondrian_timeline::{Track, VideoTransition, VideoTransitionType};
    let nested = !matches!(graph, SourceGraph::Media);
    let child_domain = matches!(graph, SourceGraph::TemporalNestedChildDomain);
    let temporal_nested = matches!(
        graph,
        SourceGraph::TemporalNestedChild | SourceGraph::TemporalNestedChildDomain
    );
    let temporal_child = matches!(
        graph,
        SourceGraph::TemporalChild
            | SourceGraph::TemporalNestedChild
            | SourceGraph::TemporalNestedChildDomain
    );
    let child_space = match graph {
        SourceGraph::RegisteredChild(space) => Some(space),
        _ => None,
    };
    ensure_test_ocio_loaded();
    for completion in [
        Completion::Pixels,
        Completion::Metadata,
        Completion::SourceErrorThenRecover,
        Completion::Cancel,
    ] {
        let root = tempfile::tempdir().unwrap();
        // Own 763-byte lossless fixture: two 2x2 YUV444 frames at 1 fps,
        // samples [76,84,255] and [29,255,107], full range/BT.709 matrix.
        // FFV1/Matroska carries those facts; no CLI encoder is needed by tests.
        let path = root.path().join("named-history.mkv");
        std::fs::write(
            &path,
            include_bytes!("../fixtures/registered-preview-history.mkv"),
        )
        .unwrap();
        let path = path.canonicalize().unwrap();
        let info = mondrian_media::probe_media_info(&path).unwrap();
        let library = AssetLibrary::open(root.path().join("library")).unwrap();
        let asset = commit_preview_test_media(&library, path.clone(), info);
        let calls = Arc::new(AtomicUsize::new(0));
        let live = Arc::new(AtomicUsize::new(0));
        let history = if temporal_child {
            TimelineTime::new(5, 6).unwrap()
        } else {
            TimelineTime::new(7, 4).unwrap()
        };
        let nested_history = if temporal_child {
            TimelineTime::new(2, 3).unwrap()
        } else {
            TimelineTime::new(5, 3).unwrap()
        };
        let temporal_offset = TimelineTime::new(1, 2).unwrap();
        let child_calls = Arc::new(AtomicUsize::new(0));
        let child_live = Arc::new(AtomicUsize::new(0));
        let child_history = TimelineTime::new(1, 2).unwrap();
        let child_weight = 0.375;
        let child_solid = Color { r: 3.0, g: -0.25, b: 1.5, a: 1.0 };
        let definition = register_named_factory(NamedFactory {
            calls: calls.clone(),
            live: live.clone(),
            metadata: completion == Completion::Metadata,
            time: history,
            right_weight: 0.75,
        });
        let mut sequence = Sequence::new("Actual registered Preview source handoff");
        sequence.settings.frame_rate = Rational::new(4, 1);
        sequence.settings.resolution = Resolution { width: 2, height: 2 };
        sequence.settings.color.input.auto_tone_map_media = false;
        if child_space.is_some() {
            sequence.settings.color.working_color_space =
                mondrian_core::WorkingColorSpace::LinearRec709;
        }
        sequence.video_tracks.clear();
        let base = Color { r: 2.0, g: -0.5, b: 1.0, a: 1.0 };
        let blue = Color { r: 0.0, g: 0.0, b: 3.0, a: 1.0 };
        let mut lower = Track::new_video("Shared lower stack");
        lower
            .add_clip(
                Clip::new_solid_color(
                    AssetId::new(),
                    base,
                    TimelineTime::ZERO,
                    TimelineTime::new(4, 1).unwrap(),
                )
                .unwrap(),
            )
            .unwrap();
        let mut left =
            Clip::new(asset, TimelineTime::ZERO, TimelineTime::new(2, 1).unwrap()).unwrap();
        left.media_interpretation_mut().unwrap().color_space_override = Some(ColorSpace::Rec709);
        if temporal_child && !temporal_nested {
            left.add_effect_node(super::processor_source_tests::finite_temporal_prefix(
                temporal_offset,
            ));
        }
        let mut sampled_child = None;
        let child = if nested {
            let mut child = Sequence::new("Runtime named child");
            child.settings.frame_rate = Rational::new(3, 1);
            child.settings.resolution = sequence.settings.resolution;
            child.settings.preview.resolution_scale = 1.0;
            child.settings.color = sequence.settings.color.clone();
            let nested =
                Clip::new_nested_sequence(child.id, left.position, left.duration, None).unwrap();
            let child_left = left.id;
            let original = std::mem::replace(&mut left, nested);
            if temporal_nested {
                let mut sampled = Sequence::new("Canonical sampled child");
                sampled.settings.frame_rate = Rational::new(5, 1);
                sampled.settings.resolution = child.settings.resolution;
                if child_domain {
                    sampled.settings.resolution = Resolution { width: 3, height: 1 };
                    sampled.settings.pixel_aspect_ratio =
                        mondrian_core::timeline_data::PixelAspectRatio::D1DvNtscWidescreen;
                }
                sampled.settings.preview.resolution_scale = 1.0;
                sampled.settings.color = child.settings.color.clone();
                let mut placement = Clip::new_nested_sequence(
                    sampled.id,
                    original.position,
                    original.duration,
                    None,
                )
                .unwrap();
                placement.add_effect_node(super::processor_source_tests::finite_temporal_prefix(
                    temporal_offset,
                ));
                sampled.video_tracks[0].add_clip(original).unwrap();
                child.video_tracks[0].add_clip(placement).unwrap();
                sampled_child = Some(sampled);
            } else {
                child.video_tracks[0].add_clip(original).unwrap();
            }
            if let Some(space) = child_space {
                child.settings.color.working_color_space = space;
                let right = Clip::new_solid_color(
                    AssetId::new(),
                    child_solid,
                    TimelineTime::new(2, 1).unwrap(),
                    TimelineTime::new(2, 1).unwrap(),
                )
                .unwrap();
                let mut transition = VideoTransition::cross_dissolve(
                    child_left,
                    right.id,
                    TimelineTimeRange::new(
                        TimelineTime::new(3, 2).unwrap(),
                        TimelineTime::new(1, 1).unwrap(),
                    )
                    .unwrap(),
                );
                transition.transition_type = VideoTransitionType::External {
                    definition_id: register_named_factory(NamedFactory {
                        calls: child_calls.clone(),
                        live: child_live.clone(),
                        metadata: false,
                        time: child_history,
                        right_weight: child_weight,
                    }),
                };
                child.video_tracks[0].add_clip(right).unwrap();
                child.video_transitions.push(transition);
            }
            Some(child)
        } else {
            None
        };
        let mut right = Clip::new_solid_color(
            AssetId::new(),
            blue,
            TimelineTime::new(2, 1).unwrap(),
            TimelineTime::new(2, 1).unwrap(),
        )
        .unwrap();
        for (clip, opacity) in [(&mut left, 0.5), (&mut right, 0.25)] {
            clip.apply_property_mutation(mondrian_core::PropertyMutation::SetStaticValue {
                path: mondrian_timeline::clip::Transform2D::OPACITY_PATH.into(),
                value: mondrian_core::PropertyValue::Float(opacity),
            })
            .unwrap();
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
        let mut endpoints = Track::new_video("Original endpoint pair");
        endpoints.add_clip(left).unwrap();
        endpoints.add_clip(right).unwrap();
        sequence.video_tracks.extend([lower, endpoints]);
        sequence.video_transitions.push(transition);
        let mut state = AppState::new();
        pin_standard_execution_resources(&mut state);
        if child_space.is_some() {
            *state.test_project_color_environment_mut() =
                mondrian_core::ProjectColorEnvironment::new(mondrian_core::ColorEngine::Aces {
                    preset: mondrian_core::AcesConfigPreset::StudioV4Aces2Ocio25,
                });
        }
        state.test_set_asset_library(Some(library));
        state.test_set_sequence(Some(sequence));
        let source_color = child.as_ref().filter(|_| child_space.is_some()).map(|child| {
            child
                .settings
                .root_program_color_context(state.project_color_environment())
                .unwrap()
        });
        let reference_programs = child_domain.then(|| {
            (
                Arc::new(
                    mondrian_renderer::PreparedVisualProgram::prepare(child.as_ref().unwrap())
                        .unwrap(),
                ),
                Arc::new(
                    mondrian_renderer::PreparedVisualProgram::prepare(
                        sampled_child.as_ref().unwrap(),
                    )
                    .unwrap(),
                ),
            )
        });
        if let Some(child) = child {
            state.test_add_sequence(child);
        }
        if let Some(child) = sampled_child {
            state.test_add_sequence(child);
        }
        // Explicit 4 fps fixture: frame 8 is 2s, beyond the raw two-frame file.
        // A current endpoint prefetch would fail instead of fetching 7/4s.
        state.seek(8).unwrap();
        let runtime = PreviewProductionRuntime::<()>::try_new_boxed().unwrap();
        runtime.synchronize_transport_intent(state.preview_transport_intent());
        let snapshot = state.preview_execution_snapshot(Instant::now());
        let sequence = state.active_sequence().unwrap();
        let color = sequence
            .settings
            .root_program_color_context(state.project_color_environment())
            .unwrap();
        let key = FrameEvaluationKey {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            author_generation: snapshot.authoring().unwrap().author_generation(),
            frame: 8,
            width: 2,
            height: 2,
            runtime_scale: snapshot.transport().runtime_scale(),
            raster_requirement: PreviewRasterRequirement::Viewer,
            display_color_space: ColorSpace::Srgb,
            display_contract_identity: None,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let evaluation = loop {
            runtime.poll_playback_work(None, snapshot.transport().intent());
            match runtime.acquire_frame_evaluation(
                &snapshot,
                &state,
                sequence,
                8,
                2,
                2,
                color.clone(),
                key,
            ) {
                FrameResolutionOutcome::Ready(ready) => break ready,
                FrameResolutionOutcome::Pending(_) => {}
                FrameResolutionOutcome::Unavailable(reason) => {
                    panic!("registered evaluation: {}", reason.detail())
                }
                FrameResolutionOutcome::Empty => panic!("nonempty original plan"),
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "root resolution never executes DSP"
        );
        assert_eq!(
            child_calls.load(Ordering::SeqCst),
            0,
            "source capture never enters child DSP"
        );
        assert_eq!(evaluation.reuse_policy, EvaluationReusePolicy::Transient);
        assert!(evaluation.render_cache_identity.is_none());
        assert!(matches!(
            crate::app::preview_viewer_plan::gpu_composite_layers_for_resolved_with_session(
                &evaluation.elements,
                color.working_color_space(),
                &mut runtime.scratch.borrow_mut()
            ),
            Err(mondrian_renderer::GpuCompositingBlockerReason::EffectRequiresCpu)
        ));
        let view = ResolvedPlanView::from_evaluation(
            &evaluation,
            evaluation.output_key.clone(),
            evaluation.output_key.clone(),
            false,
        );
        let expected = if completion == Completion::Metadata {
            std::fs::remove_file(&path).unwrap();
            vec![[0.; 4]; 4]
        } else {
            let source_color = source_color.as_ref().unwrap_or(&color);
            let request = PreviewTimelineMediaRequest {
                stabilization_sources: Vec::new(),
                image_scale_requirement: EffectImageScaleRequirement::Unit,
                asset_id: asset,
                color_space_override: Some(ColorSpace::Rec709),
                alpha_interpretation: Default::default(),
                picture_overrides: Default::default(),
                // Independent declared-child-grid reference, before any effect sampling.
                source_sample: SourceSampleTarget::covering(if child_space.is_some() {
                    child_history
                } else if temporal_nested {
                    // 2/3 on the declared 5fps source grid selects3/5.
                    TimelineTime::new(3, 5).unwrap()
                } else if nested {
                    nested_history
                } else {
                    history
                }),
                target_resolution: sequence.settings.resolution,
                input_color: source_color.media_input(false),
                cpu_working_required: true,
            };
            let decode = |request: &PreviewTimelineMediaRequest| {
                let source = runtime
                    .media_preview_key_for_timeline_request(
                        &snapshot,
                        request,
                        MediaKeyIntent::FrozenRecipe,
                    )
                    .unwrap();
                let until = Instant::now() + Duration::from_secs(10);
                loop {
                    runtime.poll_playback_work(None, snapshot.transport().intent());
                    match runtime.media_frame_for_frozen_key(source.clone(), runtime.media_source_work_policy(&snapshot), true) {
                    crate::app::preview_timeline_execution::PreviewTimelineMediaFrame::Ready(frame) => break (
                        frame.working_frame().unwrap().frame.clone(),
                        frame.logical_resolution(), frame.source_to_display_affine(),
                    ),
                    crate::app::preview_timeline_execution::PreviewTimelineMediaFrame::Unavailable { reason } => panic!("reference decode: {}", reason.detail()),
                    _ => {},
                }
                    assert!(Instant::now() < until);
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
            let reference_pixels = |(frame, authoring, affine): (
                mondrian_renderer::CpuColorFrame,
                Resolution,
                [f32; 6],
            ),
                                    frame_index| {
                if let Some((_, sampled)) = &reference_programs {
                    let rendered = compose_child_reference(
                        sampled,
                        frame_index,
                        &frame,
                        authoring,
                        affine,
                        source_color,
                    );
                    let rgba = rendered.rgba_f32();
                    rgba.data
                        .iter()
                        .map(|pixel| {
                            convert_alpha_sample(
                                *pixel,
                                rgba.alpha,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            )
                            .unwrap()
                        })
                        .collect::<Vec<_>>()
                } else {
                    frame.rgba_f32().data.clone()
                }
            };
            let pixels = reference_pixels(decode(&request), 3);
            let pixels = if temporal_child {
                let mut future = request.clone();
                future.source_sample = SourceSampleTarget::covering(if temporal_nested {
                    // 7/6 selects the5fps source frame at1s, without a second
                    // projection through the enclosing3fps grid.
                    TimelineTime::new(1, 1).unwrap()
                } else {
                    nested_history.checked_add(temporal_offset).unwrap()
                });
                let future = reference_pixels(decode(&future), 5);
                assert!(
                    pixels.iter().zip(&future).any(|(a, b)| a != b),
                    "temporal fixture must use distinct physical frames"
                );
                pixels
                    .iter()
                    .zip(&future)
                    .map(|(a, b)| std::array::from_fn(|i| a[i] * 0.75 + b[i] * 0.25))
                    .collect()
            } else {
                pixels
            };
            let pixels = if let Some((container, sampled)) = &reference_programs {
                let resolution = sampled.materialization_contract().author_resolution();
                let frame =
                    mondrian_renderer::CpuColorFrame::working(mondrian_core::WorkingRgbaF32Frame {
                        width: resolution.width,
                        height: resolution.height,
                        sampling: sampled
                            .materialization_contract()
                            .image_sampling(resolution)
                            .unwrap(),
                        alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                        color_space: source_color.working_color_space(),
                        data: pixels,
                    });
                compose_child_reference(
                    container,
                    2,
                    &frame,
                    resolution,
                    [1., 0., 0., 0., 1., 0.],
                    source_color,
                )
                .rgba_f32()
                .data
                .clone()
            } else {
                pixels
            };
            runtime.frame_store.borrow_mut().clear_media_frames();
            let pixels = if child_space.is_some() {
                let frame =
                    mondrian_renderer::CpuColorFrame::working(mondrian_core::WorkingRgbaF32Frame {
                        width: sequence.settings.resolution.width,
                        height: sequence.settings.resolution.height,
                        sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                        alpha: mondrian_core::ColorFrameAlpha::PremultipliedFloat,
                        color_space: source_color.working_color_space(),
                        data: pixels
                            .iter()
                            .map(|pixel| {
                                std::array::from_fn(|i| {
                                    pixel[i] * (1.0 - child_weight)
                                        + [
                                            child_solid.r,
                                            child_solid.g,
                                            child_solid.b,
                                            child_solid.a,
                                        ][i] * child_weight
                                })
                            })
                            .collect(),
                    });
                mondrian_renderer::CpuColorTransformExecutor::working_to_working_with_session(
                    &frame,
                    color.working_color_space(),
                    color.engine(),
                    &mut mondrian_renderer::RenderCpuColorExecutionSession::new(0),
                )
                .unwrap()
                .frame
                .rgba_f32()
                .data
                .clone()
            } else {
                pixels
            };
            pixels
                .iter()
                .map(|p| {
                    std::array::from_fn(|i| {
                        let b = [base.r, base.g, base.b, base.a][i];
                        let r = [blue.r, blue.g, blue.b, blue.a][i];
                        (p[i] * 0.5 + b * (1.0 - p[3] * 0.5)) * 0.25 + (r * 0.25 + b * 0.75) * 0.75
                    })
                })
                .collect()
        };
        let attempts = if completion == Completion::SourceErrorThenRecover {
            2
        } else {
            1
        };
        for attempt in 0..attempts {
            assert!(matches!(
                runtime.schedule_cpu_fallback(
                    &snapshot,
                    &view,
                    2,
                    2,
                    false,
                    PreviewCpuOutputTarget::WorkingGpu
                ),
                PreviewGpuFrameState::Loading
            ));
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut held_source = false;
            loop {
                if let Some(result) = runtime.cpu_fallback_task.as_ref().unwrap().try_poll() {
                    match result {
                        PreviewCpuFallbackResult::SourceRequest(mut request) => {
                            assert_ne!(
                                completion,
                                Completion::Metadata,
                                "empty ROI never decodes even missing Media"
                            );
                            held_source = true;
                            assert_eq!(
                                calls.load(Ordering::SeqCst),
                                attempt + 1,
                                "one entered invocation per attempt"
                            );
                            if child_space.is_some() {
                                assert_eq!(
                                    child_calls.load(Ordering::SeqCst),
                                    attempt + 1,
                                    "nested provider stays entered while its original source waits"
                                );
                            }
                            if completion == Completion::SourceErrorThenRecover && attempt == 0 {
                                assert!(request.poll(|_, _| crate::app::preview_timeline_execution::PreviewTimelineMediaFrame::Unavailable {
                                    reason: crate::app::preview_unavailability::PreviewUnavailability::failed(PreviewOutputStage::TimelineComposite, "owned original producer failure"),
                                }, |_| panic!("media control must not dispatch a title"),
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
                            assert!(completion == Completion::Metadata || held_source);
                            assert!(
                                completion != Completion::SourceErrorThenRecover || attempt == 1
                            );
                            let crate::app::preview_frame_store::PreviewViewerCpuFrame::Working(
                                frame,
                            ) = &ready.frame
                            else {
                                panic!("original working result")
                            };
                            assert_eq!(frame.rgba_f32().data.len(), expected.len());
                            for (a, e) in frame.rgba_f32().data.iter().zip(&expected) {
                                let a = convert_alpha_sample(
                                    *a,
                                    frame.descriptor().alpha,
                                    mondrian_core::ColorFrameAlpha::PremultipliedFloat,
                                )
                                .unwrap();
                                for c in 0..4 {
                                    assert!(
                                        (a[c] - e[c]).abs() < 1e-6,
                                        "physical channel {c}: {a:?} != {e:?}"
                                    );
                                }
                            }
                            break;
                        }
                        PreviewCpuFallbackResult::Failed(failed) => {
                            assert!(
                                completion == Completion::SourceErrorThenRecover && attempt == 0,
                                "{}",
                                failed.reason
                            );
                            assert!(failed.reason.contains("owned original producer failure"));
                            break;
                        }
                        _ => {}
                    }
                }
                runtime.poll_finished_outcome(None);
                runtime.pump_processor_source_requests();
                assert!(
                    Instant::now() < deadline,
                    "registered fallback did not settle: {completion:?}, attempt={attempt}, source={held_source}, calls={}, live={}, pending={}", calls.load(Ordering::SeqCst), live.load(Ordering::SeqCst), runtime.pending_processor_sources.borrow().len()
                );
                std::thread::sleep(Duration::from_millis(1));
            }
            runtime.retire_cpu_fallback_pending();
        }
        runtime.shutdown_and_wait();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            attempts,
            "no DSP replay during source waits"
        );
        assert_eq!(
            live.load(Ordering::SeqCst),
            0,
            "original CPU bank retires its instance"
        );
        assert_eq!(
            child_calls.load(Ordering::SeqCst),
            if child_space.is_some() && completion != Completion::Metadata {
                attempts
            } else {
                0
            },
            "child DSP is neither replayed nor admitted by metadata"
        );
        assert_eq!(
            child_live.load(Ordering::SeqCst),
            0,
            "the same original bank retires child instances"
        );
    }
}
