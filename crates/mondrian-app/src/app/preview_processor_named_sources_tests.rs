//! Owned Preview source/compositor controls, below closed product admission.
use super::*;
use mondrian_core::automation::PropertyHost;
use mondrian_core::{AssetId, Color, ProjectColorEnvironment, TimelineTimeRange};
use mondrian_effects::*;
use mondrian_renderer::{
    PreparedVisualChildCanvasPolicy, PreparedVisualFrameClosureRequest,
    PreparedVisualFrameEvaluation, TimelineCompositeElement, TimelineCompositeOptions,
    TimelineCompositeScratch, TimelineEffectColorRuntime, TimelineSolidColorLayer,
};
use mondrian_timeline::{Clip, Sequence, Track, VideoTransition, VideoTransitionType};
use std::{
    num::NonZeroU16,
    sync::atomic::{AtomicUsize, Ordering},
};

fn runtime_child_root(
    child: &Sequence,
) -> Arc<PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>> {
    let mut root = Sequence::new("Frozen runtime child owner");
    root.settings.frame_rate = Rational::new(4, 1);
    root.settings.resolution = Resolution { width: 4, height: 2 };
    root.settings.color.working_color_space = WorkingColorSpace::LinearRec709;
    root.settings.color.input.auto_tone_map_media = false;
    root.video_tracks.clear();
    let left = Clip::new_nested_sequence(
        child.id,
        TimelineTime::ZERO,
        TimelineTime::new(2, 1).unwrap(),
        None,
    )
    .unwrap();
    let right = Clip::new_nested_sequence(
        child.id,
        TimelineTime::new(2, 1).unwrap(),
        TimelineTime::new(2, 1).unwrap(),
        None,
    )
    .unwrap();
    let mut transition = VideoTransition::cross_dissolve(
        left.id,
        right.id,
        TimelineTimeRange::new(
            TimelineTime::new(3, 2).unwrap(),
            TimelineTime::new(1, 1).unwrap(),
        )
        .unwrap(),
    );
    let definition = format!("test.preview.child-origin.{}", AssetId::new());
    register_effect_definition(
        EffectDefinition::new(
            &definition,
            "Runtime child metadata",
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
            Arc::new(NamedRecipeDeclaration),
            0,
        ),
    )
    .unwrap();
    transition.transition_type = VideoTransitionType::External { definition_id: definition };
    let mut track = Track::new_video("Repeated child endpoints");
    track.add_clip(left).unwrap();
    track.add_clip(right).unwrap();
    root.video_tracks.push(track);
    root.video_transitions.push(transition);
    let program = Arc::new(PreparedVisualProgram::prepare(&root).unwrap());
    let mut scratch = TimelineCompositeScratch::default();
    Arc::new(
        mondrian_renderer::prepare_visual_frame_closure(
            PreparedVisualFrameClosureRequest {
                root_sequence: &root,
                sequences: &[],
                root_position: FramePosition::new(8, root.time_base()),
                root_resolution: root.settings.resolution,
                root_color_context: root
                    .settings
                    .root_program_color_context(&ProjectColorEnvironment::new(
                        mondrian_core::ColorEngine::Aces {
                            preset: mondrian_core::AcesConfigPreset::StudioV4Aces2Ocio25,
                        },
                    ))
                    .unwrap(),
                child_canvas_policy: PreparedVisualChildCanvasPolicy::Authored,
            },
            |_| Ok(program.clone()),
            |program, position, resolution, _, _| {
                let extent = EffectFrameExtent::new(resolution.width, resolution.height);
                let frame = mondrian_renderer::prepare_timeline_frame_execution_uncached(
                    program,
                    TimelineFrameExecutionRequest::new(
                        TimelineEvaluationRequest::preview(position, 1.0),
                        1,
                        EffectExecutionContinuity::Discontinuous,
                        extent,
                        extent.full_frame_roi(),
                        ExecutionCancellationToken::new(),
                    ),
                )
                .map_err(|error| error.to_string())?;
                Ok(PreparedVisualFrameEvaluation::new(frame, ()))
            },
        )
        .unwrap()
        .try_map_payload(|node, _| {
            PreparedTimelinePreviewEffectRoutes::prepare(
                node.evaluation().plan(),
                node.evaluation().execution_request().frame_extent(),
                EffectGraphExecutionBudget::new(0, 0, 0, 0, 0),
                &mut scratch,
                |_| None,
            )
        })
        .unwrap(),
    )
}

