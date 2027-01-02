use super::*;
use crate::*;
use mondrian_core::{
    effect_data::EffectType, ExecutionCancellationToken, TimelineTime, WorkingColorSpace,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};
use std::time::{Duration, Instant};

#[test]
fn forwarded_definition_source_preserves_its_deferred_preparation() {
    struct Discover;
    impl EffectProcessorInputPreparationWork for Discover {
        fn retained_source_bytes(&self) -> usize {
            0
        }
        fn prepare(
            self: Box<Self>,
            _: &mut EffectProcessorInputPreparationContext<'_, '_>,
            _: &mut EffectProcessorControl<'_>,
        ) -> std::result::Result<PreparedEffectProcessorInput, EffectTemporalExecutionError>
        {
            panic!("this test only forwards the frozen preparation");
        }
    }
    struct Source;
    impl EffectProcessorInputService for Source {
        fn prepare_input(
            &mut self,
            _: &CompiledEffectStageBinding,
            _: EffectProcessorInputRequest,
            _: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
            _: &mut EffectProcessorControl<'_>,
        ) -> std::result::Result<PreparedEffectProcessorInput, EffectTemporalExecutionError>
        {
            panic!("forwarding must preserve the overridden plan entry");
        }
        fn prepare_input_plan(
            &mut self,
            _: &CompiledEffectStageBinding,
            _: EffectProcessorInputRequest,
            admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
            _: &mut EffectProcessorControl<'_>,
        ) -> std::result::Result<EffectProcessorInputPreparation, EffectTemporalExecutionError>
        {
            EffectProcessorInputPreparation::deferred(Discover, admit)
        }
    }
    let facts = Arc::new(Facts::default());
    let (_, graph) = program(&facts);
    let request = EffectProcessorInputRequest {
        time: time(1, 4),
        frame_extent: EffectFrameExtent::new(2, 1),
        region: EffectProcessorInputRegion::FullFrame,
        format: frame().format(),
        sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
        deadline: Instant::now() + Duration::from_secs(5),
    };
    let mut source = Source;
    let mut installed: Option<&mut dyn EffectProcessorInputService> = Some(&mut source);
    let mut forwarded = ForwardInputService(&mut installed);
    let result = forwarded
        .prepare_input_plan(
            &graph.stage_bindings()[0],
            request,
            &mut |_| Ok(()),
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    assert!(matches!(
        result,
        EffectProcessorInputPreparation::Deferred { .. }
    ));
}

#[path = "processor_input_service_tests/owned_work.rs"]
mod owned_work;
#[path = "processor_input_service_tests/source_scope.rs"]
mod source_scope;

fn time(n: i64, d: i64) -> TimelineTime {
    TimelineTime::new(n, d).unwrap()
}
#[derive(Debug, Default)]
struct Facts {
    mode: AtomicUsize,
    epoch: AtomicUsize,
    created: AtomicUsize,
    dropped: AtomicUsize,
    dsp: AtomicUsize,
    prepared_inputs: AtomicUsize,
    calls: Mutex<Vec<(usize, TimelineTime)>>,
    cancellation: ExecutionCancellationToken,
}
struct Factory {
    facts: Arc<Facts>,
    parent: bool,
}
impl std::fmt::Debug for Factory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BorrowedInputFactory")
    }
}
#[derive(Debug)]
struct Processor {
    facts: Arc<Facts>,
    parent: bool,
}
impl Drop for Processor {
    fn drop(&mut self) {
        self.facts.dropped.fetch_add(1, Ordering::SeqCst);
    }
}
impl EffectFloatProcessorFactory for Factory {
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::IDENTITY
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(128, 128)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        c: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        c.check()?;
        self.facts.created.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Processor {
            facts: self.facts.clone(),
            parent: self.parent,
        }))
    }
}
fn input_error(e: EffectTemporalExecutionError) -> EffectProcessorInvocationError {
    let e = match e {
        EffectTemporalExecutionError::CustomProcessor(e) => e,
        other => EffectExecutionError::TemporalInput { source: Box::new(other) },
    };
    EffectProcessorInvocationError::InputFailed(Box::new(e))
}
impl EffectFloatProcessorInstance for Processor {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        p: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> std::result::Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        assert!(
            control.resolves_processor_input(),
            "nested DSP must see the restored service"
        );
        // A valid processor may consume only its current image. This mode
        // isolates the static frontier grant from additional Source requests.
        if self.facts.mode.load(Ordering::SeqCst) == 7 {
            control.check()?;
            self.facts.dsp.fetch_add(1, Ordering::SeqCst);
            return Ok(None);
        }
        let current = time(p["n"].as_i64().unwrap(), p["d"].as_i64().unwrap());
        let deadline = if self.facts.mode.load(Ordering::SeqCst) == 5 {
            Instant::now()
        } else {
            Instant::now() + Duration::from_secs(30)
        };
        let resolved = resources
            .resolve_input_f32(
                EffectProcessorInputRequest {
                    time: current
                        .checked_add(if self.parent { time(1, 2) } else { time(1, 4) })
                        .unwrap(),
                    frame_extent: frame.extent(),
                    region: match self.facts.mode.load(Ordering::SeqCst) {
                        9 => EffectProcessorInputRegion::PixelBounds { min: [-2, 3], max: [-1, 4] },
                        10 => {
                            EffectProcessorInputRegion::PixelBounds { min: [-1, 3], max: [-2, 4] }
                        }
                        _ => EffectProcessorInputRegion::FullFrame,
                    },
                    format: frame.format(),
                    sampling: frame.sampling(),
                    deadline,
                },
                7,
                control,
            )
            .map_err(input_error)?;
        let Some((output, origin)) = resolved.into_image() else {
            assert_eq!(self.facts.mode.load(Ordering::SeqCst), 11);
            assert!(
                control.resolves_processor_input(),
                "absence restored the source loan"
            );
            self.facts.dsp.fetch_add(1, Ordering::SeqCst);
            return Ok(None);
        };
        assert_eq!(origin, [-2, 3]);
        assert!(control.resolves_processor_input());
        let pixels = output.try_into_pixels().unwrap();
        let mut resolved =
            EffectFloatFrame::from_pixels(frame.extent(), frame.format(), frame.sampling(), pixels)
                .unwrap();
        if !self.parent {
            for pixel in resolved.pixels_mut() {
                pixel[0] *= 2.0;
            }
        }
        self.facts.dsp.fetch_add(1, Ordering::SeqCst);
        *frame = resolved;
        Ok(None)
    }
}

