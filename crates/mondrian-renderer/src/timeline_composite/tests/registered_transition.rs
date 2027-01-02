use super::*;
use mondrian_core::timeline_data::RenderPlanSource;
use mondrian_core::types::BlendMode as CoreBlendMode;
use mondrian_core::{SampleAspectRatio, TimelineTime, VideoTransitionId};
use mondrian_effects::*;
use std::{
    cell::Cell,
    num::NonZeroU16,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

const SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;
const BASE: [f32; 4] = [2.0, -0.5, 1.0, 1.0];

#[path = "registered_transition_recursive.rs"]
mod recursive;

#[derive(Debug, Default)]
struct Facts {
    upstream: AtomicUsize,
    endpoint_calls: AtomicUsize,
    prepares: AtomicUsize,
    dsp: AtomicUsize,
    drops: AtomicUsize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProviderRole {
    Transition,
    Backdrop,
    ClipGain,
    ClipSourceGain,
}

#[derive(Debug, Clone)]
struct Provider {
    role: ProviderRole,
    facts: Arc<Facts>,
}

impl EffectFloatProcessorFactory for Provider {
    fn occurrence_kind(&self) -> EffectProcessorOccurrenceKind {
        if self.role == ProviderRole::Transition {
            EffectProcessorOccurrenceKind::VideoTransition
        } else {
            EffectProcessorOccurrenceKind::Effect
        }
    }
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        if self.role == ProviderRole::Transition {
            EffectFloatProcessorInputRole::NamedImages(NonZeroU16::new(2).unwrap())
        } else {
            EffectFloatProcessorInputRole::SingleImage
        }
    }
    fn requires_input_service(&self) -> bool {
        matches!(
            self.role,
            ProviderRole::Transition | ProviderRole::ClipSourceGain
        )
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        if self.role == ProviderRole::Transition {
            EffectAlphaContract::NATIVE_FLOAT
        } else {
            EffectAlphaContract::IDENTITY
        }
    }
    fn feedback_budget_bytes(&self) -> usize {
        std::mem::size_of::<EffectProcessorFeedbackSnapshot>()
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(128 + self.feedback_budget_bytes(), 128)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        control.check()?;
        if self.role == ProviderRole::Transition {
            self.facts.prepares.fetch_add(1, Ordering::SeqCst);
        }
        Ok(Box::new(self.clone()))
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        if self.role == ProviderRole::Transition {
            self.facts.drops.fetch_add(1, Ordering::SeqCst);
        }
    }
}

fn input_failure(error: EffectTemporalExecutionError) -> EffectProcessorInvocationError {
    EffectProcessorInvocationError::InputFailed(Box::new(match error {
        EffectTemporalExecutionError::CustomProcessor(error) => error,
        EffectTemporalExecutionError::Canceled => EffectExecutionError::CustomProcessorStopped {
            reason: EffectProcessorStopReason::Canceled,
        },
        error => EffectExecutionError::InputUnavailable { reason: error.to_string() },
    }))
}

impl EffectFloatProcessorInstance for Provider {
    fn process(
        &mut self,
        output: &mut EffectFloatFrame,
        params: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        if matches!(
            self.role,
            ProviderRole::ClipGain | ProviderRole::ClipSourceGain
        ) {
            if self.role == ProviderRole::ClipSourceGain {
                assert!(
                    control.resolves_processor_input(),
                    "the original source loan was restored before endpoint DSP"
                );
                let plan = control.input_scope::<crate::PreparedTimelineClipInputPlan>().unwrap();
                let request = EffectProcessorInputRequest {
                    time: plan.placement().clip_time,
                    frame_extent: output.extent(),
                    region: EffectProcessorInputRegion::FullFrame,
                    format: scene_linear_float_format(ColorFrameAlpha::StraightCoverage),
                    sampling: output.sampling(),
                    deadline: Instant::now() + Duration::from_secs(30),
                };
                let (source, _) = resources
                    .resolve_input_f32(request, 0, control)
                    .map_err(input_failure)?
                    .into_image()
                    .expect("fixture produces a real input image");
                output.pixels_mut().copy_from_slice(source.pixels());
            }
            self.facts.endpoint_calls.fetch_add(1, Ordering::SeqCst);
            for pixel in output.pixels_mut() {
                for channel in &mut pixel[..3] {
                    *channel *= 2.0;
                }
            }
            return Ok(None);
        }
        if self.role != ProviderRole::Transition {
            // Deliberately varies on repeated evaluation: two independently
            // rendered backdrops would differ even at the same author time.
            let invocation = self.facts.upstream.fetch_add(1, Ordering::SeqCst) + 1;
            output
                .pixels_mut()
                .fill([BASE[0] * invocation as f32, BASE[1], BASE[2], BASE[3]]);
            return Ok(None);
        }
        let scope = control
            .input_scope::<TimelineTransitionInputScope>()
            .expect("ordered compositor scope");
        let query = EffectProcessorInputRequest {
            time: if let Some(time) = params.get("input_time") {
                serde_json::from_value(time.clone()).unwrap()
            } else if params["historical"].as_bool().unwrap_or(false) {
                scope.sequence_time().checked_sub(TimelineTime::new(1, 48).unwrap()).unwrap()
            } else {
                scope.sequence_time()
            },
            frame_extent: output.extent(),
            region: EffectProcessorInputRegion::FullFrame,
            format: output.format(),
            sampling: output.sampling(),
            deadline: Instant::now() + Duration::from_secs(30),
        };
        let (left, _) = resources
            .resolve_named_input_f32(0, query, 0, control)
            .map_err(input_failure)?
            .into_image()
            .expect("fixture produces a real input image");
        let (right, _) = resources
            .resolve_named_input_f32(1, query, left.retained_bytes(), control)
            .map_err(input_failure)?
            .into_image()
            .expect("fixture produces a real input image");
        let progress = params["progress"].as_f64().unwrap() as f32;
        for ((out, left), right) in
            output.pixels_mut().iter_mut().zip(left.pixels()).zip(right.pixels())
        {
            for c in 0..3 {
                out[c] = left[c] * (1.0 - progress) + right[c] * progress;
            }
            out[3] = 0.5; // Complete replacement must preserve this coverage.
        }
        self.facts.dsp.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    }
}

fn fixture() -> (
    Arc<Facts>,
    PreparedVideoTransitionEvaluator,
    Arc<CompiledEffectGraph>,
    Arc<crate::PreparedVisualProgram>,
) {
    fixture_with_endpoint_source(false)
}

fn fixture_with_endpoint_source(
    source_required: bool,
) -> (
    Arc<Facts>,
    PreparedVideoTransitionEvaluator,
    Arc<CompiledEffectGraph>,
    Arc<crate::PreparedVisualProgram>,
) {
    let facts = Arc::new(Facts::default());
    let key = format!(
        "test.renderer.ordered-transition.{}",
        VideoTransitionId::new()
    );
    let contract = EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_F32,
        determinism: EffectDeterminism::Nondeterministic,
        roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
        ..EffectExecutionContract::IDENTITY
    };
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Ordered transition",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(contract)
        .with_video_transition_processor_factory(
            Arc::new(|_, context| {
                Ok(serde_json::json!({
                    "progress": context.progress.normalized_f64().unwrap(),
                }))
            }),
            Arc::new(Provider {
                role: ProviderRole::Transition,
                facts: facts.clone(),
            }),
            std::mem::size_of::<Provider>() + std::mem::size_of::<Facts>(),
        ),
    )
    .unwrap();
    let geometry = EffectProjectGeometry::new(2, 1, SampleAspectRatio::SQUARE).unwrap();
    let author = Arc::new(instantiate_video_transition_definition(&key, Some(geometry)).unwrap());
    let transition_id = VideoTransitionId::new();
    let endpoint_key = format!("{key}.clip-gain");
    register_effect_definition(
        EffectDefinition::new(
            &endpoint_key,
            "Endpoint gain",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(contract)
        .with_custom_float_processor_factory(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            EffectCachePolicy::Uncacheable,
            Arc::new(Provider {
                role: if source_required {
                    ProviderRole::ClipSourceGain
                } else {
                    ProviderRole::ClipGain
                },
                facts: facts.clone(),
            }),
        ),
    )
    .unwrap();
    let upstream_key = format!("{key}.backdrop");
    register_effect_definition(
        EffectDefinition::new(
            &upstream_key,
            "Changing backdrop",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(contract)
        .with_custom_float_processor_factory(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            EffectCachePolicy::Uncacheable,
            Arc::new(Provider { role: ProviderRole::Backdrop, facts: facts.clone() }),
        ),
    )
    .unwrap();
    let (program, backdrop_id) = input_scene(
        transition_id,
        (*author).clone(),
        &endpoint_key,
        &upstream_key,
    );
    let evaluator = program.video_transition_evaluator(transition_id).unwrap().clone();
    let graph = program
        .evaluate_clip_effects(backdrop_id, TimelineTime::new(3, 16).unwrap())
        .unwrap();
    (facts, evaluator, graph, program)
}

fn input_scene(
    id: VideoTransitionId,
    author: mondrian_core::timeline_data::FlatVideoTransitionDefinitionSnapshot,
    endpoint_key: &str,
    backdrop_key: &str,
) -> (Arc<crate::PreparedVisualProgram>, mondrian_core::ClipId) {
    use mondrian_core::automation::{PropertyHost, PropertyMutation, PropertyValue};
    use mondrian_timeline::clip::Transform2D;
    use mondrian_timeline::{Clip, Sequence, Track, VideoTransition, VideoTransitionType};
    let mut sequence = Sequence::new("canonical Transition source work");
    sequence.settings.frame_rate = mondrian_core::Rational::new(16, 1);
    sequence.settings.resolution = mondrian_core::Resolution { width: 2, height: 1 };
    sequence.settings.color.working_color_space = SPACE;
    sequence.video_tracks.clear();
    let mut lower = Track::new_video("shared lower stack");
    lower.is_visible = true;
    lower.is_muted = false;
    lower.blend_mode = CoreBlendMode::Normal;
    lower.opacity.set_static_value(PropertyValue::Float(1.0)).unwrap();
    let mut backdrop = Clip::new_solid_color(
        mondrian_core::AssetId::new(),
        Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 },
        TimelineTime::ZERO,
        TimelineTime::new(1, 2).unwrap(),
    )
    .unwrap();
    backdrop
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: Transform2D::OPACITY_PATH.into(),
            value: PropertyValue::Float(1.0),
        })
        .unwrap();
    backdrop.add_effect_node(
        instantiate_effect_node(EffectType::External(backdrop_key.into())).unwrap(),
    );
    let backdrop_id = backdrop.id;
    lower.add_clip(backdrop).unwrap();
    sequence.video_tracks.push(lower);
    let mut track = Track::new_video("endpoints");
    track.is_visible = true;
    track.is_muted = false;
    track.blend_mode = CoreBlendMode::Normal;
    track.opacity.set_static_value(PropertyValue::Float(1.0)).unwrap();
    let mut left = Clip::new_solid_color(
        mondrian_core::AssetId::new(),
        Color { r: 2.0, g: 0.0, b: 0.0, a: 1.0 },
        TimelineTime::ZERO,
        TimelineTime::new(1, 4).unwrap(),
    )
    .unwrap();
    let mut right = Clip::new_solid_color(
        mondrian_core::AssetId::new(),
        Color { r: 0.0, g: 0.0, b: 2.0, a: 1.0 },
        TimelineTime::new(1, 4).unwrap(),
        TimelineTime::new(1, 4).unwrap(),
    )
    .unwrap();
    for (clip, opacity) in [(&mut left, 0.5), (&mut right, 0.25)] {
        clip.apply_property_mutation(PropertyMutation::SetStaticValue {
            path: Transform2D::OPACITY_PATH.into(),
            value: PropertyValue::Float(opacity),
        })
        .unwrap();
        clip.blend_mode = Some(CoreBlendMode::Normal);
        clip.add_effect_node(
            instantiate_effect_node(EffectType::External(endpoint_key.into())).unwrap(),
        );
    }
    let mut transition = VideoTransition::cross_dissolve(
        left.id,
        right.id,
        mondrian_core::TimelineTimeRange::new(
            TimelineTime::new(1, 8).unwrap(),
            TimelineTime::new(1, 4).unwrap(),
        )
        .unwrap(),
    );
    transition.id = id;
    let mondrian_core::timeline_data::FlatVideoTransitionDefinition::External { definition_id } =
        author.definition
    else {
        panic!("registered author")
    };
    transition.transition_type = VideoTransitionType::External { definition_id };
    transition.properties = author.properties;
    transition.params = author.params;
    let third = Clip::new_solid_color(
        mondrian_core::AssetId::new(),
        Color::WHITE,
        TimelineTime::new(1, 2).unwrap(),
        TimelineTime::new(1, 4).unwrap(),
    )
    .unwrap();
    let later = VideoTransition::cross_dissolve(
        right.id,
        third.id,
        mondrian_core::TimelineTimeRange::new(
            TimelineTime::new(3, 8).unwrap(),
            TimelineTime::new(1, 4).unwrap(),
        )
        .unwrap(),
    );
    track.add_clip(left).unwrap();
    track.add_clip(right).unwrap();
    track.add_clip(third).unwrap();
    sequence.video_tracks.push(track);
    sequence.video_transitions.push(transition);
    sequence.video_transitions.push(later);
    (
        Arc::new(crate::PreparedVisualProgram::prepare(&sequence).unwrap()),
        backdrop_id,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourceFault {
    None,
    WrongSide,
    DuplicateEndpoint,
    WrongInvocation,
    WrongWorkingSpace,
}

// Deliberately replay otherwise valid work under another Control scope. This
// checks the production lifetime guard, without creating a second Session/bank.
struct WrongScopeWork(PreparedTimelineCompositeInput);
impl EffectProcessorInputWork for WrongScopeWork {
    fn image(&self) -> EffectProcessorInputImage {
        self.0.image()
    }
    fn retained_source_bytes(&self) -> usize {
        self.0.retained_source_bytes()
    }
    fn execute(
        self: Box<Self>,
        resources: &mut EffectProcessorResources<'_>,
        held: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        let extra =
            held.checked_add(std::mem::size_of::<PreparedTimelineCompositeInput>()).unwrap();
        resources.acquire_transient(extra).map_err(|error| {
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: error.required_bytes,
                budget_bytes: error.available_bytes,
            }
        })?;
        control.with_input_scope(Arc::new(0u8), |control| {
            Box::new(self.0).execute(resources, extra, control)
        })
    }
}

