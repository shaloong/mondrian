use super::*;
use crate::*;
use mondrian_core::{
    ColorFrameAlpha, ExecutionCancellationToken, ImageSampling, TimelineTime, VideoTransitionId,
};
use std::{
    cell::Cell,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

#[path = "image_input_preparation_tests.rs"]
mod image_preparation_tests;

#[path = "processor_deferred_input_tests.rs"]
mod deferred_input_tests;

fn role() -> EffectFloatProcessorInputRole {
    EffectFloatProcessorInputRole::NamedImages(NonZeroU16::new(2).unwrap())
}

fn format(alpha: ColorFrameAlpha) -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        alpha,
    )
}

fn staging() -> EffectFloatFrame {
    EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(1, 1),
        format(ColorFrameAlpha::StraightFloat),
        ImageSampling::UNIT_SQUARE,
        vec![[0.; 4]],
    )
    .unwrap()
}

fn request(slot: u16) -> EffectProcessorInputRequest {
    EffectProcessorInputRequest {
        time: if slot == 0 {
            TimelineTime::new(-3, 16).unwrap()
        } else {
            TimelineTime::new(7, 11).unwrap()
        },
        frame_extent: EffectFrameExtent::new(1, 1), // Entering raster must not clamp a selected input.
        region: if slot == 0 {
            EffectProcessorInputRegion::PixelBounds { min: [-3, 2], max: [-1, 4] }
        } else {
            EffectProcessorInputRegion::FullFrame
        },
        format: format(ColorFrameAlpha::StraightFloat),
        sampling: ImageSampling::UNIT_SQUARE,
        deadline: Instant::now() + Duration::from_secs(30),
    }
}

#[derive(Default, Debug)]
struct Counts {
    prepares: AtomicUsize,
    dsp: AtomicUsize,
    drops: AtomicUsize,
    input_executions: AtomicUsize,
}

#[derive(Debug, Clone)]
struct Factory {
    counts: Arc<Counts>,
    declared_role: EffectFloatProcessorInputRole,
    contract: EffectAlphaContract,
    family: EffectProcessorOccurrenceKind,
    nested: Option<CustomEffectProcessorBinding>,
    scale: EffectImageScaleRequirement,
    recursive_target: Option<EffectProcessorOccurrenceId>,
}

impl EffectFloatProcessorFactory for Factory {
    fn occurrence_kind(&self) -> EffectProcessorOccurrenceKind {
        self.family
    }
    fn requires_input_service(&self) -> bool {
        true
    }
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        self.declared_role
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        self.contract
    }
    fn image_scale_requirement(&self) -> EffectImageScaleRequirement {
        self.scale
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        request: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        assert_eq!(request.alpha_formats, self.contract.source_outputs());
        EffectFloatProcessorStorage::new(64, 32)
    }
    fn prepare(
        &self,
        request: EffectFloatProcessorPreparation,
        _: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        assert_eq!(request.occurrence_id.kind(), self.family);
        assert_eq!(request.input_role, self.declared_role);
        self.counts.prepares.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Instance {
            counts: self.counts.clone(),
            nested: self.nested.clone(),
            recursive_target: self.recursive_target,
        }))
    }
}

#[derive(Debug)]
struct Instance {
    counts: Arc<Counts>,
    nested: Option<CustomEffectProcessorBinding>,
    recursive_target: Option<EffectProcessorOccurrenceId>,
}
impl Drop for Instance {
    fn drop(&mut self) {
        self.counts.drops.fetch_add(1, Ordering::SeqCst);
    }
}

fn input_failure(error: EffectTemporalExecutionError) -> EffectProcessorInvocationError {
    let error = match error {
        EffectTemporalExecutionError::CustomProcessor(error) => error,
        EffectTemporalExecutionError::Canceled => EffectExecutionError::CustomProcessorStopped {
            reason: EffectProcessorStopReason::Canceled,
        },
        error => EffectExecutionError::InputUnavailable { reason: error.to_string() },
    };
    EffectProcessorInvocationError::InputFailed(Box::new(error))
}

