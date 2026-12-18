//! A historical outer input executes another registered provider on the same bank.
use super::*;
use crate::{
    PreparedVisualChildCanvasPolicy, PreparedVisualFrameClosureRequest,
    PreparedVisualFrameEvaluation, TimelineFrameExecutionRequest, TimelineProcessorSources,
};
use mondrian_core::automation::PropertyHost;
use mondrian_core::{
    AssetId, Color, FramePosition, ImageSampling, ProjectColorEnvironment, Rational, Resolution,
    TimelineTimeRange,
};
use mondrian_timeline::{Clip, Sequence, Track, VideoTransition, VideoTransitionType};

fn finite_temporal_guard_effect() -> mondrian_core::effect_data::EffectNode {
    let offset = TimelineTime::new(1, 2).unwrap();
    let kind = mondrian_core::effect_data::EffectType::External(format!(
        "test.temporal-completion-guard.{}",
        AssetId::new(),
    ));
    register_effect_definition(
        EffectDefinition::new(
            kind.key(),
            "Original temporal graph",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            temporal_input: EffectTemporalInputExtent {
                past: EffectTemporalSpan::None,
                future: EffectTemporalSpan::Finite(offset),
            },
            roi_propagation: EffectRoiPropagation::PixelLocal,
            ..EffectExecutionContract::IDENTITY
        })
        .with_graph_builder(Arc::new(move |_, _, graph| {
            graph.append_unary(EffectRenderOp::TemporalFrameBlend {
                sample_offset: offset,
                mix: 0.25,
            });
            Ok(())
        })),
    )
    .unwrap();
    mondrian_core::effect_data::EffectNode::new(kind)
}

#[test]
fn complete_frame_refuses_raw_pixels_in_place_of_an_extracted_temporal_batch() {
    let effect = finite_temporal_guard_effect();
    let mut sequence = Sequence::new("Complete frame temporal guard");
    sequence.settings.frame_rate = Rational::new(3, 1);
    sequence.settings.resolution = Resolution { width: 2, height: 2 };
    let mut clip = Clip::new(
        AssetId::new(),
        TimelineTime::ZERO,
        TimelineTime::new(4, 1).unwrap(),
    )
    .unwrap();
    clip.add_effect_node(effect);
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let program = Arc::new(crate::PreparedVisualProgram::prepare(&sequence).unwrap());
    let mut closure = crate::prepare_visual_frame_closure(
        PreparedVisualFrameClosureRequest {
            root_sequence: &sequence,
            sequences: &[],
            root_position: FramePosition::new(2, sequence.time_base()),
            root_resolution: sequence.settings.resolution,
            root_color_context: sequence
                .settings
                .root_program_color_context(&ProjectColorEnvironment::default())
                .unwrap(),
            child_canvas_policy: PreparedVisualChildCanvasPolicy::Authored,
        },
        |_| Ok(program.clone()),
        |program, position, resolution, _, _| {
            let extent = EffectFrameExtent::new(resolution.width, resolution.height);
            let frame = crate::prepare_timeline_frame_execution_uncached(
                program,
                TimelineFrameExecutionRequest::new(
                    crate::TimelineEvaluationRequest::analysis(position),
                    1,
                    EffectExecutionContinuity::Discontinuous,
                    extent,
                    extent.full_frame_roi(),
                    mondrian_core::ExecutionCancellationToken::new(),
                ),
            )
            .map_err(|error| error.to_string())?;
            Ok(PreparedVisualFrameEvaluation::new(frame, ()))
        },
    )
    .unwrap();
    let extent = EffectFrameExtent::new(
        sequence.settings.resolution.width,
        sequence.settings.resolution.height,
    );
    closure
        .bind_temporal_media_image_domains(|_, _| Ok((extent, ImageSampling::UNIT_SQUARE)))
        .unwrap();
    let node = closure.node(closure.root()).unwrap();
    assert_eq!(node.evaluation().temporal_batches().len(), 1);
    let mut supplied = 0;
    let result = crate::PreparedTimelineCompositeInput::prepare_frame(
        node,
        TimelineCompositeScratch::default().cpu_visual_execution_lease(),
        &mut |_, plan, batch, _, _| {
            assert!(
                batch.is_some(),
                "the original extracted batch must reach its producer"
            );
            supplied += 1;
            Ok(crate::TimelineCompositeInputSource::Pixels {
                placement: plan.placement(),
                frame: CpuColorFrame::working(WorkingRgbaF32Frame {
                    width: extent.width(),
                    height: extent.height(),
                    sampling: ImageSampling::UNIT_SQUARE,
                    alpha: ColorFrameAlpha::StraightCoverage,
                    color_space: node.color_context().working_color_space(),
                    data: vec![
                        [3., -0.5, 1., 1.];
                        extent.width() as usize * extent.height() as usize
                    ],
                }),
                source_authoring: sequence.settings.resolution,
                source_to_display_affine: [1., 0., 0., 0., 1., 0.],
                processor_input_plan: None,
            })
        },
        &mut |_| Ok(()),
        &mut EffectProcessorControl::uncancelled(),
    );
    let Err(error) = result else {
        panic!("raw pixels silently omitted the temporal graph")
    };
    assert!(
        error.to_string().contains("not prepared as temporal work"),
        "{error}"
    );
    assert_eq!(supplied, 1);
}