fn runtime_child_frame(
    root: &mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    program: Arc<PreparedVisualProgram>,
    policy: PreparedVisualChildCanvasPolicy,
) -> PreparedVisualFrameClosure<()> {
    let TimelineRenderPlanElement::RegisteredTransition(transition) =
        &root.evaluation().plan().elements[0]
    else {
        panic!("registered owner")
    };
    let time = TimelineTime::new(1, 2).unwrap();
    let placement = root
        .program()
        .transition_input_placement_at(
            transition.evaluator().binding().named_inputs().unwrap(),
            0,
            time,
        )
        .unwrap();
    let mondrian_renderer::TimelineTransitionInputPlan::NestedSequence(nested) =
        mondrian_renderer::evaluate_prepared_transition_endpoint_uncached(
            root.program(),
            placement,
            time,
            root.position().time_base,
        )
        .unwrap()
    else {
        panic!("original nested endpoint")
    };
    mondrian_renderer::prepare_nested_visual_frame_closure(
        &root.source_context(),
        nested.placement,
        &nested.temporal_source(),
        mondrian_renderer::PreparedVisualNestedSample::ProcessorInput,
        policy,
        |_| Ok(Some(program.clone())),
        |program, position, resolution, _, scale| {
            let extent = EffectFrameExtent::new(resolution.width, resolution.height);
            Ok(PreparedVisualFrameEvaluation::new(
                mondrian_renderer::prepare_timeline_frame_execution_uncached(
                    program,
                    TimelineFrameExecutionRequest::new(
                        TimelineEvaluationRequest::preview(position, scale),
                        1,
                        EffectExecutionContinuity::Discontinuous,
                        extent,
                        extent.full_frame_roi(),
                        ExecutionCancellationToken::new(),
                    ),
                )
                .map_err(|error| error.to_string())?,
                (),
            ))
        },
    )
    .unwrap()
}