impl EffectFloatProcessorInstance for Instance {
    fn process(
        &mut self,
        output: &mut EffectFloatFrame,
        parameters: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> std::result::Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        assert!(control.resolves_named_processor_inputs());
        assert!(!control.resolves_processor_input());
        if let Some(target) = self.recursive_target {
            let recursive = CustomEffectProcessorBinding::bind_named_float_factory(
                Arc::new(Factory {
                    counts: self.counts.clone(),
                    declared_role: role(),
                    contract: EffectAlphaContract::NATIVE_FLOAT,
                    family: EffectProcessorOccurrenceKind::VideoTransition,
                    nested: None,
                    scale: EffectImageScaleRequirement::Any,
                    recursive_target: None,
                }),
                target,
                EffectProcessorInputClock::Sequence,
                None,
            )
            .unwrap();
            resources
                .acquire_transient(std::mem::size_of::<[f32; 4]>())
                .map_err(
                    |refusal| EffectProcessorInvocationError::PreflightBudgetRefused {
                        refusal,
                        feedback: None,
                    },
                )?;
            resources
                .execute_named_processor_f32_owned(
                    staging(),
                    &recursive,
                    "owned.recursive",
                    &serde_json::json!({}),
                    17,
                    std::mem::size_of::<[f32; 4]>(),
                    control,
                )
                .map_err(|error| {
                    EffectProcessorInvocationError::InputFailed(Box::new(
                        EffectExecutionError::FloatInput { error: Box::new(error) },
                    ))
                })?;
            panic!("recursive occurrence must refuse before another prepare");
        }
        if let Some(nested) = &self.nested {
            resources
                .acquire_transient(std::mem::size_of::<[f32; 4]>())
                .map_err(
                    |refusal| EffectProcessorInvocationError::PreflightBudgetRefused {
                        refusal,
                        feedback: None,
                    },
                )?;
            let inner = resources
                .execute_named_processor_f32_owned(
                    staging(),
                    nested,
                    "owned.inner-transition",
                    &serde_json::json!({}),
                    17,
                    std::mem::size_of::<[f32; 4]>(),
                    control,
                )
                .map_err(|error| {
                    EffectProcessorInvocationError::InputFailed(Box::new(
                        EffectExecutionError::FloatInput { error: Box::new(error) },
                    ))
                })?;
            let (outer, _) = resources
                .resolve_named_input_f32(0, request(0), inner.retained_bytes(), control)
                .map_err(input_failure)?
                .into_image()
                .expect("fixture produces a real input image");
            output.pixels_mut()[0] = [inner.pixels()[0][0] + outer.pixels()[0][0], -0.5, 2., 1.];
            self.counts.dsp.fetch_add(1, Ordering::SeqCst);
            return Ok(None);
        }
        if parameters["absent"].as_bool().unwrap_or(false) {
            assert!(resources.resolve_input_f32(request(0), 0, control).is_err());
            assert!(resources.resolve_named_input_f32(2, request(0), 0, control).is_err());
            let missing = resources
                .resolve_named_input_f32(0, request(0), 0, control)
                .map_err(input_failure)?;
            let ResolvedEffectProcessorInput::Absent { representation } = missing else {
                panic!("proven absence cannot produce an image")
            };
            assert_eq!(
                representation,
                parameters["known_absence"]
                    .as_bool()
                    .unwrap_or(false)
                    .then(absent_representation),
                "original absent-port facts are independent of staging and other slots"
            );
            assert!(control.resolves_named_processor_inputs());
            let (image, _) = resources
                .resolve_named_input_f32(1, request(1), 0, control)
                .map_err(input_failure)?
                .into_image()
                .expect("the other named input remains available");
            output.pixels_mut()[0] = image.pixels()[0];
            self.counts.dsp.fetch_add(1, Ordering::SeqCst);
            return Ok(None);
        }
        // A named provider cannot fall back to whichever Clip service is installed.
        assert!(resources.resolve_input_f32(request(0), 0, control).is_err());
        assert!(resources.resolve_named_input_f32(2, request(0), 0, control).is_err());
        let (left, origin) = resources
            .resolve_named_input_f32(0, request(0), 0, control)
            .map_err(input_failure)?
            .into_image()
            .expect("fixture produces a real input image");
        assert_eq!(origin, [-4, 2]);
        assert_eq!(left.frame_extent(), EffectFrameExtent::new(3, 2));
        assert_eq!(left.roi(), EffectPixelRoi::new(1, 0, 2, 2));
        assert_eq!(left.time(), TimelineTime::new(-3, 16).unwrap());
        assert_eq!(left.format(), format(ColorFrameAlpha::StraightCoverage));
        let (right, origin) = resources
            .resolve_named_input_f32(1, request(1), left.retained_bytes(), control)
            .map_err(input_failure)?
            .into_image()
            .expect("fixture produces a real input image");
        assert_eq!(origin, [5, -2]);
        assert_eq!(right.frame_extent(), EffectFrameExtent::new(2, 3));
        assert_eq!(right.time(), TimelineTime::new(7, 11).unwrap());
        assert_eq!(right.format(), format(ColorFrameAlpha::StraightFloat));
        self.counts.dsp.fetch_add(1, Ordering::SeqCst);
        output.pixels_mut()[0] = [left.pixels()[0][0] + right.pixels()[0][0], -0.5, 2., 1.];
        Ok(None)
    }
}

struct Pixels {
    image: EffectProcessorInputImage,
    pixels: Vec<[f32; 4]>,
    counts: Arc<Counts>,
}
impl EffectProcessorInputWork for Pixels {
    fn image(&self) -> EffectProcessorInputImage {
        self.image
    }
    fn retained_source_bytes(&self) -> usize {
        self.pixels.capacity() * std::mem::size_of::<[f32; 4]>()
    }
    fn execute(
        self: Box<Self>,
        _: &mut EffectProcessorResources<'_>,
        _: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        self.counts.input_executions.fetch_add(1, Ordering::SeqCst);
        EffectFrameTileF32::new_with_format(
            self.image.time,
            self.image.extent,
            self.image.sampling,
            self.image.roi,
            17,
            self.image.format,
            self.pixels,
        )
        .map_err(Into::into)
    }
}

struct Service<'a> {
    expected: &'a EffectProcessorNamedInputBinding,
    calls: &'a Cell<usize>,
    fail: &'a Cell<bool>,
    cancel: &'a Cell<bool>,
    stopped: &'a Cell<bool>,
    second: Option<&'a EffectProcessorNamedInputBinding>,
    counts: &'a Arc<Counts>,
    domain: Option<EffectColorDomain>,
    absent: bool,
    absence_representation: Option<(EffectValueFormat, ImageSampling)>,
}