fn program(facts: &Arc<Facts>) -> (PreparedEffectProgram, Arc<CompiledEffectGraph>) {
    program_with_gpu_tail(facts, false)
}

fn program_with_gpu_tail(
    facts: &Arc<Facts>,
    gpu_tail: bool,
) -> (PreparedEffectProgram, Arc<CompiledEffectGraph>) {
    program_with_options(facts, gpu_tail, false)
}

fn program_with_options(
    facts: &Arc<Facts>,
    gpu_tail: bool,
    temporal_prefix: bool,
) -> (PreparedEffectProgram, Arc<CompiledEffectGraph>) {
    let mut effects = Vec::new();
    if temporal_prefix {
        let kind = EffectType::External(format!(
            "test.scoped-input.temporal.{}",
            mondrian_core::EffectId::new()
        ));
        let offset = time(1, 8);
        register_effect_definition(
            EffectDefinition::new(
                kind.key(),
                "Finite source time",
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
        effects.push(EffectNode::new(kind));
    }
    for parent in [false, true] {
        let kind = EffectType::External(format!(
            "test.scoped-input.{}",
            mondrian_core::EffectId::new()
        ));
        register_effect_definition(
            EffectDefinition::new(
                kind.key(),
                "Scoped source",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..EffectExecutionContract::IDENTITY
            })
            .with_extension_contract(EffectExtensionContract::new("1.0"))
            .with_custom_float_processor_factory(
                Arc::new(|_, c| {
                    Ok(Some(
                        serde_json::json!({"n":c.time.numerator(),"d":c.time.denominator()}),
                    ))
                }),
                None,
                EffectCachePolicy::Deterministic,
                Arc::new(Factory { facts: facts.clone(), parent }),
            ),
        )
        .unwrap();
        effects.push(EffectNode::new(kind));
    }
    if gpu_tail {
        let mut tail = EffectNode::with_defaults(EffectType::BasicCorrection);
        tail.set_static_value_by_parameter(
            &EffectType::BasicCorrection.parameter_id("master_exposure").unwrap(),
            mondrian_core::automation::PropertyValue::Float(0.25),
        )
        .unwrap();
        effects.push(tail);
    }
    let program =
        PreparedEffectProgram::prepare(&effects, &[], WorkingColorSpace::LinearRec709).unwrap();
    let graph = program.evaluate(TimelineTime::ZERO).unwrap();
    (program, graph)
}
struct Source<'a> {
    program: &'a PreparedEffectProgram,
    facts: &'a Arc<Facts>,
}
impl EffectProcessorInputService for Source<'_> {
    fn prepare_input(
        &mut self,
        stage: &CompiledEffectStageBinding,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert!(
            !control.resolves_processor_input(),
            "source preparation cannot recursively execute DSP"
        );
        self.facts.calls.lock().unwrap().push((stage.stage_index(), request.time));
        let mode = self.facts.mode.load(Ordering::SeqCst);
        if mode == 1 {
            panic!("owned source scheduler failure");
        }
        if mode == 3 {
            admit(usize::MAX)?;
        }
        if mode == 4 {
            self.facts.cancellation.cancel();
        }
        let output_time = if mode == 6 {
            request.time.checked_add(time(1, 1)).unwrap()
        } else {
            request.time
        };
        let execution = self
            .program
            .input_for_stage(stage)
            .expect("original sealed binding")
            .prepare_execution(
                &EffectTemporalExecutionRequest::new(
                    77,
                    EffectExecutionContinuity::Continuous,
                    output_time,
                    request.frame_extent,
                    request.sampling,
                    if mode == 8 {
                        EffectPixelRoi::new(0, 0, 0, 1)
                    } else {
                        request.frame_extent.full_frame_roi()
                    },
                    self.facts.cancellation.with_deadline(request.deadline),
                ),
                |_| Ok(0),
            )?;
        if mode != 2 {
            admit(execution.demands().coverage_bytes())?;
        }
        let tiles = execution
            .demands()
            .requests()
            .iter()
            .copied()
            .map(|r| {
                let roi = if mode == 8 {
                    r.input_roi().region()
                } else {
                    request.frame_extent.full_frame_roi()
                };
                (
                    r,
                    EffectFrameTileF32::new(
                        r.time(),
                        request.frame_extent,
                        request.sampling,
                        roi,
                        0,
                        vec![
                            [
                                1.0 + r.time().to_f64() as f32
                                    + self.facts.epoch.load(Ordering::SeqCst) as f32,
                                0.0,
                                0.0,
                                1.0,
                            ];
                            usize::from(!roi.is_empty())
                        ],
                    )
                    .unwrap(),
                )
            })
            .collect::<Vec<_>>();
        let frames = PreparedTemporalFrameSet::prepare(
            EffectTemporalSourceIdentity::from_complete_semantic_fingerprint(
                [31 + self.facts.epoch.load(Ordering::SeqCst) as u8; 32],
            ),
            execution.demands().clone(),
            tiles,
        )
        .unwrap();
        self.facts.prepared_inputs.fetch_add(1, Ordering::SeqCst);
        Ok(PreparedEffectProcessorInput::temporal(
            execution,
            frames,
            [-2, 3],
        ))
    }
}
fn frame() -> EffectFloatFrame {
    EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(1, 1),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        ),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        vec![[0.25, 0.0, 0.0, 1.0]],
    )
    .unwrap()
}

#[derive(Clone, Copy, Debug)]
enum AbsenceOutcome {
    Proven,
    WrongTime,
    Failed,
    Panicked,
    Canceled,
}

struct AbsentSource<'a> {
    program: &'a PreparedEffectProgram,
    facts: &'a Arc<Facts>,
    outcome: AbsenceOutcome,
}