fn temporal_nested_guard_closure(
    resolution: Resolution,
    par: mondrian_core::timeline_data::PixelAspectRatio,
    policy: PreparedVisualChildCanvasPolicy,
) -> Result<crate::PreparedVisualFrameClosure<()>, crate::PreparedVisualFrameClosureError> {
    let mut parent = Sequence::new("Temporal source preparation guards");
    parent.settings.frame_rate = Rational::new(3, 1);
    parent.settings.resolution = Resolution { width: 2, height: 2 };
    let mut child = Sequence::new("Original sampled source");
    child.settings.frame_rate = Rational::new(5, 1);
    child.settings.resolution = resolution;
    child.settings.pixel_aspect_ratio = par;
    child.settings.preview.resolution_scale = 1.0;
    child.settings.color = parent.settings.color.clone();
    let mut clip = Clip::new_nested_sequence(
        child.id,
        TimelineTime::ZERO,
        TimelineTime::new(4, 1).unwrap(),
        None,
    )
    .unwrap();
    clip.add_effect_node(finite_temporal_guard_effect());
    parent.video_tracks[0].add_clip(clip).unwrap();
    let children = [child];
    crate::prepare_visual_frame_closure(
        PreparedVisualFrameClosureRequest {
            root_sequence: &parent,
            sequences: &children,
            root_position: FramePosition::new(2, parent.time_base()),
            root_resolution: parent.settings.resolution,
            root_color_context: parent
                .settings
                .root_program_color_context(&ProjectColorEnvironment::default())
                .unwrap(),
            child_canvas_policy: policy,
        },
        |sequence| {
            crate::PreparedVisualProgram::prepare(sequence)
                .map(Arc::new)
                .map_err(|error| error.to_string())
        },
        |program, position, resolution, _, _| {
            let extent = EffectFrameExtent::new(resolution.width, resolution.height);
            let frame = crate::prepare_timeline_frame_execution_uncached(
                program,
                TimelineFrameExecutionRequest::new(
                    crate::TimelineEvaluationRequest::analysis(position),
                    1,
                    EffectExecutionContinuity::Discontinuous,
                    extent,
                    extent.full_frame_roi(),
                    mondrian_core::ExecutionCancellationToken::new(),
                ),
            )
            .map_err(|error| error.to_string())?;
            Ok(PreparedVisualFrameEvaluation::new(frame, ()))
        },
    )
}

#[test]
fn temporal_nested_batches_use_child_raster_before_spatial_demands() {
    for (resolution, policy) in [
        (
            Resolution { width: 3, height: 1 },
            PreparedVisualChildCanvasPolicy::Authored,
        ),
        (
            Resolution { width: 6, height: 4 },
            PreparedVisualChildCanvasPolicy::preview_scaled(2).unwrap(),
        ),
    ] {
        let closure = temporal_nested_guard_closure(
            resolution,
            mondrian_core::timeline_data::PixelAspectRatio::Square,
            policy,
        )
        .expect("temporal child raster must be bound before spatial demands");
        assert_temporal_nested_child_image_domains(&closure);
    }
}

#[test]
fn temporal_nested_batches_use_child_sampling_before_spatial_demands() {
    let closure = temporal_nested_guard_closure(
        Resolution { width: 2, height: 2 },
        mondrian_core::timeline_data::PixelAspectRatio::D1DvNtscWidescreen,
        PreparedVisualChildCanvasPolicy::Authored,
    )
    .unwrap();
    assert_temporal_nested_child_image_domains(&closure);
}

fn assert_temporal_nested_child_image_domains(closure: &crate::PreparedVisualFrameClosure<()>) {
    let node = closure.node(closure.root()).unwrap();
    assert!(!node.evaluation().temporal_batches().is_empty());
    for batch in node.evaluation().temporal_batches() {
        for demand in batch.source_demands() {
            let id = node
                .nested_child(
                    demand.placement,
                    crate::PreparedVisualNestedSample::Temporal(demand.effect_request),
                )
                .unwrap();
            let child = closure.node(id).unwrap();
            let resolution = child.execution_resolution();
            assert_eq!(
                demand.effect_request.frame_extent(),
                EffectFrameExtent::new(resolution.width, resolution.height)
            );
            assert_eq!(
                demand.effect_request.sampling(),
                child.materialization_contract().image_sampling(resolution).unwrap()
            );
        }
    }
}