impl EffectProcessorInputService for Service<'_> {
    fn prepare_input(
        &mut self,
        _: &CompiledEffectStageBinding,
        _: EffectProcessorInputRequest,
        _: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        panic!("named inputs must not enter Clip prefix preparation")
    }
    fn prepare_named_input(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
        _: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        if !binding.shares_origin(self.expected)
            && !self.second.is_some_and(|second| binding.shares_origin(second))
        {
            return Err(EffectExecutionError::InputUnavailable {
                reason: "foreign compiler layout".into(),
            }
            .into());
        }
        assert_eq!(binding.clock(), self.expected.clock());
        self.calls.set(self.calls.get() + 1);
        if slot == 1 && self.fail.get() {
            return Err(EffectExecutionError::InputUnavailable {
                reason: "selected source failed".into(),
            }
            .into());
        }
        if slot == 1 && self.cancel.get() {
            self.stopped.set(true);
            return Err(EffectTemporalExecutionError::Canceled);
        }
        if slot == 0 && self.absent {
            return Ok(PreparedEffectProcessorInput::Absent {
                time: request.time,
                representation: self.absence_representation,
            });
        }
        let (extent, origin, roi, alpha, mut pixel) = if slot == 0 {
            (
                EffectFrameExtent::new(3, 2),
                [-4, 2],
                EffectPixelRoi::new(1, 0, 2, 2),
                ColorFrameAlpha::StraightCoverage,
                [1.25, 0., 0., 1.],
            )
        } else {
            assert_eq!(slot, 1);
            (
                EffectFrameExtent::new(2, 3),
                [5, -2],
                EffectPixelRoi::new(0, 0, 2, 3),
                ColorFrameAlpha::StraightFloat,
                [2., 0., 0., 1.],
            )
        };
        if !binding.shares_origin(self.expected) {
            pixel[0] *= 10.;
        }
        let count = (roi.width() * roi.height()) as usize;
        admit(count * std::mem::size_of::<[f32; 4]>() + std::mem::size_of::<Pixels>())?;
        PreparedEffectProcessorInput::from_work(
            Pixels {
                image: EffectProcessorInputImage {
                    support: crate::EffectProcessorInputSupport::Raster,
                    time: request.time,
                    extent,
                    sampling: ImageSampling::UNIT_SQUARE,
                    format: if slot == 1 {
                        EffectValueFormat::new(
                            EffectWorkingPrecision::Float32,
                            self.domain.unwrap_or(EffectColorDomain::SceneLinearRgb),
                            alpha,
                        )
                    } else {
                        format(alpha)
                    },
                    roi,
                    origin,
                },
                pixels: vec![pixel; count],
                counts: self.counts.clone(),
            },
            admit,
        )
    }
}

fn binding(counts: &Arc<Counts>) -> CustomEffectProcessorBinding {
    binding_for(
        counts,
        VideoTransitionId::new().into(),
        EffectProcessorInputClock::Sequence,
    )
}

fn binding_for(
    counts: &Arc<Counts>,
    occurrence: EffectProcessorOccurrenceId,
    clock: EffectProcessorInputClock,
) -> CustomEffectProcessorBinding {
    CustomEffectProcessorBinding::bind_named_float_factory(
        Arc::new(Factory {
            counts: counts.clone(),
            declared_role: role(),
            contract: EffectAlphaContract::NATIVE_FLOAT,
            family: occurrence.kind(),
            nested: None,
            scale: EffectImageScaleRequirement::Any,
            recursive_target: None,
        }),
        occurrence,
        clock,
        None,
    )
    .unwrap()
}

#[test]
fn compiled_named_image_source_uses_original_bank_without_an_eager_input() {
    let counts = Arc::new(Counts::default());
    let binding = binding_for(
        &counts,
        mondrian_core::EffectId::new().into(),
        EffectProcessorInputClock::Clip,
    );
    let mut builder = EffectGraphBuilderState::new();
    // A producer replaces this entering branch. Its values must remain lazy,
    // rather than supplying a dummy image or executing unrelated upstream DSP.
    builder.append_unary(EffectRenderOp::Custom {
        key: "unused.entering.image".into(),
        params: serde_json::json!({}),
        cache_key: None,
        cache_policy: EffectCachePolicy::Uncacheable,
        processor: Some(CustomEffectProcessorBinding::new_f32(Arc::new(
            |_, _, _| panic!("named source eagerly evaluated its entering branch"),
        ))),
    });
    builder.append_custom_source(EffectRenderOp::Custom {
        key: "owned.graph.named".into(),
        params: serde_json::json!({}),
        cache_key: None,
        cache_policy: EffectCachePolicy::Uncacheable,
        processor: Some(binding.clone()),
    });
    let graph = compile_reference_render_graph(builder.finish())
        .expect("compiler-bound named producer belongs to the ordinary graph");
    assert!(!graph.requires_source_image());
    assert!(graph.requires_processor_input_service());
    let calls = Cell::new(0);
    let fail = Cell::new(false);
    let cancel = Cell::new(false);
    let stopped = Cell::new(false);
    let mut service = Service {
        expected: binding.named_inputs().unwrap(),
        calls: &calls,
        fail: &fail,
        cancel: &cancel,
        stopped: &stopped,
        second: None,
        counts: &counts,
        domain: None,
        absent: false,
        absence_representation: None,
    };
    let mut session = EffectExecutionSession::default();
    let missing_service = session.generate_compiled_rgba_f32(
        staging().extent(),
        format(ColorFrameAlpha::StraightFloat),
        ImageSampling::UNIT_SQUARE,
        &graph,
        0,
        &mut EffectProcessorControl::uncancelled(),
    );
    assert!(matches!(
        missing_service,
        Err(EffectFloatExecutionError::CustomProcessor(
            EffectExecutionError::InputUnavailable { .. }
        ))
    ));
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 0);
    let frames = [3, 8, 3];
    for frame in frames {
        let mut control = EffectProcessorControl::uncancelled();
        let output = control
            .with_borrowed_input_service(&mut service, |control| {
                session.generate_compiled_rgba_f32(
                    staging().extent(),
                    format(ColorFrameAlpha::StraightFloat),
                    ImageSampling::UNIT_SQUARE,
                    &graph,
                    frame,
                    control,
                )
            })
            .unwrap();
        assert_eq!(output.pixels(), &[[3.25, -0.5, 2., 1.]]);
        assert!(!control.resolves_named_processor_inputs());
    }
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 1);
    let input_calls = frames.len() * binding.named_inputs().unwrap().slot_count().get() as usize;
    assert_eq!(counts.dsp.load(Ordering::SeqCst), frames.len());
    assert_eq!(counts.input_executions.load(Ordering::SeqCst), input_calls);
    assert_eq!(calls.get(), input_calls);
    assert_eq!(session.diagnostics().cache_entries, 0);
    drop(session);
    assert_eq!(counts.drops.load(Ordering::SeqCst), 1);
}

