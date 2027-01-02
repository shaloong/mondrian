use super::*;
use crate::*;
use mondrian_core::{
    effect_data::EffectType, ParameterBytes, ParameterId, PropertyBag, PropertyDescriptor,
    PropertyValue, TimelineTime, WorkingColorSpace,
};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex, OnceLock, Weak,
};

const SOURCE: [f32; 4] = [0.5, -0.25, 2.0, 1.0];
const BUDGET: usize = 8 * 1024 * 1024;

fn binary_id() -> ParameterId {
    ParameterId::new_static("fixture.borrowed.binary")
}

fn binary_parameter_schema(animatable: bool) -> PropertyBag {
    let mut properties = PropertyBag::default();
    properties.define(
        PropertyDescriptor::new(
            "binary",
            "Binary",
            PropertyValue::Bytes(ParameterBytes::new(Vec::new()).unwrap()),
        )
        .with_parameter_id(binary_id())
        .with_animatable(animatable),
    );
    properties
}

#[derive(Debug, Default)]
struct Facts {
    scalar: AtomicBool,
    mode: AtomicUsize,
    created: [AtomicUsize; 2],
    dropped: [AtomicUsize; 2],
    calls: [AtomicUsize; 2],
    nested_peak: AtomicUsize,
    after_source: AtomicBool,
    progress: Mutex<Vec<EffectProcessorProgressReceipt>>,
    cancel: mondrian_core::ExecutionCancellationToken,
}
impl EffectProcessorObserver for Facts {
    fn maximum_storage_bytes(&self) -> usize {
        8 * EffectProcessorProgressReceipt::maximum_retained_bytes()
    }
    fn question_service(&self) -> Option<&dyn EffectProcessorQuestionService> {
        None
    }
    fn observe(&self, receipt: &EffectProcessorProgressReceipt) {
        self.progress.lock().unwrap().push(receipt.clone());
    }
}

#[derive(Debug)]
struct Factory {
    parent: bool,
    facts: Arc<Facts>,
    // Test bootstrap only. Weak breaks the program->factory->input->program
    // ownership cycle; production input admission must be invocation-borrowed.
    input: Weak<OnceLock<PreparedEffectInput>>,
}
#[derive(Debug)]
struct Instance {
    parent: bool,
    facts: Arc<Facts>,
    input: Weak<OnceLock<PreparedEffectInput>>,
    owner: mondrian_core::EffectProcessorOwnerId,
    invocation: u64,
}
impl Drop for Instance {
    fn drop(&mut self) {
        self.facts.dropped[usize::from(self.parent)].fetch_add(1, Ordering::SeqCst);
    }
}
impl EffectFloatProcessorFactory for Factory {
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::COVERAGE_OPERATION
    }
    fn feedback_budget_bytes(&self) -> usize {
        EffectProcessorFeedbackSnapshot::maximum_retained_bytes()
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(self.feedback_budget_bytes() + 256, 128)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        control.check()?;
        self.facts.created[usize::from(self.parent)].fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Instance {
            parent: self.parent,
            facts: self.facts.clone(),
            input: self.input.clone(),
            owner: mondrian_core::EffectProcessorOwnerId::new(),
            invocation: 0,
        }))
    }
}

struct Source {
    inner: PreparedTemporalFrameSet,
    facts: Arc<Facts>,
}
impl EffectTemporalFrameProvider for Source {
    fn source_identity(
        &self,
    ) -> Result<EffectTemporalSourceIdentity, EffectTemporalFrameProviderError> {
        self.inner.source_identity()
    }
    fn retained_coverage_bytes(&self) -> usize {
        self.inner.retained_coverage_bytes()
    }
    fn copy_frame(
        &mut self,
        request: EffectTemporalFrameRequest,
        cancel: &mondrian_core::ExecutionCancellationToken,
        pixels: &mut Vec<[f32; 4]>,
    ) -> std::result::Result<(), EffectTemporalFrameProviderError> {
        self.inner.copy_frame(request, cancel, pixels)?;
        self.facts.after_source.store(true, Ordering::SeqCst);
        Ok(())
    }
}