impl EffectProcessorInputService for AbsentSource<'_> {
    fn prepare_input(
        &mut self,
        stage: &CompiledEffectStageBinding,
        request: EffectProcessorInputRequest,
        _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert!(self.program.input_for_stage(stage).is_some());
        assert!(!control.resolves_processor_input());
        self.facts.calls.lock().unwrap().push((stage.stage_index(), request.time));
        match self.outcome {
            AbsenceOutcome::Failed => return Err(unavailable("original source failed")),
            AbsenceOutcome::Panicked => panic!("original source panicked"),
            AbsenceOutcome::Canceled => self.facts.cancellation.cancel(),
            _ => {}
        }
        Ok(PreparedEffectProcessorInput::Absent {
            time: if matches!(self.outcome, AbsenceOutcome::WrongTime) {
                request.time.checked_add(TimelineTime::ONE).unwrap()
            } else {
                request.time
            },
            representation: None,
        })
    }
}

#[test]
fn proven_absence_restores_the_original_service_without_image_work_or_cache() {
    let facts = Arc::new(Facts::default());
    facts.mode.store(11, Ordering::SeqCst); // The waiting provider accepts explicit absence.
    let (program, graph) = program(&facts);
    let mut source = AbsentSource {
        program: &program,
        facts: &facts,
        outcome: AbsenceOutcome::Proven,
    };
    let mut control = EffectProcessorControl::uncancelled().with_input_service(&mut source);
    let mut session = session();
    let input = frame();
    for _ in 0..2 {
        let output =
            session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control).unwrap();
        assert_eq!(output.pixels(), input.pixels());
        assert_eq!(session.diagnostics().cache_entries, 0);
        assert!(control.input_service.is_some());
        assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
        assert_eq!(control.deadline(), None);
    }
    assert_eq!(facts.prepared_inputs.load(Ordering::SeqCst), 0);
    assert_eq!(
        facts.dsp.load(Ordering::SeqCst),
        4,
        "only the two waiting providers per call"
    );
    assert_eq!(
        facts.created.load(Ordering::SeqCst),
        2,
        "original bank instances reused"
    );
    assert_eq!(facts.calls.lock().unwrap().len(), 4);
}

#[test]
fn absence_cannot_hide_bad_time_source_failure_panic_or_owner_stop() {
    for outcome in [
        AbsenceOutcome::WrongTime,
        AbsenceOutcome::Failed,
        AbsenceOutcome::Panicked,
        AbsenceOutcome::Canceled,
    ] {
        let facts = Arc::new(Facts::default());
        facts.mode.store(11, Ordering::SeqCst);
        let (program, graph) = program(&facts);
        let mut source = AbsentSource { program: &program, facts: &facts, outcome };
        let mut checkpoint =
            || facts.cancellation.is_canceled().then_some(EffectProcessorStopReason::Canceled);
        let mut control =
            EffectProcessorControl::new(&mut checkpoint).with_input_service(&mut source);
        let mut session = session();
        let result = session.apply_compiled_rgba_f32(frame().view(), &graph, 0, &mut control);
        assert!(result.is_err(), "{outcome:?}");
        assert_eq!(facts.dsp.load(Ordering::SeqCst), 0);
        assert_eq!(facts.prepared_inputs.load(Ordering::SeqCst), 0);
        assert!(control.input_service.is_some());
        assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
        assert_eq!(control.deadline(), None);
        if matches!(outcome, AbsenceOutcome::Canceled) {
            assert_eq!(
                control.stop_reason(),
                Some(EffectProcessorStopReason::Canceled)
            );
        } else {
            assert_eq!(control.stop_reason(), None);
            let mut available = Source { program: &program, facts: &facts };
            facts.mode.store(0, Ordering::SeqCst);
            let output = control
                .with_borrowed_input_service(&mut available, |control| {
                    session.apply_compiled_rgba_f32(frame().view(), &graph, 0, control)
                })
                .expect("the same bank remains usable after an input refusal");
            assert_eq!(output.pixels()[0][0], 3.5);
        }
    }
}
fn session() -> EffectExecutionSession {
    let mut config = EffectExecutionSessionConfig::uncached(64 * 1024);
    config.max_cache_entries = 8;
    config.max_cache_bytes = 64 * 1024;
    config.max_processor_instances = 2;
    config.max_processor_bytes = 256;
    let mut session = EffectExecutionSession::new(config);
    session.bind_generation(77);
    session
}

#[test]
fn borrowed_service_reenters_original_bank_and_restores_the_current_node() {
    let facts = Arc::new(Facts::default());
    let (program, graph) = program(&facts);
    let mut source = Source { program: &program, facts: &facts };
    let mut checkpoint = || None;
    let mut control = EffectProcessorControl::new(&mut checkpoint).with_input_service(&mut source);
    let mut session = session();
    let input = frame();
    for epoch in 0..3 {
        facts.epoch.store(epoch, Ordering::SeqCst);
        let output =
            session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control).unwrap();
        assert_eq!(
            output.pixels(),
            &[[3.5 + 2.0 * epoch as f32, 0.0, 0.0, 1.0]]
        );
        assert_eq!(
            session.diagnostics().cache_entries,
            0,
            "no input-only output identity can cover dynamic Source dependencies"
        );
        assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
        assert!(control.input_service.is_some());
        assert_eq!(control.deadline(), None);
        assert_eq!(session.diagnostics().generation, Some(77));
    }
    assert_eq!(
        facts.created.load(Ordering::SeqCst),
        2,
        "same original resident instances"
    );
    assert_eq!(facts.dsp.load(Ordering::SeqCst), 9);
    assert_eq!(
        *facts.calls.lock().unwrap(),
        [(0, time(1, 4)), (1, time(1, 2)), (0, time(3, 4))].repeat(3)
    );
    assert_eq!(input.pixels()[0][0], 0.25, "root input stays immutable");
    drop(session);
    assert_eq!(facts.dropped.load(Ordering::SeqCst), 2);
}

#[test]
fn source_panic_missing_admission_bad_time_and_budget_refusal_do_not_poison_the_provider() {
    for mode in [1, 2, 3, 6] {
        let facts = Arc::new(Facts::default());
        facts.mode.store(mode, Ordering::SeqCst);
        let (program, graph) = program(&facts);
        let mut source = Source { program: &program, facts: &facts };
        let mut checkpoint = || None;
        let mut control =
            EffectProcessorControl::new(&mut checkpoint).with_input_service(&mut source);
        let mut session = session();
        let input = frame();
        assert!(session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control).is_err());
        assert_eq!(facts.dsp.load(Ordering::SeqCst), 0);
        assert_eq!(control.stop_reason(), None);
        assert!(
            control.input_binding.is_none()
                && control.current_occurrence.is_none()
                && control.input_service.is_some()
        );
        assert_eq!(control.deadline(), None);
        facts.mode.store(0, Ordering::SeqCst);
        let output = session
            .apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control)
            .expect("same provider remains usable");
        assert_eq!(output.pixels()[0][0], 3.5);
    }
}