struct Service<'a> {
    program: Arc<crate::PreparedVisualProgram>,
    fault: SourceFault,
    expected: &'a EffectProcessorNamedInputBinding,
    history: bool,
    cpu: TimelineCpuVisualExecutionLease,
    pointers: Vec<usize>,
    fail: bool,
    cancel: &'a Cell<bool>,
    cancel_at_right: bool,
}
impl EffectProcessorInputService for Service<'_> {
    fn prepare_shared_input(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        source: EffectProcessorSharedInput,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert_eq!(source, EffectProcessorSharedInput::Common);
        self.prepare_backdrop(binding, request, admit, control)
    }
    fn prepare_input(
        &mut self,
        _: &CompiledEffectStageBinding,
        _: EffectProcessorInputRequest,
        _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        panic!("a Transition must never impersonate a Clip input")
    }
    fn prepare_named_input(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        self.prepare_endpoint(binding, slot, request, None, admit, control)
    }
}

impl Service<'_> {
    fn prepare_backdrop(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        let scope = control.input_scope::<TimelineTransitionInputScope>().unwrap();
        assert!(
            self.history
                && binding.shares_origin(self.expected)
                && binding.shares_origin(scope.binding())
        );
        assert!(
            !control.resolves_named_processor_inputs(),
            "source loan cannot run DSP"
        );
        admit(
            std::mem::size_of::<crate::TimelineRenderPlanElement>()
                + std::mem::size_of::<TimelineCompositeInputSource>()
                + std::mem::size_of::<PreparedTimelineCompositeInput>(),
        )?;
        let grid = self.program.schedule().source_time_base();
        let lower = crate::evaluate_prepared_registered_transition_backdrop_uncached(
            &self.program,
            binding,
            request.time,
            grid,
        )
        .unwrap();
        assert_eq!(lower.len(), 1, "explicit fixture has one real lower Track");
        let sources = lower
            .iter()
            .map(|element| {
                let crate::TimelineRenderPlanElement::SolidColor(plan) = element else {
                    panic!("fixture lower Track is a generated image")
                };
                TimelineCompositeInputSource::SolidColor {
                    placement: plan.placement,
                    processor_input_plan: None,
                }
            })
            .collect();
        let image = EffectProcessorInputImage {
            support: mondrian_effects::EffectProcessorInputSupport::Raster,
            time: request.time,
            extent: request.frame_extent,
            sampling: request.sampling,
            format: request.format,
            roi: request.frame_extent.full_frame_roi(),
            origin: [0, 0],
        };
        let work = PreparedTimelineCompositeInput::prepare(
            image,
            crate::prepared_visual_program::visual_frame_seed(request.time, grid),
            lower,
            sources,
            mondrian_core::Resolution {
                width: image.extent.width(),
                height: image.extent.height(),
            },
            SPACE,
            self.cpu.clone(),
        )?;
        PreparedEffectProcessorInput::from_work(work, admit)
    }
    #[allow(clippy::too_many_arguments)]
    fn prepare_endpoint(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        authority: Option<&crate::TimelineFrameExecutionAuthority>,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        let scope = control.input_scope::<TimelineTransitionInputScope>().unwrap();
        assert!(binding.shares_origin(self.expected) && binding.shares_origin(scope.binding()));
        assert_eq!(request.time != scope.sequence_time(), self.history);
        assert!(
            scope
                .backdrop(
                    binding,
                    request.time.checked_add(TimelineTime::new(1, 16).unwrap()).unwrap()
                )
                .is_err(),
            "current pixels cannot stand in for a historical stack"
        );
        let backdrop = scope.backdrop(binding, scope.sequence_time())?;
        assert_eq!(backdrop.pixels(), &[BASE; 2]);
        self.pointers.push(backdrop.pixels().as_ptr() as usize);
        if slot == 1 && self.cancel_at_right {
            self.cancel.set(true);
            return Err(EffectTemporalExecutionError::Canceled);
        }
        if slot == 1 && self.fail {
            return Err(EffectExecutionError::InputUnavailable {
                reason: "endpoint source failure".into(),
            }
            .into());
        }
        let image = EffectProcessorInputImage {
            support: mondrian_effects::EffectProcessorInputSupport::Raster,
            time: request.time,
            extent: request.frame_extent,
            sampling: request.sampling,
            // Opaque lower stack plus these coverage endpoints produce actual
            // coverage inputs, independently of the provider's Float output.
            format: scene_linear_float_format(ColorFrameAlpha::StraightCoverage),
            roi: request.region.pixel_roi(request.frame_extent, [0, 0])?,
            origin: [0, 0],
        };
        let placement = self
            .program
            .transition_input_placement_at(binding, slot, request.time)
            .map_err(|error| EffectExecutionError::InputUnavailable {
                reason: error.to_string(),
            })?;
        if slot == 1 {
            let zero = self
                .program
                .schedule()
                .clip_to_sequence_time(placement, TimelineTime::ZERO)
                .unwrap();
            assert_eq!(
                placement.clip_time < TimelineTime::ZERO,
                request.time < zero,
                "right endpoint retains its own exact signed author clock"
            );
        }
        let crate::TimelineTransitionInputPlan::SolidColor(plan) =
            crate::evaluate_prepared_transition_endpoint_uncached(
                &self.program,
                placement,
                request.time,
                self.program.schedule().source_time_base(),
            )
            .unwrap()
        else {
            panic!("canonical solid endpoint")
        };
        assert_eq!(plan.placement, placement);
        let frame_seed = plan.frame_seed;
        let processor_input_plan = if plan.effect_graph.requires_processor_input_service() {
            let authority = authority.ok_or_else(|| EffectExecutionError::InputUnavailable {
                reason: "endpoint Source requires the original job authority".into(),
            })?;
            // An off-grid render seed is a hash, not the dispatched frame index.
            let grid = self.program.schedule().source_time_base();
            let position = scope
                .sequence_time()
                .to_frame_position(
                    mondrian_core::Rational::new(grid.den, grid.num),
                    mondrian_core::FrameRounding::Floor,
                )
                .unwrap();
            assert_eq!(
                TimelineTime::from_frame_position(position).unwrap(),
                scope.sequence_time()
            );
            let evaluation = crate::TimelineEvaluationRequest::analysis(position);
            let owner = crate::TimelineFrameExecutionRequest::new(
                evaluation,
                authority.generation(),
                authority.continuity(),
                image.extent,
                image.roi,
                authority.cancellation().clone(),
            );
            admit(
                std::mem::size_of::<crate::PreparedTimelineClipInputPlan>()
                    + 2 * std::mem::size_of::<usize>(),
            )?;
            if self.history {
                assert!(
                    self.program.clip_processor_input_plan(placement, &owner).is_err(),
                    "legacy current-frame admission keeps its instant check"
                );
                assert!(
                    self.program
                        .clip_processor_input_plan_at(placement, &owner, scope.sequence_time(),)
                        .is_err(),
                    "value time must agree with the original Clip map"
                );
            }
            let input = self
                .program
                .clip_processor_input_plan_at(placement, &owner, request.time)
                .map_err(|e| EffectExecutionError::InputUnavailable { reason: e.to_string() })?;
            assert_eq!(input.sequence_time(), request.time);
            assert_eq!(
                input.bind(authority).evaluation(),
                owner.evaluation(),
                "historical time preserves original job authority"
            );
            Some(Arc::new(input))
        } else {
            None
        };
        let count = if self.fault == SourceFault::DuplicateEndpoint {
            2
        } else {
            1
        };
        admit(
            count
                * (std::mem::size_of::<crate::TimelineRenderPlanElement>()
                    + std::mem::size_of::<TimelineCompositeInputSource>())
                + std::mem::size_of::<PreparedTimelineCompositeInput>(),
        )?;
        let work = PreparedTimelineCompositeInput::prepare(
            image,
            frame_seed,
            (0..count)
                .map(|_| crate::TimelineRenderPlanElement::SolidColor(plan.clone()))
                .collect(),
            (0..count)
                .map(|_| TimelineCompositeInputSource::SolidColor {
                    placement,
                    processor_input_plan: processor_input_plan.clone(),
                })
                .collect(),
            mondrian_core::Resolution {
                width: image.extent.width(),
                height: image.extent.height(),
            },
            if self.fault == SourceFault::WrongWorkingSpace {
                WorkingColorSpace::LinearRec2020
            } else {
                SPACE
            },
            self.cpu.clone(),
        )?;
        let slot = if self.fault == SourceFault::WrongSide {
            1 - slot
        } else {
            slot
        };
        let work = work.with_transition_backdrop(binding, slot, scope)?;
        if self.fault == SourceFault::WrongInvocation {
            PreparedEffectProcessorInput::from_work(WrongScopeWork(work), admit)
        } else {
            PreparedEffectProcessorInput::from_work(work, admit)
        }
    }
}