#[test]
fn runtime_child_source_recipes_keep_frozen_program_domain_and_exact_sample() {
    let raw = source_scope_fixture();
    let mut child = raw.sequence.clone();
    child.settings.resolution = Resolution { width: 4, height: 2 };
    child.settings.preview.resolution_scale = 1.0;
    let program = Arc::new(PreparedVisualProgram::prepare(&child).unwrap());
    let closure = runtime_child_root(&child);
    let root = closure.node(closure.root()).unwrap();
    let mut resolutions = 0;
    let definitions = PreviewProcessorSourceDefinitions::capture(
        &closure,
        PreparedVisualChildCanvasPolicy::Authored,
        |id| {
            assert_eq!(id, child.id);
            resolutions += 1;
            Ok(program.clone())
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        resolutions, 1,
        "repeated placements share immutable source definitions"
    );
    let mut work = PreviewProcessorSourceWork::from_node_bindings(raw.policy, std::iter::empty())
        .with_visual_closure(closure.clone())
        .with_source_definitions(Some(definitions));
    let mut frozen = Vec::new();
    work.freeze_processor_sources(|request| {
        frozen.push(request.clone());
        let mut key = raw.key.clone();
        key.asset_id = request.asset_id;
        key.decode = key.decode.at_source_sample(request.source_sample).unwrap();
        Ok(key)
    })
    .unwrap();
    let scale_count = [
        EffectImageScaleRequirement::Any,
        EffectImageScaleRequirement::Unit,
    ]
    .len();
    assert_eq!(
        frozen.len(),
        scale_count,
        "one recipe per actual image scale, independent of placements"
    );
    let first_count = frozen.len();
    work.freeze_processor_sources(|_| panic!("capture is idempotent")).unwrap();
    assert_eq!(first_count, scale_count);
    let frame = runtime_child_frame(
        root,
        program.clone(),
        PreparedVisualChildCanvasPolicy::Authored,
    );
    let node = frame.node(frame.root()).unwrap();
    let context = node.source_context();
    work.validate_context(root, &context).unwrap();
    let TimelineRenderPlanElement::Media(media) = &node.evaluation().plan().elements[0] else {
        panic!("file-backed child")
    };
    let plan = node
        .program()
        .clip_processor_input_plan(media.placement, node.evaluation().execution_request())
        .unwrap();
    let mut source = plan.current_source().unwrap();
    let sample = SourceSampleTarget::strict_predecessor(TimelineTime::new(7, 3).unwrap());
    let TimelineTemporalSource::Media { source_sample, .. } = &mut source else {
        unreachable!()
    };
    *source_sample = sample;
    let key = work
        .source_key_in_context(
            root,
            &context,
            &plan,
            &source,
            EffectImageScaleRequirement::Unit,
        )
        .unwrap();
    assert_eq!(
        key.source_sample(),
        sample,
        "rebind preserves boundary ownership, not just time"
    );
    assert_eq!(key.original_picture, raw.key.original_picture);
    let foreign = runtime_child_frame(
        root,
        Arc::new(PreparedVisualProgram::prepare(&child).unwrap()),
        PreparedVisualChildCanvasPolicy::Authored,
    );
    assert!(
        work.validate_context(
            root,
            &foreign.node(foreign.root()).unwrap().source_context()
        )
        .is_err(),
        "equal author values cannot replace frozen Program ownership"
    );
    let scaled = runtime_child_frame(
        root,
        program,
        PreparedVisualChildCanvasPolicy::preview_scaled(2).unwrap(),
    );
    assert!(
        work.validate_context(root, &scaled.node(scaled.root()).unwrap().source_context())
            .is_err(),
        "another raster cannot borrow this source domain"
    );
    let foreign_root = runtime_child_root(&child);
    assert!(work
        .validate_context(foreign_root.node(foreign_root.root()).unwrap(), &context)
        .is_err());
    let TimelineTemporalSource::Media { asset_id, .. } = &mut source else {
        unreachable!()
    };
    *asset_id = AssetId::new();
    assert!(
        work.source_key_in_context(
            root,
            &context,
            &plan,
            &source,
            EffectImageScaleRequirement::Unit
        )
        .is_err(),
        "interpretation changes refuse before transport"
    );
}

#[test]
fn runtime_child_source_free_definitions_change_original_task_correlation() {
    use crate::app::preview_viewer_plan::{
        viewer_preview_cache_key_for_resolved_plan, ResolvedPreviewElement,
    };
    let mut child = Sequence::new("Source-free runtime generator");
    child.settings.frame_rate = Rational::new(3, 1);
    child.settings.resolution = Resolution { width: 4, height: 2 };
    child.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                Color { r: 2.0, g: -0.5, b: 1.0, a: 0.5 },
                TimelineTime::ZERO,
                TimelineTime::new(2, 1).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
    let closure = runtime_child_root(&child);
    let node = closure.node(closure.root()).unwrap();
    let base = PreviewProcessorSourceWork::from_node_bindings(
        source_scope_fixture().policy,
        std::iter::empty(),
    )
    .with_visual_closure(closure.clone());
    let capture = |child: &Sequence| {
        let program = Arc::new(PreparedVisualProgram::prepare(child).unwrap());
        let definitions = PreviewProcessorSourceDefinitions::capture(
            &closure,
            PreparedVisualChildCanvasPolicy::Authored,
            |_| Ok(program.clone()),
        )
        .unwrap()
        .unwrap();
        base.clone().with_source_definitions(Some(definitions))
    };
    let original = capture(&child);
    child.video_tracks[0].clips[0]
        .apply_property_mutation(mondrian_core::PropertyMutation::SetStaticValue {
            path: mondrian_timeline::clip::Transform2D::OPACITY_PATH.into(),
            value: mondrian_core::PropertyValue::Float(0.25),
        })
        .unwrap();
    let changed = capture(&child);
    let TimelineRenderPlanElement::RegisteredTransition(plan) =
        &node.evaluation().plan().elements[0]
    else {
        panic!("registered original owner")
    };
    let element = |sources| ResolvedPreviewElement::RegisteredTransition {
        plan: plan.clone(),
        node: node.id(),
        sources,
    };
    let key = |elements: &[ResolvedPreviewElement]| {
        viewer_preview_cache_key_for_resolved_plan(
            node.sequence_id(),
            node.execution_resolution().width,
            node.execution_resolution().height,
            elements,
            node.color_context(),
            ImageSampling::UNIT_SQUARE,
        )
    };
    assert_ne!(
        key(&[element(original.clone())]),
        key(&[element(changed.clone())]),
        "tasks with different child generators cannot accept each other's completion"
    );
    assert!(std::ptr::eq(
        original.resolved_node(&[element(original.clone())]).unwrap().unwrap(),
        node
    ));
    assert!(original
        .resolved_node(&[element(changed)])
        .unwrap_err()
        .contains("mixes original source snapshots"));
}

#[derive(Debug, Clone)]
struct NamedProbe {
    calls: Arc<AtomicUsize>,
    time: TimelineTime,
    metadata: bool,
}

impl EffectFloatProcessorFactory for NamedProbe {
    fn occurrence_kind(&self) -> EffectProcessorOccurrenceKind {
        EffectProcessorOccurrenceKind::VideoTransition
    }
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        EffectFloatProcessorInputRole::NamedImages(NonZeroU16::new(2).unwrap())
    }
    fn requires_input_service(&self) -> bool {
        true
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
        Ok(Box::new(self.clone()))
    }
}