#[test]
fn temporal_nested_sources_refuse_foreign_scope_image_cancel_and_budget_before_dsp() {
    let closure = temporal_nested_guard_closure(
        Resolution { width: 2, height: 2 },
        mondrian_core::timeline_data::PixelAspectRatio::Square,
        PreparedVisualChildCanvasPolicy::Authored,
    )
    .unwrap();
    let node = closure.node(closure.root()).unwrap();
    for (fault, expected) in [
        ("foreign", "another original frame node"),
        ("extent", "image differs from its original temporal demand"),
        ("time", "image differs from its original temporal demand"),
        ("scope", "no admitted complete input work"),
        ("cancel", "canceled"),
        ("budget", "budget"),
    ] {
        let mut resolved = 0;
        let result = crate::PreparedTimelineCompositeInput::prepare_frame(
            node,
            TimelineCompositeScratch::default().cpu_visual_execution_lease(),
            &mut |_, plan, temporal, _, _| {
                let batch = temporal.expect("original temporal batch");
                let first = &batch.source_demands()[0];
                let sampled_id = node
                    .nested_child(
                        first.placement,
                        crate::PreparedVisualNestedSample::Temporal(first.effect_request),
                    )
                    .unwrap();
                let checked_node = if fault == "foreign" {
                    closure.node(sampled_id).unwrap()
                } else {
                    node
                };
                let mut stop = || Some(mondrian_effects::EffectProcessorStopReason::Canceled);
                let mut control = if fault == "cancel" {
                    EffectProcessorControl::new(&mut stop)
                } else {
                    EffectProcessorControl::uncancelled()
                };
                crate::TimelineCompositeInputSource::temporal_nested(
                    &closure,
                    checked_node,
                    batch,
                    plan.clone(),
                    &mut |id, admit, control| {
                        resolved += 1;
                        let child = closure.node(id).unwrap();
                        let input = crate::PreparedTimelineCompositeInput::prepare_frame(
                            child,
                            TimelineCompositeScratch::default().cpu_visual_execution_lease(),
                            &mut |_, _, _, _, _| panic!("empty child has no pixel producer"),
                            admit,
                            control,
                        )?;
                        let mut image = input.image().unwrap();
                        if fault == "extent" {
                            image.extent = EffectFrameExtent::new(
                                image.extent.width() + 1,
                                image.extent.height(),
                            );
                            image.roi = image.extent.full_frame_roi();
                        }
                        if fault == "time" {
                            image.time =
                                image.time.checked_add(TimelineTime::new(1, 2).unwrap()).unwrap();
                        }
                        let work = crate::PreparedTimelineCompositeInput::prepare(
                            image,
                            0,
                            Vec::new(),
                            Vec::new(),
                            child.author_resolution(),
                            child.color_context().working_color_space(),
                            TimelineCompositeScratch::default().cpu_visual_execution_lease(),
                        )?;
                        crate::TimelineCompositeInputSource::deferred(
                            batch.placement(),
                            mondrian_effects::PreparedEffectProcessorInput::from_work(work, admit)?,
                            child.color_context().clone(),
                            child.author_resolution(),
                            [1., 0., 0., 0., 1., 0.],
                            (fault != "scope").then(|| plan.clone()),
                            admit,
                        )
                    },
                    &mut |bytes| {
                        if fault == "budget" {
                            Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                                required_bytes: bytes,
                                budget_bytes: 0,
                            })
                        } else {
                            Ok(())
                        }
                    },
                    &mut control,
                )
            },
            &mut |_| Ok(()),
            &mut EffectProcessorControl::uncancelled(),
        );
        let Err(error) = result else {
            panic!("{fault} preparation silently accepted")
        };
        assert!(
            error.to_string().to_lowercase().contains(expected),
            "{fault}: {error}"
        );
        assert_eq!(
            resolved,
            usize::from(matches!(fault, "extent" | "time" | "scope"))
        );
    }
}

#[derive(Debug, Default)]
struct RecursiveFacts {
    calls: [AtomicUsize; 2],
}