#[test]
fn named_transition_owner_is_not_reinterpreted_as_a_clip_graph_source() {
    let counts = Arc::new(Counts::default());
    let mut graph = EffectGraphBuilderState::new();
    graph.append_custom_source(EffectRenderOp::Custom {
        key: "wrong.transition.graph".into(),
        params: serde_json::json!({}),
        cache_key: None,
        cache_policy: EffectCachePolicy::Uncacheable,
        processor: Some(binding(&counts)),
    });
    assert!(compile_reference_render_graph(graph.finish()).is_none());
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 0);
}

#[test]
fn named_graph_source_cannot_relabel_a_foreign_occurrence_proof() {
    let counts = Arc::new(Counts::default());
    let original = binding_for(
        &counts,
        mondrian_core::EffectId::new().into(),
        EffectProcessorInputClock::Clip,
    );
    let relabeled = original.with_runtime_owner(
        "foreign.owner",
        mondrian_core::EffectId::new(),
        1,
        None,
        None,
    );
    let mut graph = EffectGraphBuilderState::new();
    graph.append_custom_source(EffectRenderOp::Custom {
        key: "foreign.owner".into(),
        params: serde_json::json!({}),
        cache_key: None,
        cache_policy: EffectCachePolicy::Uncacheable,
        processor: Some(relabeled),
    });
    assert!(compile_reference_render_graph(graph.finish()).is_none());
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 0);
}

#[test]
fn prepared_named_source_uses_same_temporal_bank_without_a_raw_source() {
    let counts = Arc::new(Counts::default());
    let key = format!("test.named.temporal.{}", mondrian_core::EffectId::new());
    let author = mondrian_core::effect_data::EffectNode::new(
        mondrian_core::effect_data::EffectType::External(key.clone()),
    );
    let binding = binding_for(&counts, author.id.into(), EffectProcessorInputClock::Clip);
    let template = binding.clone();
    let graph_key = key.clone();
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Named source",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Nondeterministic,
            topology: EffectGraphTopology::GeneralDag,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_prepared_graph_builder(Arc::new(move |_, _, _| {
            let binding = template.clone();
            let key = graph_key.clone();
            Ok(PreparedEffectEvaluator::new(Arc::new(move |_, _, graph| {
                graph.append_custom_source(EffectRenderOp::Custom {
                    key: key.clone(),
                    params: serde_json::json!({}),
                    cache_key: None,
                    cache_policy: EffectCachePolicy::Uncacheable,
                    processor: Some(binding.clone()),
                });
                Ok(())
            }))
            .with_retained_resource_bytes(std::mem::size_of::<Factory>()))
        })),
    )
    .unwrap();
    let temporal_key = format!("test.named.sample.{}", mondrian_core::EffectId::new());
    let offset = TimelineTime::new(1, 8).unwrap();
    register_effect_definition(
        EffectDefinition::new(
            &temporal_key,
            "Sample named source at another time",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            temporal_input: EffectTemporalInputExtent {
                past: EffectTemporalSpan::None,
                future: EffectTemporalSpan::Finite(offset),
            },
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
    let program = PreparedEffectProgram::prepare(
        &[
            author,
            mondrian_core::effect_data::EffectNode::new(
                mondrian_core::effect_data::EffectType::External(temporal_key),
            ),
        ],
        &[],
        mondrian_core::WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let extent = staging().extent();
    let request = EffectTemporalExecutionRequest::new(
        17,
        EffectExecutionContinuity::Discontinuous,
        TimelineTime::new(5, 8).unwrap(),
        extent,
        ImageSampling::UNIT_SQUARE,
        extent.full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let mut session = EffectExecutionSession::default();
    let frozen = session.prepare_temporal_frame_program(&program, &request, |_| Ok(3)).unwrap();
    assert!(frozen.source_times().is_empty());
    let execution = frozen.bind_image_domain(&request).unwrap();
    struct NoRawSource;
    impl EffectTemporalFrameProvider for NoRawSource {
        fn source_identity(
            &self,
        ) -> Result<EffectTemporalSourceIdentity, EffectTemporalFrameProviderError> {
            Ok(EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([3; 32]))
        }
        fn retained_coverage_bytes(&self) -> usize {
            0
        }
        fn copy_frame(
            &mut self,
            _: EffectTemporalFrameRequest,
            _: &ExecutionCancellationToken,
            _: &mut Vec<[f32; 4]>,
        ) -> Result<(), EffectTemporalFrameProviderError> {
            panic!("named source fetched an undeclared raw image")
        }
    }
    let calls = Cell::new(0);
    let fail = Cell::new(false);
    let cancel = Cell::new(false);
    let stopped = Cell::new(false);
    let mut service = Service {
        expected: binding.named_inputs().unwrap(),
        calls: &calls,
        fail: &fail,
        cancel: &cancel,
        stopped: &stopped,
        second: None,
        counts: &counts,
        domain: None,
        absent: false,
        absence_representation: None,
    };
    let mut control = EffectProcessorControl::uncancelled();
    let output = control
        .with_borrowed_input_service(&mut service, |control| {
            session.execute_prepared_temporal_f32_with_control(
                &execution,
                &mut NoRawSource,
                control,
            )
        })
        .unwrap();
    assert_eq!(output.tile().pixels(), &[[3.25, -0.5, 2., 1.]]);
    assert_eq!(output.provider_requests(), 0);
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 1);
    assert_eq!(counts.dsp.load(Ordering::SeqCst), 2);
}

#[test]
fn named_absence_keeps_slots_distinct_and_preserves_the_original_instance() {
    for representation in [None, Some(absent_representation())] {
        check_named_absence(representation);
    }
}

fn absent_representation() -> (EffectValueFormat, ImageSampling) {
    (
        format(ColorFrameAlpha::Opaque),
        ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(3, 2).unwrap(),
            [mondrian_core::Rational::new(1, 1); 2],
        )
        .unwrap(),
    )
}

fn check_named_absence(representation: Option<(EffectValueFormat, ImageSampling)>) {
    let counts = Arc::new(Counts::default());
    let binding = binding(&counts);
    let calls = Cell::new(0);
    let fail = Cell::new(false);
    let cancel = Cell::new(false);
    let stopped = Cell::new(false);
    let mut service = Service {
        expected: binding.named_inputs().unwrap(),
        calls: &calls,
        fail: &fail,
        cancel: &cancel,
        stopped: &stopped,
        second: None,
        counts: &counts,
        domain: None,
        absent: true,
        absence_representation: representation,
    };
    let mut session = EffectExecutionSession::default();
    let mut control = EffectProcessorControl::uncancelled();
    for _ in 0..2 {
        let output = control
            .with_borrowed_input_service(&mut service, |control| {
                session.execute_named_processor_f32_owned(
                    staging(),
                    &binding,
                    "owned.absent-transition",
                    &serde_json::json!({"absent": true, "known_absence": representation.is_some()}),
                    17,
                    0,
                    control,
                )
            })
            .unwrap();
        assert_eq!(output.pixels(), &[[2., 0., 0., 1.]]);
        assert!(!control.resolves_named_processor_inputs());
        assert_eq!(control.deadline(), None);
    }
    assert_eq!(
        calls.get(),
        4,
        "invalid roles/slots never enter the service"
    );
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 1);
    assert_eq!(
        counts.input_executions.load(Ordering::SeqCst),
        2,
        "only the available input executes"
    );
    assert_eq!(counts.dsp.load(Ordering::SeqCst), 2);
    assert_eq!(session.diagnostics().cache_entries, 0);
}