fn elements<'a>(
    evaluator: &'a PreparedVideoTransitionEvaluator,
    params: &'a serde_json::Value,
    graph: Arc<CompiledEffectGraph>,
) -> Vec<TimelineCompositeElement<'a>> {
    let mut base = identity_solid(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 });
    base.effect_graph = graph;
    let mut upper = identity_solid(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 });
    upper.opacity = 0.5;
    vec![
        TimelineCompositeElement::SolidColor(base),
        TimelineCompositeElement::RegisteredTransition(TimelineRegisteredTransitionLayer {
            source_context: None,
            evaluator,
            params,
            sequence_time: TimelineTime::new(3, 16).unwrap(),
            frame_seed: 17,
            output_alpha: ColorFrameAlpha::StraightFloat,
        }),
        TimelineCompositeElement::SolidColor(upper),
    ]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClipSourceFailure {
    None,
    Error,
    Panic,
    Cancel,
}

struct SharedSources<'a> {
    service: Service<'a>,
    clip_calls: usize,
    named_slots: Vec<u16>,
    shared_calls: usize,
    failure: ClipSourceFailure,
    cancellation: mondrian_core::ExecutionCancellationToken,
}

impl crate::TimelineProcessorSources for SharedSources<'_> {
    fn prepare_transition_backdrop(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        request: EffectProcessorInputRequest,
        _: &crate::TimelineFrameExecutionAuthority,
        space: WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert_eq!(space, SPACE);
        self.shared_calls += 1;
        match self.failure {
            ClipSourceFailure::None => {}
            ClipSourceFailure::Error => {
                return Err(EffectExecutionError::InputUnavailable {
                    reason: "historical backdrop source failed".into(),
                }
                .into())
            }
            ClipSourceFailure::Panic => panic!("historical backdrop source panicked"),
            ClipSourceFailure::Cancel => {
                self.cancellation.cancel();
                return Err(EffectTemporalExecutionError::Canceled);
            }
        }
        self.service.prepare_backdrop(binding, request, admit, control)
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
        assert!(
            !control.resolves_processor_input(),
            "source preparation owns the mutable loan"
        );
        assert!(!control.resolves_named_processor_inputs());
        self.clip_calls += 1;
        match self.failure {
            ClipSourceFailure::None => {}
            ClipSourceFailure::Error => {
                return Err(EffectExecutionError::InputUnavailable {
                    reason: "original Clip producer failed".into(),
                }
                .into())
            }
            ClipSourceFailure::Panic => panic!("original Clip source callback panicked"),
            ClipSourceFailure::Cancel => self.cancellation.cancel(),
        }
        plan.prepare_available_sources(batch, current, space, admit, control)
    }

    fn prepare_transition_input(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        authority: &crate::TimelineFrameExecutionAuthority,
        space: WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert_eq!(space, SPACE);
        assert!(
            !control.resolves_named_processor_inputs(),
            "DSP cannot reenter the source owner during preparation"
        );
        self.named_slots.push(slot);
        self.service
            .prepare_endpoint(binding, slot, request, Some(authority), admit, control)
    }
}