fn input_failure(error: EffectTemporalExecutionError) -> EffectProcessorInvocationError {
    EffectProcessorInvocationError::InputFailed(Box::new(EffectExecutionError::TemporalInput {
        source: Box::new(error),
    }))
}

impl EffectFloatProcessorInstance for NamedProbe {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let scope = control
            .input_scope::<mondrian_renderer::TimelineTransitionInputScope>()
            .unwrap();
        assert_ne!(
            self.time,
            scope.sequence_time(),
            "fixture requests a historical image"
        );
        let request = EffectProcessorInputRequest {
            time: self.time,
            frame_extent: frame.extent(),
            sampling: frame.sampling(),
            format: frame.format(),
            region: if self.metadata {
                EffectProcessorInputRegion::PixelBounds { min: [0, 0], max: [0, 0] }
            } else {
                EffectProcessorInputRegion::FullFrame
            },
            deadline: Instant::now() + Duration::from_secs(30),
        };
        let (left, origin) = resources
            .resolve_named_input_f32(0, request, 0, control)
            .map_err(input_failure)?
            .into_image()
            .unwrap();
        let (right, _) = resources
            .resolve_named_input_f32(1, request, left.retained_bytes(), control)
            .map_err(input_failure)?
            .into_image()
            .unwrap();
        assert_eq!(origin, [0, 0]);
        assert_eq!(
            left.format().alpha(),
            mondrian_core::ColorFrameAlpha::PremultipliedFloat
        );
        assert_eq!(right.format(), left.format());
        assert_eq!(left.time(), self.time);
        assert_eq!(right.time(), self.time);
        assert!(
            control.resolves_named_processor_inputs(),
            "original service restored before DSP continues"
        );
        if self.metadata {
            assert!(left.pixels().is_empty() && right.pixels().is_empty());
        } else {
            // Independent slot oracles also catch swapped endpoints: the final
            // average alone is symmetric and could hide that routing error.
            assert!(left.pixels().iter().all(|pixel| *pixel == [3., 0.75, 0., 1.]));
            assert!(right.pixels().iter().all(|pixel| *pixel == [1.5, -0.375, 1.5, 1.]));
            for ((out, a), b) in
                frame.pixels_mut().iter_mut().zip(left.pixels()).zip(right.pixels())
            {
                *out = std::array::from_fn(|i| (a[i] + b[i]) * 0.5);
            }
        }
        Ok(None)
    }
}