#[test]
fn absent_port_facts_cannot_bypass_representation_admission_or_poison_recovery() {
    for invalid in [
        EffectValueFormat::new(
            EffectWorkingPrecision::NormalizedU8,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::Opaque,
        ),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::DisplayEncodedRgb { color_space: mondrian_core::ColorSpace::Rec709 },
            ColorFrameAlpha::Opaque,
        ),
    ] {
        let counts = Arc::new(Counts::default());
        let binding = binding(&counts);
        let calls = Cell::new(0);
        let fail = Cell::new(false);
        let cancel = Cell::new(false);
        let stopped = Cell::new(false);
        let mut service = Service {
            expected: binding.named_inputs().unwrap(),
            calls: &calls,
            fail: &fail,
            cancel: &cancel,
            stopped: &stopped,
            second: None,
            counts: &counts,
            domain: None,
            absent: true,
            absence_representation: Some((invalid, absent_representation().1)),
        };
        let mut session = EffectExecutionSession::default();
        let mut control = EffectProcessorControl::uncancelled();
        let parameters = serde_json::json!({"absent": true, "known_absence": true});
        let rejected = control.with_borrowed_input_service(&mut service, |control| {
            session.execute_named_processor_f32_owned(
                staging(),
                &binding,
                "owned.absent-transition",
                &parameters,
                17,
                0,
                control,
            )
        });
        assert!(rejected.is_err());
        assert_eq!(counts.input_executions.load(Ordering::SeqCst), 0);
        assert_eq!(counts.dsp.load(Ordering::SeqCst), 0);
        assert!(!control.resolves_named_processor_inputs());
        assert_eq!(control.deadline(), None);
        service.absence_representation = Some(absent_representation());
        let output = control
            .with_borrowed_input_service(&mut service, |control| {
                session.execute_named_processor_f32_owned(
                    staging(),
                    &binding,
                    "owned.absent-transition",
                    &parameters,
                    17,
                    0,
                    control,
                )
            })
            .unwrap();
        assert_eq!(output.pixels(), &[[2., 0., 0., 1.]]);
        assert_eq!(counts.input_executions.load(Ordering::SeqCst), 1);
        assert_eq!(counts.dsp.load(Ordering::SeqCst), 1);
        assert_eq!(session.diagnostics().cache_entries, 0);
        assert!(!control.resolves_named_processor_inputs());
        assert_eq!(control.deadline(), None);
    }
}

#[test]
fn named_transition_uses_original_bank_and_service_with_actual_independent_images() {
    let counts = Arc::new(Counts::default());
    let binding = binding(&counts);
    assert!(
        binding.occurrence_id().is_none(),
        "Transition is never an EffectId"
    );
    let expected = binding.named_inputs().unwrap();
    assert!(expected.shares_origin(&expected.clone()));
    let calls = Cell::new(0);
    let fail = Cell::new(false);
    let cancel = Cell::new(false);
    let stopped = Cell::new(false);
    let mut service = Service {
        expected,
        calls: &calls,
        fail: &fail,
        cancel: &cancel,
        stopped: &stopped,
        second: None,
        counts: &counts,
        domain: None,
        absent: false,
        absence_representation: None,
    };
    let mut session = EffectExecutionSession::default();
    let mut control = EffectProcessorControl::uncancelled();
    let missing = session.execute_named_processor_f32_owned(
        staging(),
        &binding,
        "owned.transition",
        &serde_json::json!({}),
        17,
        0,
        &mut control,
    );
    assert!(matches!(
        missing,
        Err(EffectFloatExecutionError::CustomProcessor(
            EffectExecutionError::InputUnavailable { .. }
        ))
    ));
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 0);
    let mut domain = |_: &mut [[f32; 4]], _: EffectDomainTransition| Ok(());
    for _ in 0..2 {
        let output = staging();
        let pointer = output.pixels().as_ptr();
        let output = control
            .with_borrowed_input_service(&mut service, |control| {
                control.with_borrowed_domain_processor(&mut domain, |control| {
                    session.execute_named_processor_f32_owned(
                        output,
                        &binding,
                        "owned.transition",
                        &serde_json::json!({}),
                        17,
                        0,
                        control,
                    )
                })
            })
            .unwrap();
        assert_eq!(output.pixels(), &[[3.25, -0.5, 2., 1.]]);
        assert_eq!(
            output.pixels().as_ptr(),
            pointer,
            "output staging transfers without a fake input clone"
        );
        assert!(!control.resolves_named_processor_inputs());
        assert!(!control.resolves_processor_input());
    }
    assert_eq!(calls.get(), 4);
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 1);
    assert_eq!(counts.dsp.load(Ordering::SeqCst), 2);
    assert_eq!(session.diagnostics().cache_entries, 0);
}