#[test]
fn partial_source_cannot_satisfy_a_full_input_demand_or_fault_the_waiting_processor() {
    let facts = Arc::new(Facts::default());
    facts.mode.store(8, Ordering::SeqCst);
    let (program, graph) = program(&facts);
    let mut source = Source { program: &program, facts: &facts };
    let mut control = EffectProcessorControl::uncancelled().with_input_service(&mut source);
    let mut session = session();
    let input = frame();
    let result = session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control);
    assert_eq!(
        facts.prepared_inputs.load(Ordering::SeqCst),
        1,
        "the malformed projection must reach the consumer, not fail fixture preparation"
    );
    assert!(
        matches!(
            result,
            Err(EffectFloatExecutionError::CustomProcessor(
                EffectExecutionError::InputUnavailable { .. }
            ))
        ),
        "a changed input region must be an upstream refusal, not a processor panic: {result:?}"
    );
    assert_eq!(facts.dsp.load(Ordering::SeqCst), 0);
    assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
    assert!(control.input_service.is_some());
    assert_eq!(control.deadline(), None);
    facts.mode.store(0, Ordering::SeqCst);
    let output = session
        .apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control)
        .expect("the same source service and waiting definition remain usable");
    assert_eq!(output.pixels(), &[[3.5, 0.0, 0.0, 1.0]]);
}

#[test]
fn image_plane_region_reenters_the_original_bank_with_its_actual_source_origin() {
    let facts = Arc::new(Facts::default());
    facts.mode.store(9, Ordering::SeqCst);
    let (program, graph) = program(&facts);
    let mut source = Source { program: &program, facts: &facts };
    let mut control = EffectProcessorControl::uncancelled().with_input_service(&mut source);
    let mut session = session();
    let input = frame();
    let output = session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control).unwrap();
    assert_eq!(output.pixels(), &[[3.5, 0.0, 0.0, 1.0]]);
    assert_eq!(facts.prepared_inputs.load(Ordering::SeqCst), 3);
    assert_eq!(facts.created.load(Ordering::SeqCst), 2);
    assert_eq!(facts.dsp.load(Ordering::SeqCst), 3);
    assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
    assert!(control.input_service.is_some());
    assert_eq!(control.deadline(), None);
    assert_eq!(session.diagnostics().cache_entries, 0);
    assert_eq!(input.pixels(), &[[0.25, 0.0, 0.0, 1.0]]);
}

#[test]
fn reversed_input_region_refuses_before_source_admission_and_preserves_its_service() {
    let facts = Arc::new(Facts::default());
    facts.mode.store(10, Ordering::SeqCst);
    let (program, graph) = program(&facts);
    let mut source = Source { program: &program, facts: &facts };
    let mut control = EffectProcessorControl::uncancelled().with_input_service(&mut source);
    let mut session = session();
    let input = frame();
    let result = session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control);
    assert!(matches!(
        result,
        Err(EffectFloatExecutionError::CustomProcessor(
            EffectExecutionError::InputUnavailable { .. }
        ))
    ));
    assert_eq!(facts.prepared_inputs.load(Ordering::SeqCst), 0);
    assert!(facts.calls.lock().unwrap().is_empty());
    assert_eq!(facts.dsp.load(Ordering::SeqCst), 0);
    assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
    assert!(control.input_service.is_some());
    facts.mode.store(0, Ordering::SeqCst);
    let output = session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control).unwrap();
    assert_eq!(output.pixels(), &[[3.5, 0.0, 0.0, 1.0]]);
}

#[test]
fn input_region_intersects_the_actual_image_plane_without_early_canvas_clamping() {
    use EffectProcessorInputRegion::{FullFrame, PixelBounds};
    let extent = EffectFrameExtent::new(8, 5);
    let origin = [-7, 11];
    for (region, expected) in [
        (FullFrame, EffectPixelRoi::new(0, 0, 8, 5)),
        (
            PixelBounds { min: [-5, 12], max: [-2, 14] },
            EffectPixelRoi::new(2, 1, 3, 2),
        ),
        (
            PixelBounds { min: [-9, 9], max: [-4, 13] },
            EffectPixelRoi::new(0, 0, 3, 2),
        ),
        (
            PixelBounds { min: [2, 12], max: [5, 14] },
            EffectPixelRoi::new(8, 1, 0, 2),
        ),
        (
            PixelBounds { min: [-5, 12], max: [-5, 14] },
            EffectPixelRoi::new(2, 1, 0, 2),
        ),
        (
            PixelBounds { min: [i32::MIN; 2], max: [i32::MAX; 2] },
            extent.full_frame_roi(),
        ),
    ] {
        assert_eq!(region.pixel_roi(extent, origin).unwrap(), expected);
    }
    let wide = EffectFrameExtent::new(u32::MAX, 1);
    assert_eq!(
        PixelBounds { min: [i32::MIN, 0], max: [i32::MAX, 1] }
            .pixel_roi(wide, [i32::MIN, 0])
            .unwrap(),
        wide.full_frame_roi()
    );
    for region in [
        PixelBounds { min: [1, 0], max: [0, 1] },
        PixelBounds { min: [0, 1], max: [1, 0] },
    ] {
        assert!(matches!(
            region.pixel_roi(extent, origin),
            Err(EffectTemporalExecutionError::CustomProcessor(
                EffectExecutionError::InputUnavailable { .. }
            ))
        ));
    }
}