fn assert_registered_output(frame: &CpuColorFrame) {
    // Independent associated-light result for the explicit calibration scene.
    let expected = [2.625 * 0.25, 0.5 - 0.28125 * 0.25, 0.8125 * 0.25, 0.75];
    for pixel in &frame.rgba_f32().data {
        let pixel = convert_alpha_sample(
            *pixel,
            frame.rgba_f32().alpha,
            ColorFrameAlpha::PremultipliedFloat,
        )
        .unwrap();
        for c in 0..4 {
            assert!((pixel[c] - expected[c]).abs() < 1e-6, "{pixel:?}");
        }
    }
}

fn assert_historical_output(frame: &CpuColorFrame) {
    let expected = [3.75 * 0.25, 0.5 - 0.28125 * 0.25, 0.8125 * 0.25, 0.75];
    for pixel in &frame.rgba_f32().data {
        let pixel = convert_alpha_sample(
            *pixel,
            frame.rgba_f32().alpha,
            ColorFrameAlpha::PremultipliedFloat,
        )
        .unwrap();
        for c in 0..4 {
            assert!((pixel[c] - expected[c]).abs() < 1e-6, "{pixel:?}");
        }
    }
}

#[test]
fn historical_transition_inputs_share_the_original_lower_stack_once_per_call() {
    run_historical_transition_inputs(None);
}

#[test]
fn historical_inputs_keep_original_occurrence_while_another_transition_is_active() {
    run_historical_transition_inputs(Some(TimelineTime::new(2, 5).unwrap()));
}