#[test]
fn original_preview_node_prepares_historical_named_pixels_on_the_existing_transport_and_bank() {
    for metadata in [false, true] {
        let raw = source_scope_fixture();
        let mut sequence = Sequence::new("original Preview named input owner");
        sequence.settings.frame_rate = Rational::new(4, 1);
        sequence.settings.resolution = raw.sequence.settings.resolution;
        sequence.settings.color.input.auto_tone_map_media = false;
        sequence.video_tracks.clear();
        let color = sequence
            .settings
            .root_program_color_context(&ProjectColorEnvironment::default())
            .unwrap();
        let time = TimelineTime::new(7, 4).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let definition = format!("test.preview.named-owner.{}", AssetId::new());
        register_effect_definition(
            EffectDefinition::new(
                &definition,
                "owned Preview named owner",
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
                Arc::new(NamedProbe { calls: calls.clone(), time, metadata }),
                0,
            ),
        )
        .unwrap();
        let base = Color { r: 2.0, g: -0.5, b: 1.0, a: 1.0 };
        let mut lower = Track::new_video("original common stack");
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
        let mut endpoints = Track::new_video("original named boundary");
        let mut left = Clip::new(
            raw.key.asset_id,
            TimelineTime::ZERO,
            TimelineTime::new(2, 1).unwrap(),
        )
        .unwrap();
        let mut right = Clip::new_solid_color(
            AssetId::new(),
            Color { r: 0.0, g: 0.0, b: 3.0, a: 1.0 },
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
        endpoints.add_clip(left).unwrap();
        endpoints.add_clip(right).unwrap();
        sequence.video_tracks.extend([lower, endpoints]);
        sequence.video_transitions.push(transition);
        let program = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
        let mut scratch = TimelineCompositeScratch::default();
        let extent = EffectFrameExtent::new(
            sequence.settings.resolution.width,
            sequence.settings.resolution.height,
        );
        let closure = mondrian_renderer::prepare_visual_frame_closure(
            PreparedVisualFrameClosureRequest {
                root_sequence: &sequence,
                sequences: &[],
                root_position: FramePosition::new(8, sequence.time_base()),
                root_resolution: sequence.settings.resolution,
                root_color_context: color.clone(),
                child_canvas_policy: PreparedVisualChildCanvasPolicy::Authored,
            },
            |_| Ok(program.clone()),
            |program, position, _, _, _| {
                let owner = TimelineFrameExecutionRequest::new(
                    TimelineEvaluationRequest::analysis(position),
                    raw.owner.generation(),
                    raw.owner.continuity(),
                    extent,
                    extent.full_frame_roi(),
                    raw.owner.cancellation().clone(),
                );
                Ok(PreparedVisualFrameEvaluation::new(
                    scratch
                        .prepare_timeline_frame_execution(program, owner)
                        .map_err(|e| e.to_string())?,
                    (),
                ))
            },
        )
        .unwrap()
        .try_map_payload(|node, _| {
            PreparedTimelinePreviewEffectRoutes::prepare(
                node.evaluation().plan(),
                extent,
                EffectGraphExecutionBudget::new(0, 0, 0, 0, 0),
                &mut scratch,
                |_| None,
            )
        })
        .unwrap();
        let closure = Arc::new(closure);
        let node = closure.node(closure.root()).unwrap();
        let mut work =
            PreviewProcessorSourceWork::from_node_bindings(raw.policy, std::iter::empty())
                .with_visual_closure(closure.clone());
        work.freeze_processor_sources(|request| {
            let mut key = raw.key.clone();
            key.asset_id = request.asset_id;
            key.decode = key.decode.at_source_sample(request.source_sample).unwrap();
            key.preparation_intent = mondrian_renderer::RenderInputTransform::to_working(
                color.working_color_space(),
                false,
                color.engine().clone(),
            )
            .into();
            Ok(key)
        })
        .unwrap();
        let mut published = 0;
        {
            use crate::app::preview_viewer_plan::{
                viewer_preview_cache_key_for_resolved_plan,
                viewer_preview_plan_allows_cross_call_reuse, ResolvedPreviewElement,
            };
            let plan = node
                .evaluation()
                .plan()
                .elements
                .iter()
                .find_map(|element| match element {
                    TimelineRenderPlanElement::RegisteredTransition(plan) => Some(plan.clone()),
                    _ => None,
                })
                .unwrap();
            let element = |sources| ResolvedPreviewElement::RegisteredTransition {
                plan: plan.clone(),
                node: node.id(),
                sources,
            };
            let key = |elements: &[ResolvedPreviewElement]| {
                viewer_preview_cache_key_for_resolved_plan(
                    sequence.id,
                    extent.width(),
                    extent.height(),
                    elements,
                    &color,
                    ImageSampling::UNIT_SQUARE,
                )
            };
            let original = [element(work.clone())];
            let mut policy = raw.policy;
            policy.deadline = Some(Instant::now() + Duration::from_secs(1));
            let handed_off = PreviewProcessorSourceWork::from_elements(policy, &original);
            assert_eq!(
                handed_off.deadline(),
                policy.deadline,
                "submission policy is fresh"
            );
            assert!(std::ptr::eq(
                handed_off.resolved_node(&original).unwrap().unwrap(),
                node
            ));
            assert_eq!(
                key(&original),
                key(&[element(handed_off)]),
                "policy is not pixel identity"
            );
            let mut changed = work.clone();
            let binding = Arc::make_mut(&mut changed.bindings)
                .iter_mut()
                .find(|binding| binding.key.is_ok())
                .unwrap();
            let picture = binding.key.as_mut().unwrap().original_picture.as_mut().unwrap();
            picture.video_stream_index = picture.video_stream_index.checked_add(1).unwrap();
            let foreign = [element(changed)];
            assert_ne!(
                key(&original),
                key(&foreign),
                "frozen original stream evidence changes identity"
            );
            assert!(work
                .resolved_node(&foreign)
                .unwrap_err()
                .contains("mixes original source snapshots"));
            assert!(!viewer_preview_plan_allows_cross_call_reuse(&original));
            assert!(matches!(
                crate::app::preview_render_cache_identity::canonical_resolved_node_materialization(&original),
                Err(crate::app::preview_render_cache_identity::PreviewRenderCacheIdentityError::InvocationInputs)
            ), "an incomplete invocation dependency set is never a persistent cache identity");
        }
        #[expect(
            clippy::result_large_err,
            reason = "Existing bounded source transport returns the original owned request on backpressure"
        )]
        let mut publish = |mut request: PreviewProcessorSourceRequest| {
            let PreviewProcessorSourceDemand::Media { keys: requested_keys, .. } = &request.demand
            else {
                panic!("original media control requires media demand")
            };
            assert!(!metadata, "metadata may not publish any source request");
            published += 1;
            assert_eq!(requested_keys.len(), 1);
            assert_eq!(requested_keys[0].source_sample().time(), time);
            let resolution = node.execution_resolution();
            let frozen_key = requested_keys[0].clone();
            assert!(request.poll(
                |_, _| PreviewTimelineMediaFrame::Ready(
                    MediaPreviewFrame::from_working(
                        CpuColorFrame::working(mondrian_core::WorkingRgbaF32Frame {
                            width: resolution.width,
                            height: resolution.height,
                            sampling: ImageSampling::UNIT_SQUARE,
                            data: vec![
                                [4., 2., -1., 1.];
                                (resolution.width * resolution.height) as usize
                            ],
                            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                            color_space: color.working_color_space()
                        }),
                        resolution,
                        crate::app::preview_execution::PreviewSemanticIdentityBuilder::new(
                            b"named-source-node-control"
                        )
                        .finish_identity(),
                        mondrian_playback::FramePresentationQuality::Ready,
                        crate::app::preview_execution::PreviewDecodeExecutionSummary::default(),
                    )
                    .with_source_key(frozen_key.clone())
                ),
                |_| panic!("media control must not dispatch a title"),
                |_| panic!("pixel fixture must not request title geometry"),
            ));
            Ok(())
        };
        let layers = node
            .evaluation()
            .plan()
            .elements
            .iter()
            .map(|element| match element {
                TimelineRenderPlanElement::SolidColor(p) => {
                    TimelineCompositeElement::SolidColor(TimelineSolidColorLayer {
                        color: p.color,
                        opacity: p.opacity,
                        blend_mode: p.blend_mode,
                        transform: p.transform,
                        effect_graph: p.effect_graph.clone(),
                        frame_seed: p.frame_seed,
                        processor_input_plan: None,
                    })
                }
                TimelineRenderPlanElement::RegisteredTransition(p) => {
                    TimelineCompositeElement::RegisteredTransition(
                        p.composite_layer(p.output_alpha()),
                    )
                }
                _ => panic!("explicit fixture has only its common stack and registered occurrence"),
            })
            .collect::<Vec<_>>();
        let owner = node.evaluation().execution_request();
        let authority = mondrian_renderer::TimelineFrameExecutionAuthority::new(
            owner.generation(),
            owner.continuity(),
            owner.cancellation().clone(),
        );
        let scope = PreviewProcessorFeedbackScope {
            key: None,
            generation: owner.generation(),
            epoch: mondrian_playback::PlaybackEngine::default().snapshot().epoch,
        };
        let output = {
            let mut client = PreviewProcessorSourceClient::new(scope, &work, &mut publish);
            let mut sources = PreviewTimelineProcessorSources::new(
                &mut client,
                Some(node),
                scratch.cpu_visual_execution_lease(),
            );
            let mut inputs = mondrian_renderer::TimelineProcessorInputExecution::with_sources(
                authority,
                &mut sources,
            );
            mondrian_renderer::composite_timeline_elements_color_frame_with_inputs(
                extent.width(),
                extent.height(),
                &layers,
                TimelineCompositeOptions::default(),
                TimelineEffectColorRuntime::new(
                    color.engine(),
                    color.working_color_space(),
                    ImageSampling::UNIT_SQUARE,
                ),
                &mut scratch,
                &mut EffectProcessorControl::uncancelled(),
                Some(&mut inputs),
            )
            .unwrap()
        };
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "one original named invocation, no replay"
        );
        assert_eq!(published, usize::from(!metadata));
        let expected = if metadata {
            [0.; 4]
        } else {
            [2.25, 0.1875, 0.75, 1.]
        };
        for pixel in &output.frame.rgba_f32().data {
            assert_eq!(
                convert_alpha_sample(
                    *pixel,
                    output.frame.descriptor().alpha,
                    mondrian_core::ColorFrameAlpha::PremultipliedFloat
                )
                .unwrap(),
                expected
            );
        }
    }
}