fn prepared_root(
    program: &PreparedEffectProgram,
    session: &mut EffectExecutionSession,
) -> (PreparedEffectTemporalExecution, PreparedTemporalFrameSet) {
    let input = frame();
    let request = EffectTemporalExecutionRequest::new(
        77,
        EffectExecutionContinuity::Continuous,
        TimelineTime::ZERO,
        input.extent(),
        input.sampling(),
        input.extent().full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let execution = session.prepare_temporal_frame_execution(program, &request, |_| Ok(0)).unwrap();
    let tiles = execution
        .demands()
        .requests()
        .iter()
        .copied()
        .map(|r| {
            (
                r,
                EffectFrameTileF32::new(
                    r.time(),
                    input.extent(),
                    input.sampling(),
                    r.input_roi().region(),
                    0,
                    input.pixels().to_vec(),
                )
                .unwrap(),
            )
        })
        .collect::<Vec<_>>();
    let frames = PreparedTemporalFrameSet::prepare(
        EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([42; 32]),
        execution.demands().clone(),
        tiles,
    )
    .unwrap();
    (execution, frames)
}

#[test]
fn preplanned_temporal_borrows_caller_service_bank_deadline_feedback_and_cache_policy() {
    let facts = Arc::new(Facts::default());
    let (program, _) = program_with_options(&facts, false, true);
    let mut session = session();
    let (execution, mut frames) = prepared_root(&program, &mut session);
    let mut source = Source { program: &program, facts: &facts };
    let checks = AtomicUsize::new(0);
    let mut checkpoint = || {
        checks.fetch_add(1, Ordering::SeqCst);
        None
    };
    let mut control = EffectProcessorControl::new(&mut checkpoint).with_input_service(&mut source);
    let deadline = Instant::now() + Duration::from_secs(60);
    control.bind_observation(EffectProcessorObservation { sink: None, deadline: Some(deadline) });
    let prior = prior_feedback();
    control.feedback.push(prior.clone());
    for epoch in 0..3 {
        facts.epoch.store(epoch, Ordering::SeqCst);
        let output = session
            .execute_prepared_temporal_f32_with_control(&execution, &mut frames, &mut control)
            .unwrap();
        assert_eq!(
            output.tile().pixels(),
            &[[3.5625 + 2.0 * epoch as f32, 0.0, 0.0, 1.0]]
        );
        assert_eq!(session.diagnostics().cache_entries, 0);
        assert_eq!(session.diagnostics().generation, Some(77));
        assert_eq!(
            control.deadline(),
            Some(deadline),
            "shorter nested deadline is restored"
        );
        assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
        assert!(control.input_service.is_some());
    }
    let receipts = control.take_feedback().unwrap();
    assert_eq!(receipts.iter().collect::<Vec<_>>(), vec![&prior]);
    assert!(
        checks.load(Ordering::SeqCst) > 0,
        "original caller checkpoints executed"
    );
    assert_eq!(facts.created.load(Ordering::SeqCst), 2);
    assert_eq!(facts.dsp.load(Ordering::SeqCst), 9);
    assert_eq!(
        *facts.calls.lock().unwrap(),
        [(1, time(1, 4)), (2, time(1, 2)), (1, time(3, 4))].repeat(3)
    );
    drop(session);
    assert_eq!(facts.dropped.load(Ordering::SeqCst), 2);
}

#[test]
fn preplanned_temporal_retains_caller_stop_reason_and_restores_service_after_input_stop() {
    for mode in [4, 5] {
        let facts = Arc::new(Facts::default());
        facts.mode.store(mode, Ordering::SeqCst);
        let (program, _) = program_with_options(&facts, false, true);
        let mut session = session();
        let (execution, mut frames) = prepared_root(&program, &mut session);
        let mut source = Source { program: &program, facts: &facts };
        let mut checkpoint =
            || facts.cancellation.is_canceled().then_some(EffectProcessorStopReason::Canceled);
        let mut control =
            EffectProcessorControl::new(&mut checkpoint).with_input_service(&mut source);
        let prior = prior_feedback();
        control.feedback.push(prior.clone());
        assert!(session
            .execute_prepared_temporal_f32_with_control(&execution, &mut frames, &mut control)
            .is_err());
        assert_eq!(
            control.stop_reason(),
            Some(if mode == 4 {
                EffectProcessorStopReason::Canceled
            } else {
                EffectProcessorStopReason::DeadlineExpired
            })
        );
        assert_eq!(facts.dsp.load(Ordering::SeqCst), 0);
        assert_eq!(facts.calls.lock().unwrap().len(), usize::from(mode == 4));
        assert!(control.input_service.is_some());
        assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
        assert_eq!(control.deadline(), None);
        assert_eq!(
            control.take_feedback().unwrap().iter().collect::<Vec<_>>(),
            vec![&prior]
        );
        assert_eq!(session.diagnostics().cache_entries, 0);
    }
}

#[test]
fn input_deadline_and_original_cancellation_remain_sticky_without_renewing_the_owner() {
    for mode in [4, 5] {
        let facts = Arc::new(Facts::default());
        facts.mode.store(mode, Ordering::SeqCst);
        let (program, graph) = program(&facts);
        let mut source = Source { program: &program, facts: &facts };
        let mut checkpoint =
            || facts.cancellation.is_canceled().then_some(EffectProcessorStopReason::Canceled);
        let mut control =
            EffectProcessorControl::new(&mut checkpoint).with_input_service(&mut source);
        let mut session = session();
        let input = frame();
        assert!(session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control).is_err());
        assert_eq!(
            control.stop_reason(),
            Some(if mode == 4 {
                EffectProcessorStopReason::Canceled
            } else {
                EffectProcessorStopReason::DeadlineExpired
            })
        );
        assert_eq!(facts.dsp.load(Ordering::SeqCst), 0);
        assert_eq!(
            facts.calls.lock().unwrap().len(),
            if mode == 4 { 1 } else { 0 }
        );
        assert!(
            control.input_service.is_some()
                && control.input_binding.is_none()
                && control.current_occurrence.is_none()
        );
        assert_eq!(
            control.deadline(),
            None,
            "restore the owner's absolute observation value"
        );
    }
}