fn run_historical_transition_inputs(requested_time: Option<TimelineTime>) {
    for source_required in [false, true] {
        let (facts, evaluator, graph, program) = fixture_with_endpoint_source(source_required);
        let mut params = serde_json::json!({"progress": 0.25, "historical": true});
        if let Some(time) = requested_time {
            use mondrian_core::timeline_data::FlatVisualItem;
            assert!(program.schedule().flat_visual_items_at(time).unwrap().iter().any(
                |item| matches!(item, FlatVisualItem::Transition(other)
                    if mondrian_effects::EffectProcessorOccurrenceId::VideoTransition(other.transition_id)
                        != evaluator.binding().author_occurrence_id().unwrap())
            ), "the ordinary query really selects another Transition");
            params["input_time"] = serde_json::to_value(time).unwrap();
        }
        let elements = elements(&evaluator, &params, graph);
        let mut scratch = TimelineCompositeScratch::default();
        let cancel = Cell::new(false);
        let cancellation = mondrian_core::ExecutionCancellationToken::new();
        let generation = 1;
        scratch.bind_effect_execution_generation(generation);
        let authority = crate::TimelineFrameExecutionAuthority::new(
            generation,
            EffectExecutionContinuity::Discontinuous,
            cancellation.clone(),
        );
        let mut sources = SharedSources {
            service: Service {
                program,
                fault: SourceFault::None,
                expected: evaluator.binding().named_inputs().unwrap(),
                history: true,
                cpu: scratch.cpu_visual_execution_lease(),
                pointers: Vec::new(),
                fail: false,
                cancel: &cancel,
                cancel_at_right: false,
            },
            clip_calls: 0,
            named_slots: Vec::new(),
            shared_calls: 0,
            failure: ClipSourceFailure::None,
            cancellation,
        };
        for attempt in 1..=2 {
            facts.upstream.store(0, Ordering::SeqCst);
            let mut inputs = crate::TimelineProcessorInputExecution::with_sources(
                authority.clone(),
                &mut sources,
            );
            let frame = composite_timeline_elements_color_frame_with_inputs(
                2,
                1,
                &elements,
                TimelineCompositeOptions::default(),
                test_color_runtime(SPACE),
                &mut scratch,
                &mut EffectProcessorControl::uncancelled(),
                Some(&mut inputs),
            )
            .unwrap();
            // The first evaluation makes current BASE. The real historical
            // lower Track evaluates once more, so its red is twice BASE.red.
            // Clip gain/opacity and the upper green layer give this independent
            // associated-light reference, including the provider's 1/2 alpha.
            let expected = [3.75 * 0.25, 0.5 - 0.28125 * 0.25, 0.8125 * 0.25, 0.75];
            for pixel in &frame.frame.rgba_f32().data {
                let pixel = convert_alpha_sample(
                    *pixel,
                    frame.frame.rgba_f32().alpha,
                    ColorFrameAlpha::PremultipliedFloat,
                )
                .unwrap();
                for c in 0..4 {
                    assert!((pixel[c] - expected[c]).abs() < 1e-6, "{pixel:?}");
                }
            }
            assert_eq!(
                facts.upstream.load(Ordering::SeqCst),
                2,
                "current and historical stacks each execute once; no Session cache reuse"
            );
            assert_eq!(facts.endpoint_calls.load(Ordering::SeqCst), 2 * attempt);
            assert_eq!(facts.dsp.load(Ordering::SeqCst), attempt);
            assert_eq!(
                sources.shared_calls, attempt,
                "freeze historical sources only on a miss"
            );
            assert_eq!(
                sources.clip_calls,
                if source_required { 2 * attempt } else { 0 }
            );
        }
        assert_eq!(
            facts.prepares.load(Ordering::SeqCst),
            1,
            "both frames retain the original native-like processor owner"
        );
    }
}

#[test]
fn dispatched_transition_reenters_the_same_clip_producer_after_its_source_loan_returns() {
    let (facts, evaluator, graph, program) = fixture_with_endpoint_source(true);
    let params = serde_json::json!({"progress": 0.25});
    let elements = elements(&evaluator, &params, graph);
    let mut scratch = TimelineCompositeScratch::default();
    let cancel = Cell::new(false);
    let cancellation = mondrian_core::ExecutionCancellationToken::new();
    let generation = 1;
    scratch.bind_effect_execution_generation(generation);
    let authority = crate::TimelineFrameExecutionAuthority::new(
        generation,
        EffectExecutionContinuity::Discontinuous,
        cancellation.clone(),
    );
    let mut sources = SharedSources {
        service: Service {
            program,
            fault: SourceFault::None,
            expected: evaluator.binding().named_inputs().unwrap(),
            history: false,
            cpu: scratch.cpu_visual_execution_lease(),
            pointers: Vec::new(),
            fail: false,
            cancel: &cancel,
            cancel_at_right: false,
        },
        clip_calls: 0,
        named_slots: Vec::new(),
        shared_calls: 0,
        failure: ClipSourceFailure::None,
        cancellation,
    };
    let outer = Arc::new("original job scope");
    let mut control = EffectProcessorControl::uncancelled();
    let frame = {
        let mut inputs =
            crate::TimelineProcessorInputExecution::with_sources(authority, &mut sources);
        control
            .with_input_scope(outer.clone(), |control| {
                let result = composite_timeline_elements_color_frame_with_inputs(
                    2,
                    1,
                    &elements,
                    TimelineCompositeOptions::default(),
                    test_color_runtime(SPACE),
                    &mut scratch,
                    control,
                    Some(&mut inputs),
                );
                assert!(Arc::ptr_eq(&control.input_scope::<&str>().unwrap(), &outer));
                assert!(!control.resolves_named_processor_inputs());
                result
            })
            .unwrap()
    };
    assert_registered_output(&frame.frame);
    assert_eq!(sources.named_slots, [0, 1]);
    assert_eq!(sources.clip_calls, 2);
    assert_eq!(sources.service.pointers[0], sources.service.pointers[1]);
    assert_eq!(facts.upstream.load(Ordering::SeqCst), 1);
    assert_eq!(facts.endpoint_calls.load(Ordering::SeqCst), 2);
    assert_eq!(facts.dsp.load(Ordering::SeqCst), 1);
}