impl EffectFloatProcessorInstance for Instance {
    fn process(
        &mut self,
        pixels: &mut EffectFloatFrame,
        params: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> std::result::Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        control.check()?;
        self.invocation += 1;
        self.facts.calls[usize::from(self.parent)].fetch_add(1, Ordering::SeqCst);
        let id = binary_id();
        let owner_byte = u8::from(self.parent);
        assert_eq!(
            resources.binary_parameter(&id).unwrap().as_slice(),
            &[owner_byte]
        );
        if self.parent {
            let parent_binding = control.current_occurrence.unwrap();
            let binding = self.input.upgrade().unwrap();
            let input = binding.get().unwrap();
            let time = TimelineTime::new(-1, 1).unwrap();
            let extent = pixels.extent();
            self.facts.after_source.store(false, Ordering::SeqCst);
            let held = if self.facts.mode.load(Ordering::SeqCst) == 1 {
                // After a successful warm call, leave exactly one byte less
                // than its measured same-bank execution peak for the input.
                resources.available_bytes
                    - resources.active_bytes
                    - self.facts.nested_peak.load(Ordering::SeqCst)
                    + 1
            } else {
                128
            };
            if self.facts.scalar.load(Ordering::SeqCst) {
                // Scalar work reevaluates the same sealed input directly;
                // temporal preparation intentionally rejects domain conversion.
                let graph = input.evaluate(time).unwrap();
                let bytes = pixels.len() * std::mem::size_of::<[f32; 4]>();
                let map_error = |error| {
                    EffectProcessorInvocationError::InputFailed(Box::new(
                        EffectExecutionError::FloatInput { error: Box::new(error) },
                    ))
                };
                resources.acquire_transient(held + bytes).map_err(|refusal| {
                    map_error(EffectFloatExecutionError::WorkingSetBudgetExceeded {
                        required_bytes: refusal.required_bytes,
                        budget_bytes: refusal.available_bytes,
                    })
                })?;
                let source = vec![SOURCE; pixels.len()];
                let input =
                    EffectFloatFrameView::new(extent, pixels.format(), pixels.sampling(), &source);
                self.facts.after_source.store(true, Ordering::SeqCst);
                let output = resources
                    .execute_compiled_input_f32(input, &graph, 0, held + bytes, control)
                    .map_err(map_error)?;
                self.facts.nested_peak.store(
                    resources.peak_bytes - resources.active_bytes - held,
                    Ordering::SeqCst,
                );
                pixels.pixels_mut().copy_from_slice(output.pixels());
            } else {
                let request = EffectTemporalExecutionRequest::new(
                    19,
                    EffectExecutionContinuity::Discontinuous,
                    time,
                    extent,
                    pixels.sampling(),
                    extent.full_frame_roi(),
                    self.facts.cancel.clone(),
                );
                let execution = input.prepare_execution(&request, |_| Ok(0)).unwrap();
                let batch = execution.demands().clone();
                let frames = batch
                    .requests()
                    .iter()
                    .copied()
                    .map(|r| {
                        (
                            r,
                            EffectFrameTileF32::new(
                                r.time(),
                                extent,
                                pixels.sampling(),
                                extent.full_frame_roi(),
                                0,
                                vec![SOURCE; pixels.len()],
                            )
                            .unwrap(),
                        )
                    })
                    .collect::<Vec<_>>();
                let mut provider = Source {
                    inner: PreparedTemporalFrameSet::prepare_uncached(batch, frames).unwrap(),
                    facts: self.facts.clone(),
                };
                let result =
                    resources.execute_prepared_input_f32(&execution, &mut provider, held, control);
                let output = result.map_err(|source| {
                    EffectProcessorInvocationError::InputFailed(Box::new(
                        EffectExecutionError::TemporalInput { source: Box::new(source) },
                    ))
                })?;
                assert!(output.cache_identity().is_none());
                self.facts.nested_peak.store(output.peak_working_bytes(), Ordering::SeqCst);
                pixels.pixels_mut().copy_from_slice(output.tile().pixels());
            }
            assert_eq!(control.current_occurrence, Some(parent_binding));
            assert_eq!(
                resources.binary_parameter(&id).unwrap().as_slice(),
                &[owner_byte]
            );
        } else {
            let gain = params["gain"].as_f64().unwrap() as f32;
            if gain == 1.0 {
                match self.facts.mode.load(Ordering::SeqCst) {
                    2 => panic!("upstream processor fault"),
                    3 => self.facts.cancel.cancel(),
                    4 => {
                        control.observation.deadline =
                            Some(std::time::Instant::now() - std::time::Duration::from_millis(1))
                    }
                    _ => {}
                }
                control.check()?;
            }
            for p in pixels.pixels_mut() {
                for lane in &mut p[..3] {
                    *lane *= gain;
                }
            }
        }
        control.observe_progress(EffectProcessorLiveProgress {
            owner: self.owner,
            origin: EffectProcessorExecutionOrigin::InProcess,
            native_owner: 1,
            invocation: self.invocation,
            revision: self.invocation,
            progress: EffectProcessorProgress::new(
                1,
                true,
                0.5,
                EffectProcessorNotice::new(
                    EffectProcessorNoticeKind::Information,
                    "nested input".into(),
                    "input".into(),
                )
                .unwrap(),
            )
            .unwrap(),
        })?;
        Ok(Some(EffectProcessorFeedback {
            owner: self.owner,
            origin: EffectProcessorExecutionOrigin::InProcess,
            snapshot: EffectProcessorFeedbackSnapshot::new(
                1,
                self.invocation,
                self.invocation,
                (!self.parent
                    && params["gain"] == 2.0
                    && self.facts.mode.load(Ordering::SeqCst) == 6)
                    .then(|| {
                        EffectProcessorNotice::new(
                            EffectProcessorNoticeKind::Information,
                            "x".repeat(1024),
                            "prior".into(),
                        )
                        .unwrap()
                    }),
                None,
                vec![],
            )
            .unwrap(),
        }))
    }
}