fn mixed_work(graph: Arc<CompiledEffectGraph>) -> PreparedHeterogeneousEffectWork {
    let cpu = EffectExecutionLaneId::new(1);
    let gpu = EffectExecutionLaneId::new(2);
    let environment = EffectExecutionEnvironment::new(
        Arc::from([
            EffectExecutionLane::new(
                cpu,
                EffectProcessingBackend::Cpu,
                EffectWorkingPrecisions::FLOAT32,
                10,
            ),
            EffectExecutionLane::new(
                gpu,
                EffectProcessingBackend::Gpu,
                EffectWorkingPrecisions::FLOAT32,
                1,
            ),
        ]),
        Arc::from([EffectExecutionTransfer::new(
            cpu,
            EffectWorkingPrecision::Float32,
            gpu,
            EffectWorkingPrecision::Float32,
            2,
        )]),
    )
    .unwrap();
    let format = frame().format();
    let request = EffectGraphExecutionRequest::new(
        EffectFrameExtent::new(1, 1),
        EffectValueResidency::new(cpu, format),
        EffectValueResidency::new(gpu, format),
        EffectGraphExecutionBudget::new(1024 * 1024, 1024 * 1024, 2 * 1024 * 1024, 128, 256),
    );
    let work = PreparedHeterogeneousEffectWork::prepare(graph, &environment, request).unwrap();
    assert_eq!(work.cpu_nodes().len(), 2);
    assert_eq!(work.gpu_suffix().node_ids().len(), 1);
    work
}

#[test]
fn heterogeneous_prefix_preserves_borrowed_service_and_original_bank() {
    let facts = Arc::new(Facts::default());
    let (program, graph) = program_with_gpu_tail(&facts, true);
    let work = mixed_work(graph);
    let mut source = Source { program: &program, facts: &facts };
    let mut checkpoint = || None;
    let mut control = EffectProcessorControl::new(&mut checkpoint).with_input_service(&mut source);
    let mut session = session();
    for epoch in 0..3 {
        facts.epoch.store(epoch, Ordering::SeqCst);
        let input = frame();
        let output = work
            .execute_cpu_prefix_with_control(
                &mut session,
                77,
                input.view(),
                0,
                WorkingColorSpace::LinearRec709,
                &mut control,
            )
            .unwrap();
        assert_eq!(
            output.boundary_values()[0].cpu_frame().unwrap().pixels(),
            &[[3.5 + 2.0 * epoch as f32, 0.0, 0.0, 1.0]]
        );
        assert_eq!(output.evidence().completed_cpu_nodes(), work.cpu_nodes());
        assert!(output.processor_feedback().next().is_none());
        assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
        assert!(control.input_service.is_some());
        assert_eq!(control.deadline(), None);
        assert_eq!(session.diagnostics().generation, Some(77));
        assert_eq!(session.diagnostics().cache_entries, 0);
    }
    assert_eq!(facts.created.load(Ordering::SeqCst), 2);
    assert_eq!(facts.dsp.load(Ordering::SeqCst), 9);
    assert_eq!(
        *facts.calls.lock().unwrap(),
        [(0, time(1, 4)), (1, time(1, 2)), (0, time(3, 4))].repeat(3)
    );
    drop(session);
    assert_eq!(facts.dropped.load(Ordering::SeqCst), 2);
}

#[test]
fn heterogeneous_input_failures_restore_scope_and_original_stop_reason() {
    for mode in [1, 2, 3, 4, 5, 6] {
        let facts = Arc::new(Facts::default());
        facts.mode.store(mode, Ordering::SeqCst);
        let (program, graph) = program_with_gpu_tail(&facts, true);
        let work = mixed_work(graph);
        let mut source = Source { program: &program, facts: &facts };
        let mut checkpoint =
            || facts.cancellation.is_canceled().then_some(EffectProcessorStopReason::Canceled);
        let mut control =
            EffectProcessorControl::new(&mut checkpoint).with_input_service(&mut source);
        let mut session = session();
        let input = frame();
        let result = work.execute_cpu_prefix_with_control(
            &mut session,
            77,
            input.view(),
            0,
            WorkingColorSpace::LinearRec709,
            &mut control,
        );
        assert!(result.is_err());
        assert_eq!(facts.dsp.load(Ordering::SeqCst), 0);
        assert!(
            control.input_binding.is_none()
                && control.current_occurrence.is_none()
                && control.input_service.is_some()
        );
        assert_eq!(control.deadline(), None);
        assert_eq!(control.feedback_count(), 0);
        if matches!(mode, 4 | 5) {
            let reason = if mode == 4 {
                HeterogeneousCpuExecutionStopReason::Canceled
            } else {
                HeterogeneousCpuExecutionStopReason::DeadlineExpired
            };
            assert!(
                matches!(result, Err(PreparedHeterogeneousEffectWorkError::ExecutionStopped { generation:77, reason:r }) if r==reason)
            );
            assert_eq!(
                control.stop_reason(),
                Some(if mode == 4 {
                    EffectProcessorStopReason::Canceled
                } else {
                    EffectProcessorStopReason::DeadlineExpired
                })
            );
        } else {
            assert_eq!(control.stop_reason(), None);
            facts.mode.store(0, Ordering::SeqCst);
            let output = work
                .execute_cpu_prefix_with_control(
                    &mut session,
                    77,
                    input.view(),
                    0,
                    WorkingColorSpace::LinearRec709,
                    &mut control,
                )
                .expect("same provider recovers without quarantine or DSP replay");
            assert_eq!(
                output.boundary_values()[0].cpu_frame().unwrap().pixels()[0][0],
                3.5
            );
        }
    }
}

fn prior_feedback() -> EffectProcessorFeedbackReceipt {
    let effect_id = mondrian_core::EffectId::new();
    EffectProcessorFeedbackReceipt {
        preparation: EffectFloatProcessorPreparation {
            occurrence_id: effect_id.into(),
            width: 1,
            height: 1,
            format: frame().format(),
            project_geometry: None,
            input_role: EffectFloatProcessorInputRole::SingleImage,
        },
        provider_revision: 19,
        frame_output: crate::EffectProcessorFrameOutput::Raster,
        retention: EffectProcessorRetention::Evicted,
        feedback: EffectProcessorFeedback {
            owner: mondrian_core::EffectProcessorOwnerId::new(),
            origin: EffectProcessorExecutionOrigin::InProcess,
            snapshot: EffectProcessorFeedbackSnapshot::new(
                19,
                1,
                1,
                Some(
                    EffectProcessorNotice::new(
                        EffectProcessorNoticeKind::Warning,
                        "caller-owned earlier receipt".into(),
                        "prior".into(),
                    )
                    .unwrap(),
                ),
                None,
                Vec::new(),
            )
            .unwrap(),
        },
    }
}