#[test]
fn dispatched_transition_clip_source_error_panic_and_cancel_restore_the_producer_and_recover() {
    for history in [false, true] {
        for failure in [
            ClipSourceFailure::Error,
            ClipSourceFailure::Panic,
            ClipSourceFailure::Cancel,
        ] {
            let (facts, evaluator, graph, program) = fixture_with_endpoint_source(true);
            let params = serde_json::json!({"progress": 0.25, "historical": history});
            let elements = elements(&evaluator, &params, graph);
            let mut scratch = TimelineCompositeScratch::default();
            let cancel = Cell::new(false);
            let cancellation = mondrian_core::ExecutionCancellationToken::new();
            let mut sources = SharedSources {
                service: Service {
                    program,
                    fault: SourceFault::None,
                    expected: evaluator.binding().named_inputs().unwrap(),
                    history,
                    cpu: scratch.cpu_visual_execution_lease(),
                    pointers: Vec::new(),
                    fail: false,
                    cancel: &cancel,
                    cancel_at_right: false,
                },
                clip_calls: 0,
                named_slots: Vec::new(),
                shared_calls: 0,
                failure,
                cancellation: cancellation.clone(),
            };
            for (generation, should_pass) in [(1, false), (2, true)] {
                scratch.bind_effect_execution_generation(generation);
                let authority = crate::TimelineFrameExecutionAuthority::new(
                    generation,
                    EffectExecutionContinuity::Discontinuous,
                    sources.cancellation.clone(),
                );
                let mut inputs =
                    crate::TimelineProcessorInputExecution::with_sources(authority, &mut sources);
                let mut control = EffectProcessorControl::uncancelled();
                let result = control.with_input_scope(Arc::new(42u8), |control| {
                    let result = composite_timeline_elements_color_frame_with_inputs(
                        2,
                        1,
                        &elements,
                        TimelineCompositeOptions::default(),
                        test_color_runtime(SPACE),
                        &mut scratch,
                        control,
                        Some(&mut inputs),
                    );
                    assert_eq!(*control.input_scope::<u8>().unwrap(), 42);
                    assert!(!control.resolves_named_processor_inputs());
                    result
                });
                assert_eq!(result.is_ok(), should_pass);
                if should_pass {
                    let frame = result.unwrap().frame;
                    if history {
                        assert_historical_output(&frame);
                    } else {
                        assert_registered_output(&frame);
                    }
                    assert_eq!(facts.dsp.load(Ordering::SeqCst), 1);
                } else {
                    assert_eq!(facts.dsp.load(Ordering::SeqCst), 0);
                    assert!(
                        evaluator.check_runtime_availability().is_ok(),
                        "source failures must not quarantine the waiting definition"
                    );
                }
                drop(inputs);
                sources.failure = ClipSourceFailure::None;
                // Cancellation is monotonic: a new actual attempt owns a new token.
                sources.cancellation = mondrian_core::ExecutionCancellationToken::new();
                facts.upstream.store(0, Ordering::SeqCst);
            }
        }
    }
}

#[test]
fn dispatched_transition_rejects_foreign_origin_and_expired_job_before_source_callbacks() {
    for expired in [false, true] {
        let (facts, evaluator, graph, program) = fixture_with_endpoint_source(true);
        let (_, foreign, _, _) = fixture();
        let params = serde_json::json!({"progress": 0.25});
        let elements = elements(&evaluator, &params, graph);
        let mut scratch = TimelineCompositeScratch::default();
        let cancel = Cell::new(false);
        let cancellation = mondrian_core::ExecutionCancellationToken::new();
        if expired {
            cancellation.cancel();
        }
        let authority = crate::TimelineFrameExecutionAuthority::new(
            1,
            EffectExecutionContinuity::Discontinuous,
            cancellation.clone(),
        );
        let mut sources = SharedSources {
            service: Service {
                program,
                fault: SourceFault::None,
                expected: evaluator.binding().named_inputs().unwrap(),
                history: false,
                cpu: scratch.cpu_visual_execution_lease(),
                pointers: Vec::new(),
                fail: false,
                cancel: &cancel,
                cancel_at_right: false,
            },
            clip_calls: 0,
            named_slots: Vec::new(),
            shared_calls: 0,
            failure: ClipSourceFailure::None,
            cancellation,
        };
        let mut inputs =
            crate::TimelineProcessorInputExecution::with_sources(authority, &mut sources);
        let mut control = EffectProcessorControl::uncancelled();
        // Install a different original compiler origin, then execute the real
        // occurrence. Identical roles/counts must not authorize source access.
        let result = inputs.with_transition_inputs(
            foreign.binding().named_inputs().unwrap(),
            TimelineTime::new(3, 16).unwrap(),
            SPACE,
            &mut control,
            |control| {
                composite_timeline_elements_color_frame_with_inputs(
                    2,
                    1,
                    &elements,
                    TimelineCompositeOptions::default(),
                    test_color_runtime(SPACE),
                    &mut scratch,
                    control,
                    None,
                )
            },
        );
        assert!(result.is_err() || result.unwrap().is_err());
        assert!(!control.resolves_named_processor_inputs());
        drop(inputs);
        assert_eq!(sources.clip_calls, 0);
        assert!(sources.named_slots.is_empty());
        assert_eq!(facts.dsp.load(Ordering::SeqCst), 0);
        if expired {
            assert_eq!(facts.prepares.load(Ordering::SeqCst), 0);
        }
    }
}

#[test]
fn complete_input_charges_clip_scope_allocations_by_ownership_not_semantic_equality() {
    use mondrian_core::timeline_data::{FlatVisualItem, RenderPlanSource};
    let (_, _, _, program) = fixture();
    let time = TimelineTime::new(3, 16).unwrap();
    let transition = program
        .schedule()
        .flat_visual_items_at(time)
        .unwrap()
        .into_iter()
        .find_map(|item| {
            if let FlatVisualItem::Transition(t) = item {
                Some(t)
            } else {
                None
            }
        })
        .unwrap();
    let placement = program
        .schedule()
        .transition_input_placement_at(transition.transition_id, 0, time)
        .unwrap();
    let crate::TimelineTransitionInputPlan::SolidColor(plan) =
        crate::evaluate_prepared_transition_endpoint_uncached(
            &program,
            placement,
            time,
            program.schedule().source_time_base(),
        )
        .unwrap()
    else {
        panic!("canonical solid")
    };
    let extent = EffectFrameExtent::new(2, 1);
    let image = EffectProcessorInputImage {
        support: mondrian_effects::EffectProcessorInputSupport::Raster,
        time,
        extent,
        sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
        format: scene_linear_float_format(ColorFrameAlpha::StraightFloat),
        roi: extent.full_frame_roi(),
        origin: [0, 0],
    };
    let request = crate::TimelineFrameExecutionRequest::new(
        crate::TimelineEvaluationRequest::analysis(mondrian_core::FramePosition::new(
            plan.frame_seed,
            program.schedule().source_time_base(),
        )),
        1,
        EffectExecutionContinuity::Discontinuous,
        extent,
        image.roi,
        mondrian_core::ExecutionCancellationToken::new(),
    );
    let scope = Arc::new(program.clip_processor_input_plan(placement, &request).unwrap());
    let separate = Arc::new((*scope).clone());
    assert!(scope.matches_semantics(&separate));
    let scratch = TimelineCompositeScratch::default();
    let retained = |scopes: [Option<Arc<crate::PreparedTimelineClipInputPlan>>; 2]| {
        PreparedTimelineCompositeInput::prepare(
            image,
            plan.frame_seed,
            vec![crate::TimelineRenderPlanElement::SolidColor(plan.clone()); scopes.len()],
            scopes
                .into_iter()
                .map(
                    |processor_input_plan| TimelineCompositeInputSource::SolidColor {
                        placement,
                        processor_input_plan,
                    },
                )
                .collect(),
            mondrian_core::Resolution { width: extent.width(), height: extent.height() },
            SPACE,
            scratch.cpu_visual_execution_lease(),
        )
        .unwrap()
        .retained_source_bytes()
    };
    let base = retained([None, None]);
    let aliased = retained([Some(scope.clone()), Some(scope.clone())]);
    let distinct = retained([Some(scope), Some(separate)]);
    let allocation = std::mem::size_of::<crate::PreparedTimelineClipInputPlan>()
        + 2 * std::mem::size_of::<usize>();
    assert_eq!(
        aliased - base,
        allocation,
        "two loans retain one physical scope allocation"
    );
    assert_eq!(
        distinct - base,
        2 * allocation,
        "equal semantics do not merge separate allocations"
    );
}