#[test]
fn foreign_layout_and_failed_source_retire_interrupted_named_instance_then_recover() {
    let counts = Arc::new(Counts::default());
    let binding = binding(&counts);
    let calls = Cell::new(0);
    let fail = Cell::new(false);
    let cancel = Cell::new(false);
    let stopped = Cell::new(false);
    let mut session = EffectExecutionSession::default();
    let mut control = EffectProcessorControl::uncancelled();
    // Same IDs/count/clock cannot forge the compiler token.
    let forged = EffectProcessorNamedInputBinding::new(
        binding.author_occurrence_id().unwrap(),
        NonZeroU16::new(2).unwrap(),
        EffectProcessorInputClock::Sequence,
        ColorFrameAlphaFormats::ALL,
    );
    let mut service = Service {
        expected: &forged,
        calls: &calls,
        fail: &fail,
        cancel: &cancel,
        stopped: &stopped,
        second: None,
        counts: &counts,
        domain: None,
        absent: false,
        absence_representation: None,
    };
    let result = control.with_borrowed_input_service(&mut service, |control| {
        session.execute_named_processor_f32_owned(
            staging(),
            &binding,
            "owned.transition",
            &serde_json::json!({}),
            17,
            0,
            control,
        )
    });
    assert!(result.is_err());
    assert_eq!(calls.get(), 0);
    assert_eq!(counts.dsp.load(Ordering::SeqCst), 0);
    let mut service = Service {
        expected: binding.named_inputs().unwrap(),
        calls: &calls,
        fail: &fail,
        cancel: &cancel,
        stopped: &stopped,
        second: None,
        counts: &counts,
        domain: None,
        absent: false,
        absence_representation: None,
    };
    for failed in [false, true, false] {
        fail.set(failed);
        let result = control.with_borrowed_input_service(&mut service, |control| {
            session.execute_named_processor_f32_owned(
                staging(),
                &binding,
                "owned.transition",
                &serde_json::json!({}),
                17,
                0,
                control,
            )
        });
        assert_eq!(result.is_err(), failed);
        assert!(!control.resolves_named_processor_inputs());
    }
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 3);
    assert_eq!(counts.drops.load(Ordering::SeqCst), 2);
    assert_eq!(counts.dsp.load(Ordering::SeqCst), 2);
}

#[test]
fn named_recipe_rejects_fake_single_noimage_family_clock_and_preserved_alpha() {
    let counts = Arc::new(Counts::default());
    let base = Factory {
        counts: counts.clone(),
        declared_role: role(),
        contract: EffectAlphaContract::NATIVE_FLOAT,
        family: EffectProcessorOccurrenceKind::VideoTransition,
        nested: None,
        scale: EffectImageScaleRequirement::Any,
        recursive_target: None,
    };
    for (factory, clock) in [
        (
            Factory {
                declared_role: EffectFloatProcessorInputRole::SingleImage,
                ..base.clone()
            },
            EffectProcessorInputClock::Sequence,
        ),
        (
            Factory {
                declared_role: EffectFloatProcessorInputRole::NoImage,
                ..base.clone()
            },
            EffectProcessorInputClock::Sequence,
        ),
        (
            Factory {
                family: EffectProcessorOccurrenceKind::Effect,
                ..base.clone()
            },
            EffectProcessorInputClock::Sequence,
        ),
        (base.clone(), EffectProcessorInputClock::Clip),
        (
            Factory {
                contract: EffectAlphaContract::IDENTITY,
                ..base.clone()
            },
            EffectProcessorInputClock::Sequence,
        ),
        (
            Factory {
                contract: EffectAlphaContract::SOURCE_FLOAT,
                ..base.clone()
            },
            EffectProcessorInputClock::Sequence,
        ),
    ] {
        assert!(CustomEffectProcessorBinding::bind_named_float_factory(
            Arc::new(factory),
            VideoTransitionId::new().into(),
            clock,
            None
        )
        .is_err());
    }
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 0);
}

#[test]
fn nested_named_invocation_keeps_one_bank_and_restores_outer_source_identity() {
    let inner_counts = Arc::new(Counts::default());
    let inner = binding(&inner_counts);
    let counts = Arc::new(Counts::default());
    let outer = CustomEffectProcessorBinding::bind_named_float_factory(
        Arc::new(Factory {
            counts: counts.clone(),
            declared_role: role(),
            contract: EffectAlphaContract::NATIVE_FLOAT,
            family: EffectProcessorOccurrenceKind::VideoTransition,
            nested: Some(inner.clone()),
            scale: EffectImageScaleRequirement::Any,
            recursive_target: None,
        }),
        VideoTransitionId::new().into(),
        EffectProcessorInputClock::Sequence,
        None,
    )
    .unwrap();
    let calls = Cell::new(0);
    let fail = Cell::new(false);
    let cancel = Cell::new(false);
    let stopped = Cell::new(false);
    let mut service = Service {
        expected: outer.named_inputs().unwrap(),
        second: inner.named_inputs(),
        calls: &calls,
        fail: &fail,
        cancel: &cancel,
        stopped: &stopped,
        counts: &counts,
        domain: None,
        absent: false,
        absence_representation: None,
    };
    let mut session = EffectExecutionSession::default();
    let mut control = EffectProcessorControl::uncancelled();
    for _ in 0..2 {
        let result = control
            .with_borrowed_input_service(&mut service, |control| {
                session.execute_named_processor_f32_owned(
                    staging(),
                    &outer,
                    "owned.outer-transition",
                    &serde_json::json!({}),
                    17,
                    0,
                    control,
                )
            })
            .unwrap();
        // Inner sources carry ten times the outer source signature. Leaking
        // either the inner binding or occurrence changes the final pixel.
        assert_eq!(result.pixels(), &[[33.75, -0.5, 2., 1.]]);
        assert!(!control.resolves_named_processor_inputs());
    }
    assert_eq!(calls.get(), 6);
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 1);
    assert_eq!(inner_counts.prepares.load(Ordering::SeqCst), 1);
    assert_eq!(counts.dsp.load(Ordering::SeqCst), 2);
    assert_eq!(inner_counts.dsp.load(Ordering::SeqCst), 2);
}