struct Fixture {
    facts: Arc<Facts>,
    input: Arc<OnceLock<PreparedEffectInput>>,
    graph: Arc<CompiledEffectGraph>,
    session: EffectExecutionSession,
    child_key: String,
    parent_key: String,
    child_id: mondrian_core::EffectId,
    parent_id: mondrian_core::EffectId,
}
fn fixture(builtin: bool, count: usize) -> Fixture {
    fixture_in_domain(builtin, count, EffectColorDomainContract::SCENE_LINEAR)
}
fn fixture_in_domain(
    builtin: bool,
    count: usize,
    child_domain: EffectColorDomainContract,
) -> Fixture {
    let facts = Arc::new(Facts::default());
    facts.progress.lock().unwrap().reserve_exact(8);
    let input = Arc::new(OnceLock::new());
    let child_key = format!("fixture.borrowed-child.{}", mondrian_core::EffectId::new());
    let parent_key = format!("fixture.borrowed-parent.{}", mondrian_core::EffectId::new());
    for (parent, key) in [(false, &child_key), (true, &parent_key)] {
        register_effect_definition(
            EffectDefinition::new(
                key,
                "Borrowed input",
                binary_parameter_schema(false),
                if parent {
                    EffectColorDomainContract::SCENE_LINEAR
                } else {
                    child_domain
                },
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                determinism: EffectDeterminism::Nondeterministic,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..EffectExecutionContract::IDENTITY
            })
            .with_extension_contract(EffectExtensionContract::new("1.0"))
            .with_custom_float_processor_factory(
                Arc::new(move |_, c| {
                    if parent && c.time != TimelineTime::ZERO {
                        return Err(EffectGraphBuildError::InvalidGraph);
                    }
                    Ok(Some(serde_json::json!({"gain":2.0 + c.time.to_f64()})))
                }),
                None,
                EffectCachePolicy::Uncacheable,
                Arc::new(Factory {
                    parent,
                    facts: facts.clone(),
                    input: Arc::downgrade(&input),
                }),
            ),
        )
        .unwrap();
    }
    let custom = |key: &str, parent: bool| {
        let mut effect = EffectNode::with_defaults(EffectType::External(key.to_owned()));
        effect
            .set_static_value_by_parameter(
                &binary_id(),
                PropertyValue::Bytes(ParameterBytes::new(vec![u8::from(parent)]).unwrap()),
            )
            .unwrap();
        effect
    };
    let child = if builtin {
        let mut effect = EffectNode::with_defaults(EffectType::BasicCorrection);
        let parameter = EffectType::BasicCorrection.parameter_id("master_exposure").unwrap();
        effect
            .set_static_value_by_parameter(&parameter, mondrian_core::PropertyValue::Float(1.0))
            .unwrap();
        effect
    } else {
        custom(&child_key, false)
    };
    let parent = custom(&parent_key, true);
    let child_id = child.id;
    let parent_id = parent.id;
    let program =
        PreparedEffectProgram::prepare(&[child, parent], &[], WorkingColorSpace::LinearRec709)
            .unwrap();
    let graph = program.evaluate(TimelineTime::ZERO).unwrap();
    input.set(program.input_for_stage(&graph.stage_bindings()[1]).unwrap()).unwrap();
    let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: count,
        max_processor_bytes: count * 128,
        ..EffectExecutionSessionConfig::uncached(BUDGET)
    });
    session.bind_generation(19);
    Fixture {
        facts,
        input,
        graph,
        session,
        child_key,
        parent_key,
        child_id,
        parent_id,
    }
}
fn frame(width: u32) -> EffectFloatFrame {
    EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(width, 1),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        ),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        vec![SOURCE; width as usize],
    )
    .unwrap()
}
fn control<'a>(
    facts: &Arc<Facts>,
    callback: &'a mut dyn FnMut() -> Option<EffectProcessorStopReason>,
) -> EffectProcessorControl<'a> {
    let mut control = EffectProcessorControl::new(callback);
    control
        .bind_observation(EffectProcessorObservation { sink: Some(facts.clone()), deadline: None });
    control
}