#[test]
fn ordered_registered_transition_shares_one_backdrop_replaces_stack_and_preserves_upper_layers() {
    let (facts, evaluator, graph, program) = fixture();
    let render = crate::evaluate_prepared_visual_program(
        &program,
        crate::TimelineEvaluationRequest::analysis(mondrian_core::FramePosition::new(
            3,
            program.evaluation_time_base(),
        )),
    )
    .unwrap();
    let crate::TimelineRenderPlanElement::RegisteredTransition(plan) = &render.elements[1] else {
        panic!("ordinary compiler must preserve the registered operation")
    };
    let layer = plan.composite_layer(ColorFrameAlpha::StraightFloat);
    let mut elements = elements(&evaluator, layer.params, graph);
    elements[1] = TimelineCompositeElement::RegisteredTransition(layer);
    assert_eq!(facts.prepares.load(Ordering::SeqCst), 0);
    assert_eq!(facts.endpoint_calls.load(Ordering::SeqCst), 0);
    assert_eq!(facts.dsp.load(Ordering::SeqCst), 0);
    let mut scratch = TimelineCompositeScratch::default();
    let cancel = Cell::new(false);
    let mut service = Service {
        program: program.clone(),
        fault: SourceFault::None,
        expected: evaluator.binding().named_inputs().unwrap(),
        history: false,
        cpu: scratch.cpu_visual_execution_lease(),
        pointers: Vec::new(),
        fail: false,
        cancel: &cancel,
        cancel_at_right: false,
    };
    let outer = Arc::new("outer scope");
    let mut control = EffectProcessorControl::uncancelled();
    let frame = control
        .with_input_scope(outer.clone(), |control| {
            let result = control.with_borrowed_input_service(&mut service, |control| {
                composite_timeline_elements_color_frame_with_inputs(
                    2,
                    1,
                    &elements,
                    TimelineCompositeOptions::default(),
                    test_color_runtime(SPACE),
                    &mut scratch,
                    control,
                    None,
                )
            });
            assert!(Arc::ptr_eq(&control.input_scope::<&str>().unwrap(), &outer));
            assert!(!control.resolves_named_processor_inputs());
            result
        })
        .unwrap();
    // Independent associated-light reference: provider replaces the stack at
    // 1/2 coverage, then opaque green overlays it at 1/2 opacity. Compare the
    // signal in one explicit representation, respecting actual output metadata.
    let expected = [2.625 * 0.25, 0.5 - 0.28125 * 0.25, 0.8125 * 0.25, 0.75];
    for pixel in &frame.frame.rgba_f32().data {
        let pixel = convert_alpha_sample(
            *pixel,
            frame.frame.rgba_f32().alpha,
            ColorFrameAlpha::PremultipliedFloat,
        )
        .unwrap();
        for c in 0..4 {
            assert!((pixel[c] - expected[c]).abs() < 1e-6, "{pixel:?}");
        }
    }
    assert_eq!(facts.upstream.load(Ordering::SeqCst), 1);
    assert_eq!(facts.prepares.load(Ordering::SeqCst), 1);
    assert_eq!(facts.dsp.load(Ordering::SeqCst), 1);
    assert_eq!(
        facts.endpoint_calls.load(Ordering::SeqCst),
        2,
        "each canonical Clip FX runs on the original borrowed bank"
    );
    assert_eq!(service.pointers.len(), 2);
    assert_eq!(service.pointers[0], service.pointers[1]);
    assert_eq!(frame.diagnostics.effect_gpu_blockers, 2); // backdrop + named provider
    assert!(!frame.diagnostics.uses_legacy_rgba8());
    assert_eq!(
        EffectProcessorFeedbackRequirements::for_processor(evaluator.binding()).occurrences(),
        1
    );
}

#[test]
fn ordered_registered_transition_source_failure_or_cancel_restores_scope_and_recovers() {
    for history in [false, true] {
        for canceled in [false, true] {
            let (facts, evaluator, graph, program) = fixture();
            let params = serde_json::json!({"progress": 0.25, "historical": history});
            let elements = elements(&evaluator, &params, graph);
            let mut scratch = TimelineCompositeScratch::default();
            let cancel = Cell::new(false);
            let mut service = Service {
                program: program.clone(),
                fault: SourceFault::None,
                expected: evaluator.binding().named_inputs().unwrap(),
                history,
                cpu: scratch.cpu_visual_execution_lease(),
                pointers: Vec::new(),
                fail: !canceled,
                cancel: &cancel,
                cancel_at_right: canceled,
            };
            let mut check = || cancel.get().then_some(EffectProcessorStopReason::Canceled);
            let mut control = EffectProcessorControl::new(&mut check);
            let result = control.with_input_scope(Arc::new(42u8), |control| {
                let result = control.with_borrowed_input_service(&mut service, |control| {
                    composite_timeline_elements_color_frame_with_inputs(
                        2,
                        1,
                        &elements,
                        TimelineCompositeOptions::default(),
                        test_color_runtime(SPACE),
                        &mut scratch,
                        control,
                        None,
                    )
                });
                assert_eq!(*control.input_scope::<u8>().unwrap(), 42);
                assert!(!control.resolves_named_processor_inputs());
                result
            });
            assert!(result.is_err());
            if canceled {
                assert_eq!(
                    control.stop_reason(),
                    Some(EffectProcessorStopReason::Canceled)
                );
            }
            assert_eq!(facts.dsp.load(Ordering::SeqCst), 0);
            assert_eq!(facts.drops.load(Ordering::SeqCst), 1);
            cancel.set(false);
            service.fail = false;
            service.cancel_at_right = false;
            facts.upstream.store(0, Ordering::SeqCst);
            let mut control = EffectProcessorControl::uncancelled();
            control
                .with_borrowed_input_service(&mut service, |control| {
                    composite_timeline_elements_color_frame_with_inputs(
                        2,
                        1,
                        &elements,
                        TimelineCompositeOptions::default(),
                        test_color_runtime(SPACE),
                        &mut scratch,
                        control,
                        None,
                    )
                })
                .unwrap();
            assert_eq!(facts.prepares.load(Ordering::SeqCst), 2);
            assert_eq!(facts.dsp.load(Ordering::SeqCst), 1);
        }
    }
}