#[derive(Debug, Clone)]
struct RecursiveProvider {
    index: usize,
    time: Option<TimelineTime>,
    facts: Arc<RecursiveFacts>,
}
impl EffectFloatProcessorFactory for RecursiveProvider {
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
impl EffectFloatProcessorInstance for RecursiveProvider {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        self.facts.calls[self.index].fetch_add(1, Ordering::SeqCst);
        let scope = control.input_scope::<TimelineTransitionInputScope>().unwrap();
        let request = EffectProcessorInputRequest {
            time: self.time.unwrap_or(scope.sequence_time()),
            frame_extent: frame.extent(),
            sampling: frame.sampling(),
            format: frame.format(),
            region: EffectProcessorInputRegion::FullFrame,
            deadline: Instant::now() + Duration::from_secs(10),
        };
        let (left, _) = resources
            .resolve_named_input_f32(0, request, 0, control)
            .map_err(input_failure)?
            .into_image()
            .unwrap();
        assert!(
            Arc::ptr_eq(
                &scope,
                &control.input_scope::<TimelineTransitionInputScope>().unwrap()
            ),
            "left input restores its admitting invocation"
        );
        let (right, _) = resources
            .resolve_named_input_f32(1, request, left.retained_bytes(), control)
            .map_err(input_failure)?
            .into_image()
            .unwrap();
        assert!(
            Arc::ptr_eq(
                &scope,
                &control.input_scope::<TimelineTransitionInputScope>().unwrap()
            ),
            "right input restores its admitting invocation"
        );
        assert!(control.resolves_named_processor_inputs());
        for ((out, a), b) in frame.pixels_mut().iter_mut().zip(left.pixels()).zip(right.pixels()) {
            *out = std::array::from_fn(|i| a[i] * 0.25 + b[i] * 0.75);
        }
        Ok(None)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecursiveFailure {
    Producer,
    Cancel,
}

struct RecursiveSources<'a> {
    node: &'a crate::PreparedVisualFrameNode<()>,
    cpu: TimelineCpuVisualExecutionLease,
    named: Vec<(
        mondrian_effects::EffectProcessorOccurrenceId,
        u16,
        TimelineTime,
    )>,
    backdrops: usize,
    failure: Option<RecursiveFailure>,
    inner: EffectProcessorOccurrenceId,
    history: TimelineTime,
    cancellation: mondrian_core::ExecutionCancellationToken,
}
impl RecursiveSources<'_> {
    fn prepare(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: Option<u16>,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert!(
            !control.resolves_named_processor_inputs(),
            "mutable source loan ends before nested DSP"
        );
        crate::PreparedTimelineCompositeInput::prepare_transition(
            self.node,
            binding,
            slot,
            request,
            self.cpu.clone(),
            &mut |_, _, _, _, _| panic!("explicit fixture has only original Solid sources"),
            admit,
            control,
        )
    }
}
impl TimelineProcessorSources for RecursiveSources<'_> {
    fn prepare_adjustment_backdrop(
        &mut self,
        scope: &Arc<crate::PreparedTimelineClipInputPlan>,
        image: EffectProcessorInputImage,
        _: &crate::TimelineFrameExecutionAuthority,
        deadline: Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert!(!control.resolves_named_processor_inputs());
        crate::PreparedTimelineCompositeInput::prepare_adjustment_backdrop(
            &self.node.source_context(),
            scope,
            image,
            deadline,
            self.cpu.clone(),
            &mut |_, _, _, _, _| panic!("the ordered fixture has only Solid sources"),
            admit,
            control,
        )
    }

    fn resolve_clip(
        &mut self,
        plan: &crate::PreparedTimelineClipInputPlan,
        batch: &crate::TimelineTemporalDemandBatch,
        current: Option<&CpuColorFrame>,
        space: WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
        plan.prepare_available_sources(batch, current, space, admit, control)
    }
    fn prepare_transition_input(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        _: &crate::TimelineFrameExecutionAuthority,
        space: WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert_eq!(space, self.node.color_context().working_color_space());
        self.named.push((binding.occurrence_id(), slot, request.time));
        if binding.occurrence_id() == self.inner
            && request.time == self.history
            && let Some(failure) = self.failure.take()
        {
            assert!(!control.resolves_named_processor_inputs());
            if failure == RecursiveFailure::Cancel {
                self.cancellation.cancel();
                return Err(EffectTemporalExecutionError::Canceled);
            }
            return Err(EffectExecutionError::InputUnavailable {
                reason: "owned nested producer failure".into(),
            }
            .into());
        }
        self.prepare(binding, Some(slot), request, admit, control)
    }
    fn prepare_transition_backdrop(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        request: EffectProcessorInputRequest,
        _: &crate::TimelineFrameExecutionAuthority,
        space: WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert_eq!(space, self.node.color_context().working_color_space());
        self.backdrops += 1;
        self.prepare(binding, None, request, admit, control)
    }
}

#[derive(Debug, Clone)]
struct AdjustmentReader(TimelineTime);