#[test]
fn compiled_binary_parameters_share_storage_and_distinguish_same_size_edits() {
    let key = format!("fixture.compiled-binary.{}", mondrian_core::EffectId::new());
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Compiled binary state",
            binary_parameter_schema(true),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Nondeterministic,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_custom_float_processor_factory(
            Arc::new(|_, _| Ok(Some(serde_json::Value::Null))),
            None,
            EffectCachePolicy::Uncacheable,
            Arc::new(Factory {
                parent: false,
                facts: Arc::new(Facts::default()),
                input: Weak::new(),
            }),
        ),
    )
    .unwrap();

    let mut effect = EffectNode::with_defaults(EffectType::External(key));
    let id = binary_id();
    let size = 10 * 1024 * 1024;
    let payload = ParameterBytes::new(vec![0x81; size]).unwrap();
    let mut compile = |value: ParameterBytes| {
        effect.set_static_value_by_parameter(&id, PropertyValue::Bytes(value)).unwrap();
        PreparedEffectProgram::prepare(
            std::slice::from_ref(&effect),
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .unwrap()
    };
    let first = compile(payload.clone());
    let edited = compile(ParameterBytes::new(vec![0x82; size]).unwrap());
    let a = first.evaluate(TimelineTime::ZERO).unwrap();
    let b = first.evaluate(TimelineTime::new(1, 1).unwrap()).unwrap();
    let c = edited.evaluate(TimelineTime::ZERO).unwrap();
    effect
        .set_static_value_by_parameter(&id, PropertyValue::Bytes(payload.clone()))
        .unwrap();
    let path = effect
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &id)
        .unwrap()
        .0
        .to_owned();
    effect.properties.enable_animation(&path, TimelineTime::ZERO).unwrap();
    let boundary = TimelineTime::ONE;
    let replacement = ParameterBytes::new(vec![0x83]).unwrap();
    effect
        .properties
        .write_value(
            &path,
            boundary,
            PropertyValue::Bytes(replacement.clone()),
            mondrian_core::automation::InterpolationType::Hold,
        )
        .unwrap();
    let sample_time = TimelineTime::new(1, 2).unwrap();
    let compile = |effect: &EffectNode| {
        PreparedEffectProgram::prepare(
            std::slice::from_ref(effect),
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .unwrap()
    };
    let animated = compile(&effect);
    let held = animated.evaluate(sample_time).unwrap();
    let changed = animated.evaluate(boundary).unwrap();
    effect
        .properties
        .write_value(
            &path,
            boundary,
            PropertyValue::Bytes(ParameterBytes::new(vec![0x84]).unwrap()),
            mondrian_core::automation::InterpolationType::Hold,
        )
        .unwrap();
    let future_edit = compile(&effect).evaluate(sample_time).unwrap();
    for (graph, expected) in [
        (&a, &payload),
        (&b, &payload),
        (&held, &payload),
        (&changed, &replacement),
        (&future_edit, &payload),
    ] {
        let binding = graph
            .graph()
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                EffectGraphNodeKind::UnaryEffect {
                    op: EffectRenderOp::Custom { params, processor: Some(binding), .. },
                    ..
                }
                | EffectGraphNodeKind::DomainEffect {
                    op: EffectRenderOp::Custom { params, processor: Some(binding), .. },
                    ..
                } => {
                    assert!(params.is_null());
                    Some(binding)
                }
                _ => None,
            })
            .unwrap();
        assert!(std::ptr::eq(
            binding.binary_parameters().unwrap()[&id].value.as_slice(),
            expected.as_slice(),
        ));
    }
    assert_eq!(a.semantic_fingerprint(), b.semantic_fingerprint());
    assert_ne!(a.semantic_fingerprint(), c.semantic_fingerprint());
    assert_ne!(held.semantic_fingerprint(), changed.semantic_fingerprint());
    assert_ne!(
        held.semantic_fingerprint(),
        future_edit.semantic_fingerprint()
    );
}