#[test]
fn heterogeneous_prefix_preserves_caller_feedback_at_the_static_frontier_grant() {
    for short in [true, false] {
        let facts = Arc::new(Facts::default());
        facts.mode.store(7, Ordering::SeqCst);
        let (program, graph) = program_with_gpu_tail(&facts, true);
        let work = mixed_work(graph);
        let mut source = Source { program: &program, facts: &facts };
        let mut checkpoint = || None;
        let mut control =
            EffectProcessorControl::new(&mut checkpoint).with_input_service(&mut source);
        let prior = prior_feedback();
        control.feedback.push(prior.clone());
        let owned = control.feedback_retained_bytes() - control.feedback_slot_bytes();
        assert!(owned > 0);
        let mut config = EffectExecutionSessionConfig::uncached(
            work.cpu_required_working_bytes() + owned - usize::from(short),
        );
        config.max_processor_instances = 2;
        config.max_processor_bytes = 256;
        let mut session = EffectExecutionSession::new(config);
        session.bind_generation(77);
        let input = frame();
        let result = work.execute_cpu_prefix_with_control(
            &mut session,
            77,
            input.view(),
            0,
            WorkingColorSpace::LinearRec709,
            &mut control,
        );
        if short {
            assert!(matches!(
                result,
                Err(PreparedHeterogeneousEffectWorkError::WorkingBudgetExceeded { .. })
            ));
            assert_eq!(facts.created.load(Ordering::SeqCst), 0);
            assert!(facts.calls.lock().unwrap().is_empty());
        } else {
            let output = result.expect("admitted static caller backing uses the same ledger once");
            assert_eq!(
                output.boundary_values()[0].cpu_frame().unwrap().pixels()[0][0],
                0.25
            );
            assert!(output.processor_feedback().next().is_none());
            assert_eq!(facts.dsp.load(Ordering::SeqCst), 2);
            assert!(facts.calls.lock().unwrap().is_empty());
        }
        let receipts = control.take_feedback().unwrap();
        assert_eq!(receipts.iter().collect::<Vec<_>>(), vec![&prior]);
    }
}

#[test]
fn scoped_input_loan_uses_one_bank_and_restores_outer_source_and_facts() {
    let facts = Arc::new(Facts::default());
    let alternate = Arc::new(Facts::default());
    alternate.epoch.store(10, Ordering::SeqCst);
    let (program, graph) = program(&facts);
    let mut outer = Source { program: &program, facts: &facts };
    let mut inner = Source { program: &program, facts: &alternate };
    let mut checkpoint = || None;
    let mut control = EffectProcessorControl::new(&mut checkpoint).with_input_service(&mut outer);
    let deadline = Instant::now() + Duration::from_secs(60);
    control.bind_observation(EffectProcessorObservation { sink: None, deadline: Some(deadline) });
    let prior = prior_feedback();
    control.feedback.push(prior.clone());
    let mut session = session();
    let input = frame();
    let first = session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control).unwrap();
    assert_eq!(first.pixels()[0][0], 3.5);
    let second = control.with_borrowed_input_service(&mut inner, |borrowed| {
        assert_eq!(borrowed.deadline(), Some(deadline));
        assert_eq!(borrowed.feedback, vec![prior.clone()]);
        let value = session.apply_compiled_rgba_f32(input.view(), &graph, 0, borrowed).unwrap();
        // Context changes inside the lexical loan cannot replace its caller.
        borrowed.bind_observation(EffectProcessorObservation { sink: None, deadline: None });
        let node = graph.stage_bindings()[0].emitted_nodes()[0];
        let pinned = borrowed.input_stage_for(&graph, node).unwrap();
        assert!(std::ptr::eq(
            pinned.clone().binding(),
            graph.processor_input_stage(node).unwrap()
        ));
        borrowed.input_binding = Some(ProcessorInputBinding::Definition(pinned));
        borrowed.current_occurrence = Some((prior.preparation, prior.provider_revision));
        value
    });
    assert_eq!(second.pixels()[0][0], 23.5);
    assert_eq!(control.deadline(), Some(deadline));
    assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
    let last = session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control).unwrap();
    assert_eq!(last.pixels()[0][0], 3.5);
    assert_eq!(
        facts.created.load(Ordering::SeqCst),
        2,
        "same resident bank across source loans"
    );
    assert_eq!(
        facts.dsp.load(Ordering::SeqCst),
        9,
        "no processor replay outside its actual request"
    );
    assert_eq!(alternate.calls.lock().unwrap().len(), 3);
    assert_eq!(facts.calls.lock().unwrap().len(), 6);
    assert_eq!(
        control.take_feedback().unwrap().iter().collect::<Vec<_>>(),
        vec![&prior]
    );
}

#[test]
fn scoped_input_loan_restores_feedback_on_unwind_and_preserves_sticky_stop() {
    let facts = Arc::new(Facts::default());
    let (program, _) = program(&facts);
    let mut outer = Source { program: &program, facts: &facts };
    let mut inner = Source { program: &program, facts: &facts };
    let mut checkpoint = || Some(EffectProcessorStopReason::Canceled);
    let mut control = EffectProcessorControl::new(&mut checkpoint).with_input_service(&mut outer);
    let prior = prior_feedback();
    control.feedback.push(prior.clone());
    let planned = control.planned_feedback_bytes;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        control.with_borrowed_input_service(&mut inner, |borrowed| {
            assert_eq!(
                borrowed.checkpoint(),
                Err(EffectProcessorStopReason::Canceled)
            );
            borrowed.planned_feedback_bytes += 17;
            panic!("unwind the borrowed graph scope");
        });
    }));
    assert!(result.is_err());
    assert!(control.input_service.is_some());
    assert_eq!(control.planned_feedback_bytes, planned + 17);
    assert_eq!(
        control.checkpoint(),
        Err(EffectProcessorStopReason::Canceled)
    );
    assert_eq!(
        control.take_feedback().unwrap().iter().collect::<Vec<_>>(),
        vec![&prior]
    );
}