#[test]
fn actual_owner_cancel_during_named_source_discards_work_and_recovers_with_fresh_instance() {
    let counts = Arc::new(Counts::default());
    let binding = binding(&counts);
    let calls = Cell::new(0);
    let fail = Cell::new(false);
    let cancel = Cell::new(false);
    let stopped = Cell::new(false);
    let mut service = Service {
        expected: binding.named_inputs().unwrap(),
        second: None,
        calls: &calls,
        fail: &fail,
        cancel: &cancel,
        stopped: &stopped,
        counts: &counts,
        domain: None,
        absent: false,
        absence_representation: None,
    };
    let mut session = EffectExecutionSession::default();
    for interrupted in [false, true, false] {
        stopped.set(false);
        cancel.set(interrupted);
        let mut check = || stopped.get().then_some(EffectProcessorStopReason::Canceled);
        let mut control = EffectProcessorControl::new(&mut check);
        let result = control.with_borrowed_input_service(&mut service, |control| {
            session.execute_named_processor_f32_owned(
                staging(),
                &binding,
                "owned.transition",
                &serde_json::json!({}),
                17,
                0,
                control,
            )
        });
        if interrupted {
            assert!(matches!(
                result,
                Err(EffectFloatExecutionError::Stopped {
                    reason: EffectProcessorStopReason::Canceled
                })
            ));
        } else {
            assert_eq!(result.unwrap().pixels(), &[[3.25, -0.5, 2., 1.]]);
        }
        assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
    }
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 2);
    assert_eq!(counts.dsp.load(Ordering::SeqCst), 2);
    assert_eq!(counts.drops.load(Ordering::SeqCst), 1);
    assert_eq!(counts.input_executions.load(Ordering::SeqCst), 5);
}