#[test]
fn borrowed_scalar_builtin_and_identity_respect_remaining_parent_grant() {
    let adjusted = compile_reference_effect_graph(&EffectRenderPlan {
        ops: vec![EffectRenderOp::ColorAdjust {
            exposure: 0.5,
            contrast: 1.0,
            saturation: 1.0,
            working_color_space: WorkingColorSpace::LinearRec709,
        }],
    })
    .unwrap();
    for graph in [identity_compiled_effect_graph().unwrap(), adjusted] {
        let input = frame(3);
        let mut reference =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(BUDGET));
        let expected = reference
            .apply_compiled_rgba_f32(
                input.view(),
                &graph,
                -7,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        let parent = 3 * input.retained_bytes();
        let held = input.retained_bytes();
        let mut bank = FloatProcessorResidency::default();
        let mut resources = EffectProcessorResources {
            bank: &mut bank,
            binary_parameters: None,
            gpu_frontier_storage: None,
            retention_limits: (0, 0),
            active_bytes: parent,
            available_bytes: BUDGET,
            peak_bytes: parent,
            refused: None,
            returned_image_bytes: None,
            active_reusable_backing: 0,
            reusable_backing_grant: 0,
            reclaim_active_backing: None,
            parallelism: std::num::NonZeroUsize::MIN,
            shared_input_base_bytes: 0,
        };
        let actual = resources
            .execute_compiled_input_f32(
                input.view(),
                &graph,
                -7,
                held,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(actual.pixels(), expected.pixels());
        let required = resources.peak_bytes - parent - held;
        assert!(required >= actual.retained_bytes());
        for short in [true, false] {
            let budget = required - usize::from(short);
            let mut bank = FloatProcessorResidency::default();
            let mut resources = EffectProcessorResources {
                bank: &mut bank,
                binary_parameters: None,
                gpu_frontier_storage: None,
                retention_limits: (0, 0),
                active_bytes: parent,
                available_bytes: parent + held + budget,
                peak_bytes: parent,
                refused: None,
                returned_image_bytes: None,
                active_reusable_backing: 0,
                reusable_backing_grant: 0,
                reclaim_active_backing: None,
                parallelism: std::num::NonZeroUsize::MIN,
                shared_input_base_bytes: 0,
            };
            let result = resources.execute_compiled_input_f32(
                input.view(),
                &graph,
                -7,
                held,
                &mut EffectProcessorControl::uncancelled(),
            );
            if short {
                assert!(
                    matches!(result, Err(EffectFloatExecutionError::WorkingSetBudgetExceeded {
                    required_bytes, budget_bytes,
                }) if required_bytes == required && budget_bytes == budget)
                );
            } else {
                assert_eq!(result.unwrap().pixels(), expected.pixels());
                assert!(resources.peak_bytes <= resources.available_bytes);
            }
            assert_eq!(
                input.pixels(),
                &[SOURCE; 3],
                "input is immutable on success/refusal"
            );
            assert_eq!(resources.bank.counts(), (0, 0));
        }
    }
}

fn check_single_source_input(graph: Arc<CompiledEffectGraph>, identity: bool) {
    let extent = EffectFrameExtent::new(9, 7);
    let roi = crate::EffectPixelRoi::new(2, 1, 4, 3);
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let request = EffectTemporalExecutionRequest::new(
        1,
        EffectExecutionContinuity::Continuous,
        TimelineTime::ONE,
        extent,
        sampling,
        roi,
        mondrian_core::ExecutionCancellationToken::new(),
    )
    .with_output_frame_seed(17);
    let execution =
        PreparedEffectTemporalExecution::from_compiled(Arc::clone(&graph), &request).unwrap();
    let [demand] = execution.demands().requests() else {
        panic!("expected one exact source");
    };
    let samples = roi.width() as usize * roi.height() as usize;
    let held = std::mem::size_of::<u64>();
    let required = held + samples * std::mem::size_of_val(&SOURCE);
    let mut reference = EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(BUDGET));
    let expected = reference
        .apply_compiled_rgba_f32(
            frame(samples.try_into().unwrap()).view(),
            &graph,
            request.output_frame_seed(),
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    if identity {
        assert_eq!(expected.pixels(), vec![SOURCE; samples]);
    } else {
        assert_ne!(expected.pixels(), vec![SOURCE; samples]);
    }
    let grant = if identity { required } else { BUDGET };
    for (shared, cached, capacity, budget, expires_during_forward) in [
        (false, false, samples, required - 1, false),
        (false, false, samples, grant, false),
        (true, false, samples, BUDGET, false),
        (false, true, samples, BUDGET, false),
        (false, false, samples * 2, BUDGET, false),
        (false, false, samples, grant, true),
    ] {
        let mut pixels = Vec::with_capacity(capacity);
        pixels.resize(samples, SOURCE);
        let source =
            EffectFrameTileF32::new(demand.time(), extent, sampling, roi, 0, pixels).unwrap();
        let address = source.pixels().as_ptr();
        let retained = shared.then(|| source.clone());
        let demands = execution.demands().clone();
        let frames = if cached {
            PreparedTemporalFrameSet::prepare(
                EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([7; 32]),
                demands,
                [(*demand, source)],
            )
        } else {
            PreparedTemporalFrameSet::prepare_uncached(demands, [(*demand, source)])
        }
        .unwrap();
        let mut bank = FloatProcessorResidency::default();
        let mut resources = EffectProcessorResources {
            bank: &mut bank,
            binary_parameters: None,
            gpu_frontier_storage: None,
            retention_limits: (0, 0),
            active_bytes: 0,
            available_bytes: budget,
            peak_bytes: 0,
            refused: None,
            returned_image_bytes: None,
            active_reusable_backing: 0,
            reusable_backing_grant: 0,
            reclaim_active_backing: None,
            parallelism: std::num::NonZeroUsize::MIN,
            shared_input_base_bytes: 0,
        };
        let mut checks = 0;
        let mut checkpoint = || {
            checks += 1;
            (expires_during_forward && checks > 1)
                .then_some(EffectProcessorStopReason::DeadlineExpired)
        };
        let mut control = EffectProcessorControl::new(&mut checkpoint);
        let output = PreparedEffectProcessorInput::temporal(execution.clone(), frames, [0, 0])
            .execute(&mut resources, held, &mut control);
        if expires_during_forward {
            assert_eq!(
                output.unwrap_err(),
                EffectTemporalExecutionError::CustomProcessor(
                    EffectExecutionError::CustomProcessorStopped {
                        reason: EffectProcessorStopReason::DeadlineExpired,
                    },
                ),
            );
        } else if budget < required && !identity {
            assert!(matches!(
                output,
                Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded { .. })
            ));
        } else if budget < required {
            assert_eq!(
                output.unwrap_err(),
                EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                    required_bytes: required,
                    budget_bytes: budget,
                },
            );
        } else {
            let tile = output.unwrap();
            assert_eq!(tile.roi(), roi);
            assert_eq!(tile.frame_seed(), request.output_frame_seed());
            assert_eq!(tile.pixels(), expected.pixels());
            assert_eq!(
                tile.pixels().as_ptr() == address,
                !shared && !cached && capacity == samples
            );
            if let Some(retained) = retained {
                assert_eq!(retained.pixels(), vec![SOURCE; samples]);
                assert_eq!(retained.pixels().as_ptr(), address);
                assert_eq!(retained.frame_seed(), 0);
            }
        }
    }
}

#[test]
fn identity_input_forwards_only_owned_coverage_within_its_grant() {
    let graph = PreparedEffectProgram::prepare(&[], &[], WorkingColorSpace::LinearRec709)
        .unwrap()
        .evaluate(TimelineTime::ONE)
        .unwrap();
    check_single_source_input(graph, true);
}

#[test]
fn exposure_reuses_only_unique_uncached_exact_source_pixels() {
    let graph = compile_reference_effect_graph(&EffectRenderPlan {
        ops: vec![EffectRenderOp::ColorAdjust {
            exposure: 1.0,
            contrast: 1.0,
            saturation: 1.0,
            working_color_space: WorkingColorSpace::LinearRec709,
        }],
    })
    .unwrap();
    check_single_source_input(graph, false);
}