fn domain_transition() -> EffectDomainTransition {
    compile_reference_effect_graph_in_domain(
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
    .unwrap()
    .domain_plan()
    .transitions[0]
}

#[test]
fn source_and_domain_loans_compose_in_either_order_on_the_original_bank() {
    for source_first in [false, true] {
        let facts = Arc::new(Facts::default());
        let alternate = Arc::new(Facts::default());
        alternate.epoch.store(10, Ordering::SeqCst);
        let (program, graph) = program(&facts);
        let mut outer_source = Source { program: &program, facts: &facts };
        let mut inner_source = Source { program: &program, facts: &alternate };
        let mut control =
            EffectProcessorControl::uncancelled().with_input_service(&mut outer_source);
        let mut session = session();
        let input = frame();
        let transition = domain_transition();
        let mut outer_converter = |pixels: &mut [[f32; 4]], _| {
            pixels[0][0] += 1.0;
            Ok(())
        };
        let mut inner_converter = |pixels: &mut [[f32; 4]], _| {
            pixels[0][0] += 2.0;
            Ok(())
        };
        control.with_borrowed_domain_processor(&mut outer_converter, |outer| {
            let mut execute = |borrowed: &mut EffectProcessorControl<'_>| {
                let mut pixel = [[0.0; 4]];
                borrowed.process_domain_transition(&mut pixel, transition).unwrap().unwrap();
                assert_eq!(pixel[0][0], 2.0);
                session.apply_compiled_rgba_f32(input.view(), &graph, 0, borrowed).unwrap()
            };
            let output = if source_first {
                outer.with_borrowed_input_service(&mut inner_source, |with_source| {
                    with_source.with_borrowed_domain_processor(&mut inner_converter, &mut execute)
                })
            } else {
                outer.with_borrowed_domain_processor(&mut inner_converter, |with_domain| {
                    with_domain.with_borrowed_input_service(&mut inner_source, &mut execute)
                })
            };
            assert_eq!(output.pixels()[0][0], 23.5);
            let mut pixel = [[0.0; 4]];
            outer.process_domain_transition(&mut pixel, transition).unwrap().unwrap();
            assert_eq!(pixel[0][0], 1.0, "outer converter restored");
            let output = session.apply_compiled_rgba_f32(input.view(), &graph, 0, outer).unwrap();
            assert_eq!(output.pixels()[0][0], 3.5, "outer source restored");
        });
        assert!(!control.resolves_domain_processor());
        assert!(control.uses_input_service());
        assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
        assert_eq!(facts.created.load(Ordering::SeqCst), 2, "one original bank");
        assert_eq!(alternate.calls.lock().unwrap().len(), 3);
        assert_eq!(facts.calls.lock().unwrap().len(), 3);
        assert_eq!(session.diagnostics().cache_entries, 0);
        assert_eq!(session.diagnostics().generation, Some(77));
    }
}

#[test]
fn domain_loan_restores_context_feedback_and_converter_on_error_unwind_and_stop() {
    for unwind in [false, true] {
        let facts = Arc::new(Facts::default());
        let (program, graph) = program(&facts);
        let mut source = Source { program: &program, facts: &facts };
        let mut check = || Some(EffectProcessorStopReason::Canceled);
        let mut control = EffectProcessorControl::new(&mut check).with_input_service(&mut source);
        let deadline = Instant::now() + Duration::from_secs(30);
        control
            .bind_observation(EffectProcessorObservation { sink: None, deadline: Some(deadline) });
        let prior = prior_feedback();
        control.feedback.push(prior.clone());
        let planned = control.planned_feedback_bytes;
        let transition = domain_transition();
        let mut outer = |_: &mut [[f32; 4]], _| Ok(());
        control.with_borrowed_domain_processor(&mut outer, |owner| {
            let mut failing = |_: &mut [[f32; 4]], _| Err("owned converter failure".into());
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                owner.with_borrowed_domain_processor(&mut failing, |borrowed| {
                    assert_eq!(borrowed.deadline(), Some(deadline));
                    assert_eq!(borrowed.feedback, vec![prior.clone()]);
                    assert_eq!(
                        borrowed.process_domain_transition(&mut [], transition),
                        Some(Err("owned converter failure".into()))
                    );
                    borrowed.bind_observation(EffectProcessorObservation {
                        sink: None,
                        deadline: None,
                    });
                    borrowed.current_occurrence =
                        Some((prior.preparation, prior.provider_revision));
                    borrowed.input_binding = Some(ProcessorInputBinding::Definition(
                        graph
                            .pin_processor_input_stage(graph.stage_bindings()[0].emitted_nodes()[0])
                            .unwrap(),
                    ));
                    borrowed.planned_feedback_bytes += 17;
                    assert_eq!(
                        borrowed.checkpoint(),
                        Err(EffectProcessorStopReason::Canceled)
                    );
                    if unwind {
                        panic!("unwind scoped converter");
                    }
                    Err::<(), _>("return scoped error")
                })
            }));
            if unwind {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap(), Err("return scoped error"));
            }
            assert_eq!(owner.deadline(), Some(deadline));
            assert!(owner.input_binding.is_none() && owner.current_occurrence.is_none());
            assert_eq!(
                owner.process_domain_transition(&mut [], transition),
                Some(Ok(()))
            );
        });
        assert!(control.uses_input_service());
        assert!(!control.resolves_domain_processor());
        assert_eq!(control.planned_feedback_bytes, planned + 17);
        assert_eq!(
            control.checkpoint(),
            Err(EffectProcessorStopReason::Canceled)
        );
        assert_eq!(
            control.take_feedback().unwrap().iter().collect::<Vec<_>>(),
            vec![&prior]
        );
    }
}

#[test]
fn panicking_domain_callback_is_reported_without_consuming_the_converter() {
    let transition = domain_transition();
    let mut control = EffectProcessorControl::uncancelled();
    let mut panic_once = true;
    let mut convert = |_: &mut [[f32; 4]], _| {
        if std::mem::take(&mut panic_once) {
            panic!("owned converter panic");
        }
        Ok(())
    };
    control.with_borrowed_domain_processor(&mut convert, |borrowed| {
        assert_eq!(
            borrowed.process_domain_transition(&mut [], transition),
            Some(Err("RGB-domain processor panicked".into()))
        );
        assert!(borrowed.resolves_domain_processor());
        assert_eq!(
            borrowed.process_domain_transition(&mut [], transition),
            Some(Ok(()))
        );
    });
    assert!(!control.resolves_domain_processor());
}