#[test]
fn ordered_registered_transition_rejects_byte_precision_and_tight_grants_before_dsp() {
    let (facts, evaluator, graph, _program) = fixture();
    let params = serde_json::json!({"progress": 0.25});
    let elements = elements(&evaluator, &params, graph);
    assert!(matches!(
        estimate_timeline_cpu_working_set(
            2,
            1,
            &elements,
            TimelineCpuCompositePrecision::NormalizedU8
        ),
        Err(TimelineCpuWorkingSetError::RegisteredTransitionPrecision { .. })
    ));
    assert!(matches!(
        admit_composite_element_effect_graphs(
            &elements,
            TimelineCpuCompositePrecision::NormalizedU8,
            None,
            false,
        ),
        Err(
            EffectExecutionAdmissionError::NamedProcessorModeNotAdmitted {
                occurrence_id: EffectProcessorOccurrenceId::VideoTransition(_),
                ..
            }
        )
    ));
    let estimate =
        estimate_timeline_cpu_working_set(2, 1, &elements, TimelineCpuCompositePrecision::Float32)
            .unwrap();
    assert!(
        estimate.active_bytes
            >= 2 * 2 * 16 + TimelineTransitionInputScope::allocation_bytes() as u64
    );
    let mut scratch = TimelineCompositeScratch::default();
    scratch.reconfigure_cpu_working_set(TimelineCpuWorkingSetGrant {
        max_active_bytes: estimate.active_bytes - 1,
        max_retained_scratch_bytes: u64::MAX,
    });
    let result = composite_timeline_elements_color_frame_with_inputs(
        2,
        1,
        &elements,
        TimelineCompositeOptions::default(),
        test_color_runtime(SPACE),
        &mut scratch,
        &mut EffectProcessorControl::uncancelled(),
        None,
    );
    assert!(matches!(
        result,
        Err(TimelineCompositeError::CpuWorkingSet(
            TimelineCpuWorkingSetError::ActiveGrantExceeded { .. }
        ))
    ));
    assert_eq!(facts.upstream.load(Ordering::SeqCst), 0);
    assert_eq!(facts.prepares.load(Ordering::SeqCst), 0);
}

#[test]
fn explicit_initial_canvas_preserves_emission_and_alpha_association() {
    let extent = EffectFrameExtent::new(2, 1);
    use mondrian_core::{ImageSampling, SampleAspectRatio};
    for sampling in [
        ImageSampling::UNIT_SQUARE,
        ImageSampling::from_uniform_f32(SampleAspectRatio::SQUARE, 0.5).unwrap(),
    ] {
        let format = scene_linear_float_format(ColorFrameAlpha::PremultipliedFloat);
        let pixels = vec![[1.5, -0.25, 2.0, 0.0], [0.25, 0.5, 1.0, 0.5]];
        let base = EffectFloatFrame::from_pixels(extent, format, sampling, pixels.clone()).unwrap();
        let mut scratch = TimelineCompositeScratch::default();
        let cpu = scratch.cpu_visual_execution_lease();
        let frame = composite_float_elements(
            FloatCanvas::Over(base.view()),
            &[],
            SPACE,
            &mut FloatCompositeBuffers::default(),
            &cpu,
            &mut FloatGraphExecution::Resident {
                effects: &mut scratch.effect_execution,
                color: &mut scratch.color_execution,
                runtime: test_color_runtime(SPACE),
                max_active_bytes: base.retained_bytes(),
            },
            &mut TimelineCompositeExecutionDiagnostics::default(),
            &mut EffectProcessorControl::uncancelled(),
            None,
            None,
        )
        .unwrap();
        assert_eq!(frame.sampling, sampling);
        assert_eq!(frame.alpha, format.alpha());
        assert_eq!(frame.data, pixels);
        assert_eq!(
            base.pixels(),
            frame.data,
            "the immutable shared backdrop is unchanged"
        );
    }
}

#[test]
fn canonical_endpoint_input_refuses_wrong_side_and_duplicate_stack_before_dsp() {
    for fault in [
        SourceFault::WrongSide,
        SourceFault::DuplicateEndpoint,
        SourceFault::WrongInvocation,
        SourceFault::WrongWorkingSpace,
    ] {
        let (facts, evaluator, graph, program) = fixture();
        let params = serde_json::json!({"progress":0.25});
        let layers = elements(&evaluator, &params, graph);
        let mut scratch = TimelineCompositeScratch::default();
        let cancel = Cell::new(false);
        let mut service = Service {
            program,
            fault,
            expected: evaluator.binding().named_inputs().unwrap(),
            history: false,
            cpu: scratch.cpu_visual_execution_lease(),
            pointers: Vec::new(),
            fail: false,
            cancel: &cancel,
            cancel_at_right: false,
        };
        let mut control = EffectProcessorControl::uncancelled();
        let result = control.with_borrowed_input_service(&mut service, |control| {
            composite_timeline_elements_color_frame_with_inputs(
                2,
                1,
                &layers,
                TimelineCompositeOptions::default(),
                test_color_runtime(SPACE),
                &mut scratch,
                control,
                None,
            )
        });
        let Err(TimelineCompositeError::FloatEffect {
            reason:
                EffectFloatExecutionError::CustomProcessor(EffectExecutionError::InputUnavailable {
                    reason,
                }),
        }) = result
        else {
            panic!("canonical input binding must refuse before pixel publication: {result:?}")
        };
        assert!(
            reason.contains("endpoint")
                || reason.contains("input canvas")
                || reason.contains("outlived")
                || reason.contains("color space"),
            "{reason}"
        );
        assert_eq!(facts.dsp.load(Ordering::SeqCst), 0);
        assert_eq!(facts.endpoint_calls.load(Ordering::SeqCst), 0);
        assert_eq!(facts.drops.load(Ordering::SeqCst), 1);
        assert_eq!(service.pointers.len(), 1);
        assert!(!control.resolves_named_processor_inputs());
        assert!(control.input_scope::<TimelineTransitionInputScope>().is_none());
    }
}

#[test]
fn ordinary_registered_input_work_retains_plan_backing_without_eager_endpoint_sources() {
    let (facts, _, _, program) = fixture();
    let render = crate::evaluate_prepared_visual_program(
        &program,
        crate::TimelineEvaluationRequest::analysis(mondrian_core::FramePosition::new(
            3,
            program.evaluation_time_base(),
        )),
    )
    .unwrap();
    let crate::TimelineRenderPlanElement::SolidColor(lower) = &render.elements[0] else {
        panic!("real lower Track")
    };
    let crate::TimelineRenderPlanElement::RegisteredTransition(transition) = &render.elements[1]
    else {
        panic!("real named operation")
    };
    let required = transition.retained_bytes_estimate();
    let sources = vec![TimelineCompositeInputSource::SolidColor {
        placement: lower.placement,
        processor_input_plan: None,
    }];
    let extent = EffectFrameExtent::new(2, 1);
    let scratch = TimelineCompositeScratch::default();
    let work = PreparedTimelineCompositeInput::prepare(
        EffectProcessorInputImage {
            support: mondrian_effects::EffectProcessorInputSupport::Raster,
            time: TimelineTime::new(3, 16).unwrap(),
            extent,
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            format: scene_linear_float_format(ColorFrameAlpha::StraightFloat),
            roi: extent.full_frame_roi(),
            origin: [0, 0],
        },
        render.position.frame,
        render.elements,
        sources,
        mondrian_core::Resolution { width: 2, height: 1 },
        SPACE,
        scratch.cpu_visual_execution_lease(),
    )
    .unwrap();
    assert!(
        work.retained_source_bytes() >= required,
        "immutable provider and dynamic parameter backing belong to the original work grant"
    );
    assert_eq!(facts.prepares.load(Ordering::SeqCst), 0);
    assert_eq!(facts.endpoint_calls.load(Ordering::SeqCst), 0);
    assert_eq!(facts.dsp.load(Ordering::SeqCst), 0);
}