impl EffectFloatProcessorFactory for AdjustmentReader {
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        EffectFloatProcessorInputRole::NamedImages(NonZeroU16::MIN)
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

impl EffectFloatProcessorInstance for AdjustmentReader {
    fn process(
        &mut self,
        output: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        let scope = control.input_scope::<crate::PreparedTimelineClipInputPlan>().unwrap();
        let input = EffectProcessorInputRequest {
            time: self.0,
            frame_extent: output.extent(),
            sampling: output.sampling(),
            format: output.format(),
            region: EffectProcessorInputRegion::FullFrame,
            deadline: Instant::now() + Duration::from_secs(10),
        };
        let (image, _) = resources
            .resolve_named_input_f32(0, input, 0, control)
            .map_err(input_failure)?
            .into_image()
            .unwrap();
        assert!(control.input_scope_raster(&scope).is_some());
        output.pixels_mut().copy_from_slice(image.pixels());
        Ok(None)
    }
}

#[test]
fn historical_adjustment_calls_the_earlier_registered_transition_on_the_same_job() {
    use mondrian_timeline::{EffectImageInput, EffectImageInputSource};
    mondrian_core::ensure_mondrian_default_ocio_loaded().unwrap();
    let mut sequence = Sequence::new("Historical Adjustment over a registered Transition");
    sequence.settings.resolution = Resolution { width: 1, height: 1 };
    let rate = Rational::new(4, 1);
    sequence.settings.frame_rate = rate;
    let at = |frame| TimelineTime::new(frame, rate.num).unwrap();
    let contract = EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_F32,
        determinism: EffectDeterminism::Nondeterministic,
        roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
        ..EffectExecutionContract::IDENTITY
    };
    let facts = Arc::new(RecursiveFacts::default());
    let transition_key = format!("test.adjustment.history.transition.{}", AssetId::new());
    register_effect_definition(
        EffectDefinition::new(
            &transition_key,
            "Historical registered Transition",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(contract)
        .with_video_transition_processor_factory(
            Arc::new(|_, _| Ok(serde_json::json!({}))),
            Arc::new(RecursiveProvider { index: 0, time: None, facts: facts.clone() }),
            0,
        ),
    )
    .unwrap();
    let reader = EffectType::External(format!("test.adjustment.history.reader.{}", AssetId::new()));
    let history_offset = at(-3);
    register_effect_definition(
        EffectDefinition::new(
            reader.key(),
            "Historical Adjustment Reader",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(contract)
        .with_image_input_processor_factory(
            Box::new([]),
            Arc::new(|_, _, _| Ok(Some(serde_json::json!({})))),
            Arc::new(move |_| Ok(Arc::new(AdjustmentReader(history_offset)))),
            std::mem::size_of::<AdjustmentReader>(),
        ),
    )
    .unwrap();
    let left = Clip::new_solid_color(
        AssetId::new(),
        Color { r: 1., g: 0., b: 0., a: 1. },
        at(0),
        at(8),
    )
    .unwrap();
    let right = Clip::new_solid_color(
        AssetId::new(),
        Color { r: 0., g: 1., b: 0., a: 1. },
        at(8),
        at(8),
    )
    .unwrap();
    let mut transition = VideoTransition::cross_dissolve(
        left.id,
        right.id,
        TimelineTimeRange::new(at(6), at(4)).unwrap(),
    );
    transition.transition_type = VideoTransitionType::External { definition_id: transition_key };
    let occurrence = EffectProcessorOccurrenceId::VideoTransition(transition.id);
    sequence.video_transitions.push(transition);
    let mut adjustment = Clip::new_adjustment_layer(AssetId::new(), at(11), at(5)).unwrap();
    let node = mondrian_effects::instantiate_effect_node(reader).unwrap();
    let id = node.id;
    adjustment.add_effect_node(node);
    adjustment
        .set_effect_image_inputs(
            id,
            Some(
                [EffectImageInput {
                    port: "Backdrop".into(),
                    source: EffectImageInputSource::Upstream,
                }]
                .into(),
            ),
        )
        .unwrap();
    let mut track = Track::new_video("Ordered layers");
    for clip in [left, right, adjustment] {
        track.add_clip(clip).unwrap();
    }
    sequence.video_tracks = vec![track].into();
    let color = sequence
        .settings
        .root_program_color_context(&ProjectColorEnvironment::default())
        .unwrap();
    let program = Arc::new(crate::PreparedVisualProgram::prepare(&sequence).unwrap());
    let mut scratch = TimelineCompositeScratch::default();
    let cancellation = mondrian_core::ExecutionCancellationToken::new();
    let extent = EffectFrameExtent::new(1, 1);
    let closure = crate::prepare_visual_frame_closure(
        PreparedVisualFrameClosureRequest {
            root_sequence: &sequence,
            sequences: &[],
            root_position: FramePosition::new(12, sequence.time_base()),
            root_resolution: sequence.settings.resolution,
            root_color_context: color.clone(),
            child_canvas_policy: PreparedVisualChildCanvasPolicy::Authored,
        },
        |_| Ok(program.clone()),
        |program, position, _, _, _| {
            let owner = TimelineFrameExecutionRequest::new(
                crate::TimelineEvaluationRequest::analysis(position),
                1,
                EffectExecutionContinuity::Discontinuous,
                extent,
                extent.full_frame_roi(),
                cancellation.clone(),
            );
            Ok(PreparedVisualFrameEvaluation::new(
                scratch
                    .prepare_timeline_frame_execution(program, owner)
                    .map_err(|e| e.to_string())?,
                (),
            ))
        },
    )
    .unwrap();
    let node = closure.node(closure.root()).unwrap();
    let owner = node.evaluation().execution_request();
    let [crate::TimelineRenderPlanElement::SolidColor(right), crate::TimelineRenderPlanElement::Adjustment(adjustment)] =
        node.evaluation().plan().elements.as_slice()
    else {
        panic!("only the right Clip and Adjustment are current");
    };
    let scope = Arc::new(program.clip_processor_input_plan(adjustment.placement, owner).unwrap());
    let layers = [
        TimelineCompositeElement::SolidColor(TimelineSolidColorLayer {
            color: right.color,
            opacity: right.opacity,
            blend_mode: right.blend_mode,
            transform: right.transform,
            frame_seed: right.frame_seed,
            effect_graph: right.effect_graph.clone(),
            processor_input_plan: None,
        }),
        TimelineCompositeElement::Adjustment(TimelineAdjustmentLayer {
            opacity: adjustment.opacity,
            blend_policy: adjustment.blend_policy,
            frame_seed: adjustment.frame_seed,
            effect_graph: adjustment.effect_graph.clone(),
            processor_input_plan: Some(scope),
        }),
    ];
    let mut sources = RecursiveSources {
        node,
        cpu: scratch.cpu_visual_execution_lease(),
        named: Vec::new(),
        backdrops: 0,
        failure: None,
        inner: occurrence,
        history: at(8),
        cancellation: cancellation.clone(),
    };
    scratch.bind_effect_execution_generation(1);
    let authority = crate::TimelineFrameExecutionAuthority::new(
        1,
        EffectExecutionContinuity::Discontinuous,
        cancellation,
    );
    let mut inputs = crate::TimelineProcessorInputExecution::with_sources(authority, &mut sources);
    let mut control = EffectProcessorControl::uncancelled();
    let result = composite_timeline_elements_color_frame_with_inputs(
        1,
        1,
        &layers,
        TimelineCompositeOptions::default(),
        TimelineEffectColorRuntime::new(
            color.engine(),
            color.working_color_space(),
            ImageSampling::UNIT_SQUARE,
        ),
        &mut scratch,
        &mut control,
        Some(&mut inputs),
    )
    .unwrap();
    drop(inputs);
    assert_eq!(result.frame.rgba_f32().data, [[0.25, 0.75, 0., 1.]]);
    assert_eq!(facts.calls[0].load(Ordering::SeqCst), 1);
    assert_eq!(
        sources.named,
        [(occurrence, 0, at(8)), (occurrence, 1, at(8))]
    );
    assert!(!control.has_input_scope());
}

#[test]
fn historical_nested_named_providers_keep_original_scope_and_one_shared_prefix() {
    mondrian_core::ensure_mondrian_default_ocio_loaded().unwrap();
    for historical in [false, true] {
        let facts = Arc::new(RecursiveFacts::default());
        let upstream = Arc::new(Facts::default());
        let contract = EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Nondeterministic,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        };
        let base_key = format!("test.recursive.base.{}", AssetId::new());
        register_effect_definition(
            EffectDefinition::new(
                &base_key,
                "Original changing prefix",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(contract)
            .with_custom_float_processor_factory(
                Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                None,
                EffectCachePolicy::Uncacheable,
                Arc::new(Provider {
                    role: ProviderRole::Backdrop,
                    facts: upstream.clone(),
                }),
            ),
        )
        .unwrap();
        let mut sequence = Sequence::new("Original nested named history");
        sequence.settings.resolution = Resolution { width: 1, height: 1 };
        sequence.settings.frame_rate = Rational::new(4, 1);
        sequence.video_tracks.clear();
        let base = Color { r: BASE[0], g: BASE[1], b: BASE[2], a: BASE[3] };
        let mut clip = Clip::new_solid_color(
            AssetId::new(),
            base,
            TimelineTime::ZERO,
            TimelineTime::new(4, 1).unwrap(),
        )
        .unwrap();
        clip.add_effect_node(EffectNode::new(EffectType::External(base_key)));
        let mut track = Track::new_video("Original shared base");
        track.add_clip(clip).unwrap();
        sequence.video_tracks.push(track);
        let colors = [
            [[4., 2., -1., 1.], [0., 0., 3., 1.]],
            [[-1., 3., 2., 1.], [2., -2., 0., 1.]],
        ];
        let time = TimelineTime::new(7, 4).unwrap();
        let mut ids = Vec::new();
        for (index, endpoints) in colors.iter().enumerate() {
            let key = format!("test.recursive.named.{}", AssetId::new());
            register_effect_definition(
                EffectDefinition::new(
                    &key,
                    "Original nested named",
                    Default::default(),
                    EffectColorDomainContract::SCENE_LINEAR,
                )
                .with_execution_contract(contract)
                .with_video_transition_processor_factory(
                    Arc::new(|_, _| Ok(serde_json::json!({}))),
                    Arc::new(RecursiveProvider {
                        index,
                        time: (historical && index == 1).then_some(time),
                        facts: facts.clone(),
                    }),
                    0,
                ),
            )
            .unwrap();
            let mut clips = Vec::new();
            for (slot, rgba) in endpoints.iter().enumerate() {
                let mut clip = Clip::new_solid_color(
                    AssetId::new(),
                    Color { r: rgba[0], g: rgba[1], b: rgba[2], a: rgba[3] },
                    TimelineTime::new(2 * slot as i64, 1).unwrap(),
                    TimelineTime::new(2, 1).unwrap(),
                )
                .unwrap();
                clip.apply_property_mutation(mondrian_core::PropertyMutation::SetStaticValue {
                    path: mondrian_timeline::clip::Transform2D::OPACITY_PATH.into(),
                    value: mondrian_core::PropertyValue::Float(0.25),
                })
                .unwrap();
                clips.push(clip);
            }
            let mut transition = VideoTransition::cross_dissolve(
                clips[0].id,
                clips[1].id,
                TimelineTimeRange::new(
                    TimelineTime::new(3, 2).unwrap(),
                    TimelineTime::new(1, 1).unwrap(),
                )
                .unwrap(),
            );
            transition.transition_type = VideoTransitionType::External { definition_id: key };
            ids.push(EffectProcessorOccurrenceId::VideoTransition(transition.id));
            let mut track = Track::new_video("Original named boundary");
            for clip in clips {
                track.add_clip(clip).unwrap();
            }
            sequence.video_tracks.push(track);
            sequence.video_transitions.push(transition);
        }
        let color = sequence
            .settings
            .root_program_color_context(&ProjectColorEnvironment::default())
            .unwrap();
        let program = Arc::new(crate::PreparedVisualProgram::prepare(&sequence).unwrap());
        let mut scratch = TimelineCompositeScratch::default();
        let cancellation = mondrian_core::ExecutionCancellationToken::new();
        let extent = EffectFrameExtent::new(1, 1);
        let closure = crate::prepare_visual_frame_closure(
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
                    crate::TimelineEvaluationRequest::analysis(position),
                    1,
                    EffectExecutionContinuity::Discontinuous,
                    extent,
                    extent.full_frame_roi(),
                    cancellation.clone(),
                );
                Ok(PreparedVisualFrameEvaluation::new(
                    scratch
                        .prepare_timeline_frame_execution(program, owner)
                        .map_err(|e| e.to_string())?,
                    (),
                ))
            },
        )
        .unwrap();
        let node = closure.node(closure.root()).unwrap();
        let mut sources = RecursiveSources {
            node,
            cpu: scratch.cpu_visual_execution_lease(),
            named: Vec::new(),
            backdrops: 0,
            failure: None,
            inner: ids[0],
            history: time,
            cancellation: cancellation.clone(),
        };
        let layers = node
            .evaluation()
            .plan()
            .elements
            .iter()
            .map(|element| match element {
                crate::TimelineRenderPlanElement::SolidColor(p) => {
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
                crate::TimelineRenderPlanElement::RegisteredTransition(p) => {
                    TimelineCompositeElement::RegisteredTransition(
                        p.composite_layer(p.output_alpha()),
                    )
                }
                _ => panic!("explicit original Solid/registered fixture"),
            })
            .collect::<Vec<_>>();
        scratch.bind_effect_execution_generation(1);
        let authority = crate::TimelineFrameExecutionAuthority::new(
            1,
            EffectExecutionContinuity::Discontinuous,
            cancellation,
        );
        let mut inputs =
            crate::TimelineProcessorInputExecution::with_sources(authority, &mut sources);
        let mut control = EffectProcessorControl::uncancelled();
        let result = composite_timeline_elements_color_frame_with_inputs(
            1,
            1,
            &layers,
            TimelineCompositeOptions::default(),
            TimelineEffectColorRuntime::new(
                color.engine(),
                color.working_color_space(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
            ),
            &mut scratch,
            &mut control,
            Some(&mut inputs),
        )
        .unwrap();
        assert!(!control.resolves_named_processor_inputs());
        assert!(control.input_scope::<TimelineTransitionInputScope>().is_none());
        drop(inputs);
        let base = [
            BASE[0] * if historical { 2. } else { 1. },
            BASE[1],
            BASE[2],
            BASE[3],
        ];
        let over = |foreground: [f32; 4], background: [f32; 4]| {
            std::array::from_fn::<_, 4, _>(|i| foreground[i] * 0.25 + background[i] * 0.75)
        };
        let mix = |a: [f32; 4], b: [f32; 4]| {
            std::array::from_fn::<_, 4, _>(|i| a[i] * 0.25 + b[i] * 0.75)
        };
        let inner = mix(over(colors[0][0], base), over(colors[0][1], base));
        let expected = mix(over(colors[1][0], inner), over(colors[1][1], inner));
        let actual = convert_alpha_sample(
            result.frame.rgba_f32().data[0],
            result.frame.descriptor().alpha,
            ColorFrameAlpha::PremultipliedFloat,
        )
        .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(
            upstream.upstream.load(Ordering::SeqCst),
            if historical { 2 } else { 1 }
        );
        assert_eq!(
            facts.calls[0].load(Ordering::SeqCst),
            if historical { 2 } else { 1 }
        );
        assert_eq!(facts.calls[1].load(Ordering::SeqCst), 1);
        assert_eq!(sources.backdrops, usize::from(historical));
        for (index, id) in ids.iter().enumerate() {
            assert_eq!(
                sources.named.iter().filter(|(owner, _, _)| owner == id).count(),
                if historical && index == 0 { 4 } else { 2 }
            );
        }
        if historical {
            for failure in [RecursiveFailure::Producer, RecursiveFailure::Cancel] {
                for recovering in [false, true] {
                    let first = upstream.upstream.load(Ordering::SeqCst);
                    let inner_calls = facts.calls[0].load(Ordering::SeqCst);
                    let outer_calls = facts.calls[1].load(Ordering::SeqCst);
                    sources.failure = (!recovering).then_some(failure);
                    let token = mondrian_core::ExecutionCancellationToken::new();
                    sources.cancellation = token.clone();
                    let authority = crate::TimelineFrameExecutionAuthority::new(
                        1,
                        EffectExecutionContinuity::Discontinuous,
                        token.clone(),
                    );
                    let mut inputs = crate::TimelineProcessorInputExecution::with_sources(
                        authority,
                        &mut sources,
                    );
                    let mut control = EffectProcessorControl::uncancelled();
                    let result = composite_timeline_elements_color_frame_with_inputs(
                        1,
                        1,
                        &layers,
                        TimelineCompositeOptions::default(),
                        TimelineEffectColorRuntime::new(
                            color.engine(),
                            color.working_color_space(),
                            mondrian_core::ImageSampling::UNIT_SQUARE,
                        ),
                        &mut scratch,
                        &mut control,
                        Some(&mut inputs),
                    );
                    assert!(
                        !control.resolves_named_processor_inputs(),
                        "source service restores after nested error/cancel"
                    );
                    assert!(control.input_scope::<TimelineTransitionInputScope>().is_none());
                    drop(inputs);
                    assert_eq!(
                        facts.calls[0].load(Ordering::SeqCst) - inner_calls,
                        2,
                        "no inner DSP replay"
                    );
                    assert_eq!(
                        facts.calls[1].load(Ordering::SeqCst) - outer_calls,
                        1,
                        "no outer DSP replay"
                    );
                    assert_eq!(
                        upstream.upstream.load(Ordering::SeqCst) - first,
                        2,
                        "one current and one historical prefix"
                    );
                    if recovering {
                        let result = result.unwrap();
                        let base = [BASE[0] * (first + 2) as f32, BASE[1], BASE[2], BASE[3]];
                        let inner = mix(over(colors[0][0], base), over(colors[0][1], base));
                        let expected = mix(over(colors[1][0], inner), over(colors[1][1], inner));
                        let actual = convert_alpha_sample(
                            result.frame.rgba_f32().data[0],
                            result.frame.descriptor().alpha,
                            ColorFrameAlpha::PremultipliedFloat,
                        )
                        .unwrap();
                        assert_eq!(
                            actual, expected,
                            "same original bank recovers with a fresh dispatched authority"
                        );
                    } else {
                        let error = result.unwrap_err();
                        if failure == RecursiveFailure::Cancel {
                            assert!(token.is_canceled());
                        } else {
                            assert!(
                                error.to_string().contains("owned nested producer failure"),
                                "{error}"
                            );
                        }
                    }
                }
            }
        }
    }
}