#[test]
fn named_input_alpha_and_domain_are_admitted_before_prepared_source_dsp() {
    for wrong_domain in [false, true] {
        let counts = Arc::new(Counts::default());
        let contract = if wrong_domain {
            EffectAlphaContract::NATIVE_FLOAT
        } else {
            EffectAlphaContract::new(
                ColorFrameAlphaFormats::STRAIGHT_COVERAGE,
                EffectAlphaOutputContract::Negotiated(ColorFrameAlphaFormats::only(
                    ColorFrameAlpha::StraightFloat,
                )),
            )
        };
        let binding = CustomEffectProcessorBinding::bind_named_float_factory(
            Arc::new(Factory {
                counts: counts.clone(),
                declared_role: role(),
                contract,
                family: EffectProcessorOccurrenceKind::VideoTransition,
                nested: None,
                scale: EffectImageScaleRequirement::Any,
                recursive_target: None,
            }),
            VideoTransitionId::new().into(),
            EffectProcessorInputClock::Sequence,
            None,
        )
        .unwrap();
        let calls = Cell::new(0);
        let fail = Cell::new(false);
        let cancel = Cell::new(false);
        let stopped = Cell::new(false);
        let mut service = Service {
            expected: binding.named_inputs().unwrap(),
            second: None,
            calls: &calls,
            fail: &fail,
            cancel: &cancel,
            stopped: &stopped,
            counts: &counts,
            domain: wrong_domain.then_some(EffectColorDomain::DisplayEncodedRgb {
                color_space: mondrian_core::ColorSpace::Rec709,
            }),
            absent: false,
            absence_representation: None,
        };
        let result = EffectProcessorControl::uncancelled().with_borrowed_input_service(
            &mut service,
            |control| {
                EffectExecutionSession::default().execute_named_processor_f32_owned(
                    staging(),
                    &binding,
                    "owned.transition",
                    &serde_json::json!({}),
                    17,
                    0,
                    control,
                )
            },
        );
        assert!(result.is_err());
        assert_eq!(calls.get(), 2);
        assert_eq!(
            counts.input_executions.load(Ordering::SeqCst),
            1,
            "inadmissible right image must not execute prepared source work"
        );
        assert_eq!(counts.dsp.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn named_static_budget_and_scale_refuse_before_prepare_or_source_delivery() {
    for scale_case in [false, true] {
        let counts = Arc::new(Counts::default());
        let binding = CustomEffectProcessorBinding::bind_named_float_factory(
            Arc::new(Factory {
                counts: counts.clone(),
                declared_role: role(),
                contract: EffectAlphaContract::NATIVE_FLOAT,
                family: EffectProcessorOccurrenceKind::VideoTransition,
                nested: None,
                scale: EffectImageScaleRequirement::Unit,
                recursive_target: None,
            }),
            VideoTransitionId::new().into(),
            EffectProcessorInputClock::Sequence,
            None,
        )
        .unwrap();
        let output = if scale_case {
            EffectFloatFrame::from_pixels(
                EffectFrameExtent::new(1, 1),
                format(ColorFrameAlpha::StraightFloat),
                ImageSampling::new(
                    mondrian_core::SampleAspectRatio::new(1, 1).unwrap(),
                    [
                        mondrian_core::Rational::new(1, 1),
                        mondrian_core::Rational::new(2, 3),
                    ],
                )
                .unwrap(),
                vec![[0.; 4]],
            )
            .unwrap()
        } else {
            staging()
        };
        let active = binding
            .float32_factory()
            .unwrap()
            .storage(EffectFloatProcessorSizing {
                occurrence_id: binding.author_occurrence_id().unwrap(),
                parallelism: std::num::NonZeroUsize::MIN,
                width: 1,
                height: 1,
                alpha_formats: binding.alpha_contract().source_outputs(),
            })
            .unwrap()
            .active_peak_bytes();
        let budget = if scale_case {
            1024 * 1024
        } else {
            output.retained_bytes() + active - 1
        };
        let calls = Cell::new(0);
        let fail = Cell::new(false);
        let cancel = Cell::new(false);
        let stopped = Cell::new(false);
        let mut service = Service {
            expected: binding.named_inputs().unwrap(),
            second: None,
            calls: &calls,
            fail: &fail,
            cancel: &cancel,
            stopped: &stopped,
            counts: &counts,
            domain: None,
            absent: false,
            absence_representation: None,
        };
        let result = EffectProcessorControl::uncancelled().with_borrowed_input_service(
            &mut service,
            |control| {
                EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(budget))
                    .execute_named_processor_f32_owned(
                        output,
                        &binding,
                        "owned.transition",
                        &serde_json::json!({}),
                        17,
                        0,
                        control,
                    )
            },
        );
        assert!(result.is_err());
        assert_eq!(calls.get(), 0);
        assert_eq!(counts.prepares.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn direct_and_indirect_named_cycles_refuse_before_reprepare_and_allow_original_bank_repair() {
    fn is_original_cycle(
        error: &EffectFloatExecutionError,
        id: EffectProcessorOccurrenceId,
    ) -> bool {
        match error {
            EffectFloatExecutionError::CustomProcessor(
                EffectExecutionError::ProcessorInputCycle { occurrence_id },
            ) => *occurrence_id == id,
            EffectFloatExecutionError::CustomProcessor(EffectExecutionError::FloatInput {
                error,
            }) => is_original_cycle(error, id),
            _ => false,
        }
    }
    for indirect in [false, true] {
        let counts = Arc::new(Counts::default());
        let inner_counts = Arc::new(Counts::default());
        let id: EffectProcessorOccurrenceId = VideoTransitionId::new().into();
        let inner = indirect.then(|| {
            CustomEffectProcessorBinding::bind_named_float_factory(
                Arc::new(Factory {
                    counts: inner_counts.clone(),
                    declared_role: role(),
                    contract: EffectAlphaContract::NATIVE_FLOAT,
                    family: EffectProcessorOccurrenceKind::VideoTransition,
                    nested: None,
                    scale: EffectImageScaleRequirement::Any,
                    recursive_target: Some(id),
                }),
                VideoTransitionId::new().into(),
                EffectProcessorInputClock::Sequence,
                None,
            )
            .unwrap()
        });
        let binding = CustomEffectProcessorBinding::bind_named_float_factory(
            Arc::new(Factory {
                counts: counts.clone(),
                declared_role: role(),
                contract: EffectAlphaContract::NATIVE_FLOAT,
                family: EffectProcessorOccurrenceKind::VideoTransition,
                nested: inner,
                scale: EffectImageScaleRequirement::Any,
                recursive_target: (!indirect).then_some(id),
            }),
            id,
            EffectProcessorInputClock::Sequence,
            None,
        )
        .unwrap();
        let calls = Cell::new(0);
        let fail = Cell::new(false);
        let cancel = Cell::new(false);
        let stopped = Cell::new(false);
        let mut service = Service {
            expected: binding.named_inputs().unwrap(),
            second: None,
            calls: &calls,
            fail: &fail,
            cancel: &cancel,
            stopped: &stopped,
            counts: &counts,
            domain: None,
            absent: false,
            absence_representation: None,
        };
        let mut session = EffectExecutionSession::default();
        let mut control = EffectProcessorControl::uncancelled();
        let result = control.with_borrowed_input_service(&mut service, |control| {
            session.execute_named_processor_f32_owned(
                staging(),
                &binding,
                "owned.cyclic",
                &serde_json::json!({}),
                17,
                0,
                control,
            )
        });
        assert!(is_original_cycle(&result.unwrap_err(), id));
        assert_eq!(counts.prepares.load(Ordering::SeqCst), 1);
        assert_eq!(
            inner_counts.prepares.load(Ordering::SeqCst),
            usize::from(indirect)
        );
        assert_eq!(calls.get(), 0);
        assert!(control.active_named_call.is_none());
        assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
        let repaired = CustomEffectProcessorBinding::bind_named_float_factory(
            Arc::new(Factory {
                counts: counts.clone(),
                declared_role: role(),
                contract: EffectAlphaContract::NATIVE_FLOAT,
                family: EffectProcessorOccurrenceKind::VideoTransition,
                nested: None,
                scale: EffectImageScaleRequirement::Any,
                recursive_target: None,
            }),
            id,
            EffectProcessorInputClock::Sequence,
            None,
        )
        .unwrap();
        let mut service = Service {
            expected: repaired.named_inputs().unwrap(),
            second: None,
            calls: &calls,
            fail: &fail,
            cancel: &cancel,
            stopped: &stopped,
            counts: &counts,
            domain: None,
            absent: false,
            absence_representation: None,
        };
        let output = control
            .with_borrowed_input_service(&mut service, |control| {
                session.execute_named_processor_f32_owned(
                    staging(),
                    &repaired,
                    "owned.repaired",
                    &serde_json::json!({}),
                    17,
                    0,
                    control,
                )
            })
            .unwrap();
        assert_eq!(output.pixels(), &[[3.25, -0.5, 2., 1.]]);
        assert_eq!(counts.prepares.load(Ordering::SeqCst), 2);
    }
}