#[test]
fn borrowed_scalar_domain_processor_runs_each_invocation_without_cache_publication() {
    let compiled = compile_reference_effect_graph_in_domain(
        &EffectRenderPlan {
            ops: vec![EffectRenderOp::ColorAdjust {
                exposure: 0.5,
                contrast: 1.0,
                saturation: 1.0,
                working_color_space: WorkingColorSpace::LinearRec709,
            }],
        },
        EffectColorDomainContract::preserving(EffectColorDomain::DisplayEncodedRgb {
            color_space: mondrian_core::ColorSpace::Rec709,
        }),
    )
    .unwrap();
    assert!(compiled.domain_plan().requires_conversion());
    let input = frame(1);
    let mut bank = FloatProcessorResidency::default();
    let mut resources = EffectProcessorResources {
        bank: &mut bank,
        binary_parameters: None,
        gpu_frontier_storage: None,
        retention_limits: (0, 0),
        active_bytes: 0,
        available_bytes: BUDGET,
        peak_bytes: 0,
        refused: None,
        returned_image_bytes: None,
        active_reusable_backing: 0,
        reusable_backing_grant: 0,
        reclaim_active_backing: None,
        parallelism: std::num::NonZeroUsize::MIN,
        shared_input_base_bytes: 0,
    };
    assert!(
        resources
            .execute_compiled_input_f32(
                input.view(),
                &compiled,
                3,
                input.retained_bytes(),
                &mut EffectProcessorControl::uncancelled(),
            )
            .is_err(),
        "a missing domain processor cannot silently change representation"
    );
    for offset in [0.25, -0.5] {
        let mut calls = 0;
        let output = resources
            .execute_compiled_input_f32_with_domain_processor(
                input.view(),
                &compiled,
                3,
                input.retained_bytes(),
                |pixels, _| {
                    calls += 1;
                    for p in pixels {
                        p[0] += offset;
                    }
                    Ok(())
                },
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        let mut reference =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(BUDGET));
        let expected = reference
            .apply_compiled_rgba_f32_with_domain_processor(
                input.view(),
                &compiled,
                3,
                EffectDomainProcessorCacheKey::from_complete_semantic_fingerprint([7; 32]),
                |pixels, _| {
                    for p in pixels {
                        p[0] += offset;
                    }
                    Ok(())
                },
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(output.pixels(), expected.pixels());
        assert_eq!(calls, compiled.domain_plan().transitions.len());
        assert_eq!(output.sampling(), input.sampling());
        assert_eq!(output.alpha(), input.alpha());
    }
    assert_eq!(resources.bank.counts(), (0, 0));
}

#[test]
fn scalar_upstream_inherits_the_original_domain_converter_and_resident_owners() {
    let mut f = fixture_in_domain(
        false,
        2,
        EffectColorDomainContract::preserving(EffectColorDomain::DisplayEncodedRgb {
            color_space: mondrian_core::ColorSpace::Rec709,
        }),
    );
    f.facts.scalar.store(true, Ordering::SeqCst);
    let upstream = f.input.get().unwrap().evaluate(TimelineTime::new(-1, 1).unwrap()).unwrap();
    let transitions =
        f.graph.domain_plan().transitions.len() + upstream.domain_plan().transitions.len();
    assert!(upstream.domain_plan().requires_conversion());
    let thread = std::thread::current().id();
    let mut previous_owners = None;
    for offset in [0.25, -0.5] {
        let mut check = || None;
        let mut control = control(&f.facts, &mut check);
        let mut calls = 0;
        let output = f
            .session
            .apply_compiled_rgba_f32_with_domain_processor(
                frame(1).view(),
                &f.graph,
                0,
                EffectDomainProcessorCacheKey::from_complete_semantic_fingerprint([13; 32]),
                |pixels, _| {
                    assert_eq!(std::thread::current().id(), thread);
                    calls += 1;
                    for pixel in pixels {
                        pixel[0] += offset;
                    }
                    Ok(())
                },
                &mut control,
            )
            .unwrap();
        assert_eq!(
            calls, transitions,
            "nested scalar work uses the inherited callback"
        );
        let mut expected = SOURCE;
        expected[0] += offset * upstream.domain_plan().transitions.len() as f32;
        assert_eq!(output.pixels(), &[expected]);
        assert!(
            !control.resolves_domain_processor(),
            "the invocation loan has ended"
        );
        assert!(control.current_occurrence.is_none());
        let receipts = control.take_feedback().unwrap();
        let receipts = receipts.iter().collect::<Vec<_>>();
        assert_eq!(receipts[0].feedback.owner, receipts[1].feedback.owner);
        let owners = [receipts[0].feedback.owner, receipts[2].feedback.owner];
        if let Some(previous) = previous_owners {
            assert_eq!(owners, previous);
        }
        previous_owners = Some(owners);
        assert_eq!(f.session.diagnostics().processor_instances, 2);
        assert_eq!(f.session.diagnostics().cache_entries, 0);
        assert_eq!(f.session.diagnostics().generation, Some(19));
    }
    assert_eq!(f.facts.created[0].load(Ordering::SeqCst), 1);
    assert_eq!(f.facts.created[1].load(Ordering::SeqCst), 1);
    drop(f.session);
    assert_eq!(f.facts.dropped[0].load(Ordering::SeqCst), 1);
    assert_eq!(f.facts.dropped[1].load(Ordering::SeqCst), 1);
}

#[test]
fn nested_domain_failure_remains_an_input_error_and_the_same_session_recovers() {
    for callback_panics in [false, true] {
        let mut f = fixture_in_domain(
            false,
            2,
            EffectColorDomainContract::preserving(EffectColorDomain::DisplayEncodedRgb {
                color_space: mondrian_core::ColorSpace::Rec709,
            }),
        );
        f.facts.scalar.store(true, Ordering::SeqCst);
        let mut check = || None;
        let mut control = control(&f.facts, &mut check);
        let original = frame(1);
        let key = EffectDomainProcessorCacheKey::from_complete_semantic_fingerprint([17; 32]);
        let mut calls = 0;
        let error = f
            .session
            .apply_compiled_rgba_f32_with_domain_processor(
                original.view(),
                &f.graph,
                0,
                key,
                |_, _| {
                    calls += 1;
                    // The child already ran in the root graph. Refuse its nested
                    // entering conversion while its parent is waiting for input.
                    if calls > f.graph.domain_plan().transitions.len() {
                        if callback_panics {
                            panic!("owned upstream RGB callback panic");
                        }
                        return Err("upstream RGB context unavailable".into());
                    }
                    Ok(())
                },
                &mut control,
            )
            .unwrap_err();
        let EffectFloatExecutionError::CustomProcessor(EffectExecutionError::FloatInput { error }) =
            error
        else {
            panic!("nested conversion failure lost its input attribution: {error:?}");
        };
        assert!(
            matches!(*error, EffectFloatExecutionError::UnsupportedNode {
        reason: EffectFloatUnsupportedReason::ColorDomainTransitionFailed { ref reason, .. }, ..
    } if reason == if callback_panics { "RGB-domain processor panicked" } else { "upstream RGB context unavailable" })
        );
        assert_eq!(original.pixels(), &[SOURCE]);
        assert!(!control.resolves_domain_processor());
        assert!(control.current_occurrence.is_none());
        assert!(!effect_extension_runtime_status(&f.parent_key).unwrap().disabled);
        assert!(!effect_extension_runtime_status(&f.child_key).unwrap().disabled);
        assert!(control
            .take_feedback()
            .unwrap()
            .iter()
            .all(|r| r.occurrence_id() == f.child_id.into()));
        let recovered = f
            .session
            .apply_compiled_rgba_f32_with_domain_processor(
                original.view(),
                &f.graph,
                0,
                key,
                |_, _| Ok(()),
                &mut control,
            )
            .unwrap();
        assert_eq!(recovered.pixels(), &[SOURCE]);
        assert!(!control.resolves_domain_processor());
        assert_eq!(f.session.diagnostics().cache_entries, 0);
    }
}

#[test]
fn upstream_uses_same_bank_control_feedback_and_original_generation() {
    for scalar in [false, true] {
        let mut f = fixture(false, 2);
        f.facts.scalar.store(scalar, Ordering::SeqCst);
        for _ in 0..2 {
            let mut check = || None;
            let mut control = control(&f.facts, &mut check);
            let output = f
                .session
                .apply_compiled_rgba_f32(frame(1).view(), &f.graph, 0, &mut control)
                .unwrap();
            assert_eq!(output.pixels(), &[SOURCE]);
            assert!(control.current_occurrence.is_none());
            let receipts = control.take_feedback().unwrap();
            assert_eq!(
                receipts.iter().map(|r| r.occurrence_id()).collect::<Vec<_>>(),
                [f.child_id.into(), f.child_id.into(), f.parent_id.into()]
            );
            let receipts = receipts.iter().collect::<Vec<_>>();
            assert_eq!(receipts[0].feedback.owner, receipts[1].feedback.owner);
            assert_ne!(receipts[0].feedback.owner, receipts[2].feedback.owner);
            assert_eq!(f.session.diagnostics().processor_instances, 2);
            assert_eq!(f.session.diagnostics().cache_entries, 0);
            assert_eq!(f.session.diagnostics().generation, Some(19));
        }
        assert_eq!(f.facts.created[0].load(Ordering::SeqCst), 1);
        assert_eq!(f.facts.created[1].load(Ordering::SeqCst), 1);
        assert_eq!(f.facts.calls[0].load(Ordering::SeqCst), 4);
        assert_eq!(f.facts.calls[1].load(Ordering::SeqCst), 2);
        let progress = f.facts.progress.lock().unwrap();
        assert_eq!(
            progress.iter().map(|r| r.preparation.occurrence_id).collect::<Vec<_>>(),
            [
                f.child_id.into(),
                f.child_id.into(),
                f.parent_id.into(),
                f.child_id.into(),
                f.child_id.into(),
                f.parent_id.into()
            ]
        );
        drop(progress);
        drop(f.session);
        assert_eq!(f.facts.dropped[0].load(Ordering::SeqCst), 1);
        assert_eq!(f.facts.dropped[1].load(Ordering::SeqCst), 1);
        assert!(
            Arc::strong_count(&f.input) == 1,
            "no program/factory ownership cycle"
        );
    }
}

#[test]
fn nested_input_respects_parent_peak_and_retention_ceiling() {
    for scalar in [false, true] {
        for count in [0, 1, 2] {
            let mut f = fixture(false, count);
            f.facts.scalar.store(scalar, Ordering::SeqCst);
            f.session
                .apply_compiled_rgba_f32(
                    frame(1).view(),
                    &f.graph,
                    0,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap();
            assert!(f.session.diagnostics().processor_instances <= count);
            assert!(f.session.diagnostics().processor_bytes <= count * 128);
            f.facts.mode.store(1, Ordering::SeqCst);
            let original = frame(1);
            let error = f
                .session
                .apply_compiled_rgba_f32(
                    original.view(),
                    &f.graph,
                    0,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap_err();
            assert!(matches!(
                (error, scalar),
                (
                    EffectFloatExecutionError::CustomProcessor(
                        EffectExecutionError::TemporalInput { .. }
                    ),
                    false
                ) | (
                    EffectFloatExecutionError::CustomProcessor(
                        EffectExecutionError::FloatInput { .. }
                    ),
                    true
                )
            ));
            assert_eq!(original.pixels(), &[SOURCE]);
            assert_eq!(
                f.facts.calls[0].load(Ordering::SeqCst),
                3,
                "one byte short stops before upstream DSP"
            );
            assert!(!effect_extension_runtime_status(&f.parent_key).unwrap().disabled);
            assert!(!effect_extension_runtime_status(&f.child_key).unwrap().disabled);
        }
    }
}

#[test]
fn already_charged_parent_feedback_does_not_inflate_nested_working_peak() {
    for scalar in [false, true] {
        let mut f = fixture(false, 2);
        f.facts.scalar.store(scalar, Ordering::SeqCst);
        let mut small = EffectProcessorControl::uncancelled();
        f.session
            .apply_compiled_rgba_f32(frame(1).view(), &f.graph, 0, &mut small)
            .unwrap();
        let peak = f.facts.nested_peak.load(Ordering::SeqCst);
        let prior_bytes = small.feedback_retained_bytes();
        f.facts.mode.store(6, Ordering::SeqCst);
        let mut large = EffectProcessorControl::uncancelled();
        f.session
            .apply_compiled_rgba_f32(frame(1).view(), &f.graph, 0, &mut large)
            .unwrap();
        assert!(large.feedback_retained_bytes() > prior_bytes + 1023);
        assert_eq!(
            f.facts.nested_peak.load(Ordering::SeqCst),
            peak,
            "prior root feedback is already outside the nested grant; charge only new nested facts"
        );
        assert_eq!(large.take_feedback().unwrap().iter().count(), 3);
    }
}

#[test]
fn nested_fault_and_owner_stops_keep_attribution_and_publish_no_parent_feedback() {
    for scalar in [false, true] {
        for mode in [2, 3, 4] {
            let mut f = fixture(false, 2);
            f.facts.scalar.store(scalar, Ordering::SeqCst);
            f.facts.mode.store(mode, Ordering::SeqCst);
            let token = f.facts.cancel.clone();
            let mut check = || token.is_canceled().then_some(EffectProcessorStopReason::Canceled);
            let mut control = control(&f.facts, &mut check);
            let original = frame(1);
            let error = f
                .session
                .apply_compiled_rgba_f32(original.view(), &f.graph, 0, &mut control)
                .unwrap_err();
            if mode == 2 {
                assert!(matches!(
                    (error, scalar),
                    (
                        EffectFloatExecutionError::CustomProcessor(
                            EffectExecutionError::TemporalInput { .. }
                        ),
                        false
                    ) | (
                        EffectFloatExecutionError::CustomProcessor(
                            EffectExecutionError::FloatInput { .. }
                        ),
                        true
                    )
                ));
            } else {
                assert!(
                    matches!(error, EffectFloatExecutionError::Stopped { reason } if reason == if mode == 3 { EffectProcessorStopReason::Canceled } else { EffectProcessorStopReason::DeadlineExpired })
                );
            }
            assert_eq!(original.pixels(), &[SOURCE]);
            assert!(!effect_extension_runtime_status(&f.parent_key).unwrap().disabled);
            assert_eq!(
                effect_extension_runtime_status(&f.child_key).unwrap().disabled,
                mode == 2
            );
            assert!(control.current_occurrence.is_none());
            assert!(control
                .take_feedback()
                .unwrap()
                .iter()
                .all(|r| r.occurrence_id() == f.child_id.into()));
            assert_eq!(f.facts.dropped[0].load(Ordering::SeqCst), 1);
            assert_eq!(f.facts.dropped[1].load(Ordering::SeqCst), 1);
        }
    }
}

#[test]
fn upstream_pixel_work_obeys_original_control_before_publication() {
    for scalar in [false, true] {
        let mut f = fixture(true, 1);
        f.facts.scalar.store(scalar, Ordering::SeqCst);
        let facts = f.facts.clone();
        let mut after_copy_polls = 0;
        let mut check = || {
            if facts.after_source.load(Ordering::SeqCst) {
                after_copy_polls += 1;
                if after_copy_polls >= 5 {
                    return Some(EffectProcessorStopReason::DeadlineExpired);
                }
            }
            None
        };
        let mut control = control(&f.facts, &mut check);
        let original = frame(8193);
        let error = f
            .session
            .apply_compiled_rgba_f32(original.view(), &f.graph, 0, &mut control)
            .unwrap_err();
        assert!(matches!(
            error,
            EffectFloatExecutionError::Stopped {
                reason: EffectProcessorStopReason::DeadlineExpired
            }
        ));
        assert_eq!(
            control.stop_reason(),
            Some(EffectProcessorStopReason::DeadlineExpired)
        );
        assert_eq!(original.pixels(), vec![SOURCE; 8193]);
        assert!(control.take_feedback().unwrap().is_empty());
        assert_eq!(f.session.diagnostics().processor_instances, 0);
        assert!(!effect_extension_runtime_status(&f.parent_key).unwrap().disabled);
    }
}
