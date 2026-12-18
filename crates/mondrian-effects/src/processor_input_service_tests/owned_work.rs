use super::*;

struct SourceWork<'a> {
    program: &'a PreparedEffectProgram,
    facts: &'a Arc<Facts>,
    mode: Arc<AtomicUsize>,
    runs: Arc<AtomicUsize>,
    pass: Option<(f32, EffectPassBlendPolicy)>,
}

struct ScalarWork {
    image: EffectProcessorInputImage,
    frame: EffectFloatFrame,
    graph: Arc<CompiledEffectGraph>,
    facts: Arc<Facts>,
    mode: usize,
    runs: Arc<AtomicUsize>,
    retained_calls: std::cell::Cell<usize>,
    pass: Option<(f32, EffectPassBlendPolicy)>,
}

impl EffectProcessorInputWork for ScalarWork {
    fn image(&self) -> EffectProcessorInputImage {
        if self.mode == 10 {
            panic!("owned image metadata panic");
        }
        self.image
    }
    fn retained_source_bytes(&self) -> usize {
        let calls = self.retained_calls.get();
        self.retained_calls.set(calls + 1);
        if self.mode == 11 && calls > 0 {
            panic!("owned backing metadata panic");
        }
        self.frame.retained_bytes()
    }
    fn execute(
        self: Box<Self>,
        resources: &mut EffectProcessorResources<'_>,
        held: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        assert!(
            control.resolves_processor_input(),
            "service loan restored before host work/DSP"
        );
        self.runs.fetch_add(1, Ordering::SeqCst);
        match self.mode {
            2 => return Err(unavailable("owned work refused input")),
            3 => panic!("owned input work panic"),
            4 => self.facts.cancellation.cancel(),
            _ => {}
        }
        let output = if let Some((opacity, policy)) = self.pass {
            // This work retains its immutable source and materializes a separate
            // owned pass base. Admit both before cloning; DSP adds its own result.
            let held = held
                .checked_add(self.frame.retained_bytes())
                .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
            resources.acquire_transient(held).map_err(|e| {
                EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                    required_bytes: e.required_bytes,
                    budget_bytes: e.available_bytes,
                }
            })?;
            let base = self.frame.view().to_owned().unwrap();
            let allocation = base.pixels().as_ptr();
            let result = resources.execute_compiled_input_pass_f32_owned(
                base,
                &self.graph,
                opacity,
                policy,
                0,
                held,
                control,
            );
            if let Ok(output) = &result {
                assert_eq!(
                    allocation,
                    output.pixels().as_ptr(),
                    "owned pass reuses its base"
                );
            }
            result
        } else {
            resources.execute_compiled_input_f32(self.frame.view(), &self.graph, 0, held, control)
        }
        .map_err(|error| EffectExecutionError::FloatInput { error: Box::new(error) })?;
        let mut image = self.image;
        if self.mode == 5 {
            image.time = image.time.checked_add(TimelineTime::ONE).unwrap();
        }
        if self.mode == 6 {
            image.format =
                image.format.with_alpha(mondrian_core::ColorFrameAlpha::PremultipliedFloat);
        }
        assert_eq!(
            image.roi,
            image.extent.full_frame_roi(),
            "this test work produces a full raster"
        );
        EffectFrameTileF32::new_with_format(
            image.time,
            image.extent,
            image.sampling,
            image.roi,
            0,
            image.format,
            output.into_parts().3,
        )
        .map_err(|error| unavailable(&error.to_string()))
    }
}

impl Drop for ScalarWork {
    fn drop(&mut self) {
        if self.mode == 12 {
            panic!("owned input work drop panic");
        }
    }
}

impl EffectProcessorInputService for SourceWork<'_> {
    fn prepare_input(
        &mut self,
        stage: &CompiledEffectStageBinding,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        assert!(!control.resolves_processor_input());
        self.facts.calls.lock().unwrap().push((stage.stage_index(), request.time));
        let graph = self
            .program
            .input_for_stage(stage)
            .expect("original compiler binding")
            .evaluate(request.time)
            .unwrap();
        let count = (request.frame_extent.width() as usize)
            .checked_mul(request.frame_extent.height() as usize)
            .unwrap();
        let bytes = count * std::mem::size_of::<[f32; 4]>();
        admit(bytes + std::mem::size_of::<ScalarWork>())?;
        let pixel = if request.format.alpha() == mondrian_core::ColorFrameAlpha::PremultipliedFloat
        {
            [3.0, -0.25, 2.0, 0.0]
        } else {
            [
                1.0 + request.time.to_f64() as f32 + self.facts.epoch.load(Ordering::SeqCst) as f32,
                0.0,
                0.0,
                1.0,
            ]
        };
        let frame = EffectFloatFrame::from_pixels(
            request.frame_extent,
            request.format,
            request.sampling,
            vec![pixel; count],
        )
        .unwrap();
        self.facts.prepared_inputs.fetch_add(1, Ordering::SeqCst);
        let mut image = EffectProcessorInputImage {
            support: crate::EffectProcessorInputSupport::Raster,
            time: request.time,
            extent: request.frame_extent,
            sampling: request.sampling,
            format: request.format,
            roi: request.frame_extent.full_frame_roi(),
            origin: [-2, 3],
        };
        let mode = self.mode.load(Ordering::SeqCst);
        if mode == 7 {
            image.origin = [i32::MAX, 0];
        }
        if mode == 8 {
            image.roi = EffectPixelRoi::new(0, 0, 0, 1);
        }
        if mode == 9 {
            image.format = EffectValueFormat::new(
                EffectWorkingPrecision::NormalizedU8,
                image.format.domain(),
                image.format.alpha(),
            );
        }
        if mode == 13 || mode == 14 {
            let (continuous, pixels) = if mode == 13 {
                ([0.125, 0.125, 0.875, 0.875], [0, 0, 1, 1])
            } else {
                ([0.125, 0.125, 0.125, 0.875], [0, 0, 0, 1])
            };
            image.support = EffectProcessorInputSupport::Producer(
                EffectImageSupport::new(continuous, pixels, [100, 100]).unwrap(),
            );
        }
        let work = ScalarWork {
            image,
            frame,
            graph,
            facts: self.facts.clone(),
            mode,
            runs: self.runs.clone(),
            retained_calls: std::cell::Cell::new(0),
            pass: self.pass,
        };
        PreparedEffectProcessorInput::from_work(work, admit)
    }
}

#[test]
fn owned_scalar_input_work_reenters_original_service_bank_and_author_time() {
    let facts = Arc::new(Facts::default());
    let (program, graph) = program(&facts);
    let runs = Arc::new(AtomicUsize::new(0));
    let mut source = SourceWork {
        program: &program,
        facts: &facts,
        mode: Arc::new(AtomicUsize::new(0)),
        runs: runs.clone(),
        pass: None,
    };
    let mut control = EffectProcessorControl::uncancelled().with_input_service(&mut source);
    let mut session = session();
    let input = frame();
    for epoch in [0, 3] {
        facts.epoch.store(epoch, Ordering::SeqCst);
        let output =
            session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control).unwrap();
        assert_eq!(output.pixels()[0][0], 3.5 + 2.0 * epoch as f32);
        assert!(control.uses_input_service());
        assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
        assert_eq!(session.diagnostics().generation, Some(77));
        assert_eq!(session.diagnostics().cache_entries, 0);
    }
    assert_eq!(runs.load(Ordering::SeqCst), 6);
    assert_eq!(
        facts.created.load(Ordering::SeqCst),
        2,
        "same original instances"
    );
    assert_eq!(
        *facts.calls.lock().unwrap(),
        [(0, time(1, 4)), (1, time(1, 2)), (0, time(3, 4))].repeat(2)
    );
    drop(session);
    assert_eq!(facts.dropped.load(Ordering::SeqCst), 2);
}

#[test]
fn owned_pass_input_work_reuses_the_base_and_original_instances() {
    use mondrian_core::{types::BlendMode, ColorFrameAlpha};
    for (opacity, policy, alpha, expected) in [
        (
            0.25,
            EffectPassBlendPolicy::Mix,
            ColorFrameAlpha::StraightCoverage,
            [2.0, 0.0, 0.0, 1.0],
        ),
        (
            0.5,
            EffectPassBlendPolicy::Blend(BlendMode::Normal),
            ColorFrameAlpha::StraightCoverage,
            [2.5, 0.0, 0.0, 1.0],
        ),
        (
            0.25,
            EffectPassBlendPolicy::Mix,
            ColorFrameAlpha::PremultipliedFloat,
            [3.75, -0.25, 2.0, 0.0],
        ),
        (
            0.5,
            EffectPassBlendPolicy::Blend(BlendMode::Normal),
            ColorFrameAlpha::PremultipliedFloat,
            [7.5, -0.4375, 3.5, 0.0],
        ),
    ] {
        let facts = Arc::new(Facts::default());
        let (program, graph) = program(&facts);
        let mut source = SourceWork {
            program: &program,
            facts: &facts,
            mode: Arc::new(AtomicUsize::new(0)),
            runs: Arc::new(AtomicUsize::new(0)),
            pass: Some((opacity, policy)),
        };
        let mut control = EffectProcessorControl::uncancelled().with_input_service(&mut source);
        let mut session = session();
        let input = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(1, 1),
            frame().format().with_alpha(alpha),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.0; 4]],
        )
        .unwrap();
        for _ in 0..2 {
            let output = session
                .apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control)
                .expect("borrowed pass through original input service");
            assert_eq!(output.format(), input.format());
            assert_eq!(output.pixels(), &[expected]);
            assert!(control.uses_input_service());
            assert!(control.current_occurrence.is_none() && control.input_binding.is_none());
            assert_eq!(session.diagnostics().generation, Some(77));
            assert_eq!(session.diagnostics().cache_entries, 0);
        }
        assert_eq!(facts.created.load(Ordering::SeqCst), 2);
        assert_eq!(
            *facts.calls.lock().unwrap(),
            [(0, time(1, 4)), (1, time(1, 2)), (0, time(3, 4))].repeat(2)
        );
        drop(session);
        assert_eq!(facts.dropped.load(Ordering::SeqCst), 2);
    }
}

#[test]
fn owned_zero_opacity_pass_does_not_execute_its_upstream_graph() {
    let facts = Arc::new(Facts::default());
    let (program, graph) = program(&facts);
    let mut source = SourceWork {
        program: &program,
        facts: &facts,
        mode: Arc::new(AtomicUsize::new(0)),
        runs: Arc::new(AtomicUsize::new(0)),
        pass: Some((0.0, EffectPassBlendPolicy::Mix)),
    };
    let mut control = EffectProcessorControl::uncancelled().with_input_service(&mut source);
    let mut session = session();
    let output = session
        .apply_compiled_rgba_f32(frame().view(), &graph, 0, &mut control)
        .unwrap();
    assert_eq!(output.pixels(), &[[1.5, 0.0, 0.0, 1.0]]);
    assert_eq!(facts.dsp.load(Ordering::SeqCst), 2);
    assert_eq!(
        *facts.calls.lock().unwrap(),
        [(0, time(1, 4)), (1, time(1, 2))]
    );
    assert_eq!(facts.created.load(Ordering::SeqCst), 2);
}

#[test]
fn owned_pass_input_failure_retires_interrupted_instance_without_quarantine() {
    let facts = Arc::new(Facts::default());
    let (program, graph) = program(&facts);
    let mut source = SourceWork {
        program: &program,
        facts: &facts,
        mode: Arc::new(AtomicUsize::new(0)),
        runs: Arc::new(AtomicUsize::new(0)),
        pass: Some((f32::NAN, EffectPassBlendPolicy::Mix)),
    };
    let mut session = session();
    let keys: Vec<_> = graph
        .graph()
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Custom { key, .. }, .. }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::Custom { key, .. }, ..
            } => Some(key.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(keys.len(), 2, "the two explicitly registered providers");
    {
        let mut control = EffectProcessorControl::uncancelled().with_input_service(&mut source);
        let error = session
            .apply_compiled_rgba_f32(frame().view(), &graph, 0, &mut control)
            .expect_err("invalid pass refuses without faulting the waiting provider");
        assert!(
            matches!(&error, EffectFloatExecutionError::CustomProcessor(
                EffectExecutionError::FloatInput { error }
            ) if matches!(error.as_ref(), EffectFloatExecutionError::FrameContract(
                EffectFloatFrameError::InvalidOpacity
            ))),
            "{error:?}"
        );
        assert!(control.uses_input_service());
        assert_eq!(control.stop_reason(), None);
        assert!(control.current_occurrence.is_none() && control.input_binding.is_none());
    }
    // InputFailed interrupts a process() that has already begun. The existing
    // bank must discard that partial instance, without blaming its provider.
    assert_eq!(facts.created.load(Ordering::SeqCst), 1);
    assert_eq!(facts.dropped.load(Ordering::SeqCst), 1);
    assert_eq!(session.diagnostics().processor_instances, 0);
    for key in &keys {
        let status = effect_extension_runtime_status(key).expect("registered extension status");
        assert!(!status.disabled && status.api_compatible);
        assert_eq!(status.last_error, None);
    }
    source.pass = None;
    let mut control = EffectProcessorControl::uncancelled().with_input_service(&mut source);
    for _ in 0..2 {
        let output = session
            .apply_compiled_rgba_f32(frame().view(), &graph, 0, &mut control)
            .unwrap();
        assert_eq!(output.pixels()[0][0], 3.5);
        assert_eq!(
            facts.created.load(Ordering::SeqCst),
            3,
            "one retired invocation, then the same two recovered instances"
        );
        assert_eq!(facts.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(session.diagnostics().processor_instances, 2);
        assert_eq!(session.diagnostics().generation, Some(77));
        assert_eq!(session.diagnostics().cache_entries, 0);
    }
    for key in &keys {
        let status = effect_extension_runtime_status(key).expect("original provider status");
        assert!(!status.disabled);
        assert_eq!(status.last_error, None);
    }
    drop(session);
    assert_eq!(facts.dropped.load(Ordering::SeqCst), 3);
}

#[test]
fn owned_input_work_preserves_finite_float_association_and_emission() {
    let facts = Arc::new(Facts::default());
    let (program, graph) = program(&facts);
    let mut source = SourceWork {
        program: &program,
        facts: &facts,
        mode: Arc::new(AtomicUsize::new(0)),
        runs: Arc::new(AtomicUsize::new(0)),
        pass: None,
    };
    let mut control = EffectProcessorControl::uncancelled().with_input_service(&mut source);
    let mut session = session();
    let input = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(1, 1),
        frame().format().with_alpha(mondrian_core::ColorFrameAlpha::PremultipliedFloat),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        vec![[0.0; 4]],
    )
    .unwrap();
    let output = session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control).unwrap();
    assert_eq!(output.format(), input.format());
    assert_eq!(output.pixels(), &[[6.0, -0.25, 2.0, 0.0]]);
}

#[test]
fn work_errors_panics_and_bad_image_contracts_leave_the_provider_recoverable() {
    for mode in [2, 3, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14] {
        let facts = Arc::new(Facts::default());
        let (program, graph) = program(&facts);
        let selected = Arc::new(AtomicUsize::new(mode));
        let runs = Arc::new(AtomicUsize::new(0));
        let mut source = SourceWork {
            program: &program,
            facts: &facts,
            mode: selected.clone(),
            runs: runs.clone(),
            pass: None,
        };
        let mut control = EffectProcessorControl::uncancelled().with_input_service(&mut source);
        let mut session = session();
        let input = frame();
        let error = session
            .apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control)
            .unwrap_err();
        assert!(
            matches!(
                error,
                EffectFloatExecutionError::CustomProcessor(
                    EffectExecutionError::InputUnavailable { .. }
                )
            ),
            "mode {mode}: {error:?}"
        );
        if (7..=11).contains(&mode) || mode >= 13 {
            assert_eq!(
                runs.load(Ordering::SeqCst),
                0,
                "bad metadata refuses before DSP"
            );
        }
        assert!(control.uses_input_service());
        assert_eq!(control.stop_reason(), None);
        selected.store(0, Ordering::SeqCst);
        let output =
            session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control).unwrap();
        assert_eq!(output.pixels()[0][0], 3.5);
        assert_eq!(input.pixels()[0][0], 0.25);
    }
}

#[test]
fn owned_work_source_and_object_backing_are_admitted_before_materialization() {
    let facts = Arc::new(Facts::default());
    let (program, graph) = program(&facts);
    let mut source = SourceWork {
        program: &program,
        facts: &facts,
        mode: Arc::new(AtomicUsize::new(0)),
        runs: Arc::new(AtomicUsize::new(0)),
        pass: None,
    };
    let input = frame();
    let request = EffectProcessorInputRequest {
        time: TimelineTime::ZERO,
        frame_extent: input.extent(),
        region: EffectProcessorInputRegion::FullFrame,
        format: input.format(),
        sampling: input.sampling(),
        deadline: Instant::now() + Duration::from_secs(30),
    };
    let required = input.retained_bytes() + std::mem::size_of::<ScalarWork>();
    let mut admit = |bytes| {
        Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
            required_bytes: bytes,
            budget_bytes: required - 1,
        })
    };
    let result = source.prepare_input(
        &graph.stage_bindings()[0],
        request,
        &mut admit,
        &mut EffectProcessorControl::uncancelled(),
    );
    assert!(
        matches!(result, Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
        required_bytes, budget_bytes }) if required_bytes == required && budget_bytes + 1 == required)
    );
    assert_eq!(facts.prepared_inputs.load(Ordering::SeqCst), 0);
}

#[test]
fn owned_work_stop_restores_service_and_preserves_the_owner_stop() {
    let facts = Arc::new(Facts::default());
    let (program, graph) = program(&facts);
    let mut source = SourceWork {
        program: &program,
        facts: &facts,
        mode: Arc::new(AtomicUsize::new(4)),
        runs: Arc::new(AtomicUsize::new(0)),
        pass: None,
    };
    let token = facts.cancellation.clone();
    let mut check = || token.is_canceled().then_some(EffectProcessorStopReason::Canceled);
    let mut control = EffectProcessorControl::new(&mut check).with_input_service(&mut source);
    let result = session().apply_compiled_rgba_f32(frame().view(), &graph, 0, &mut control);
    assert!(matches!(
        result,
        Err(EffectFloatExecutionError::Stopped { reason: EffectProcessorStopReason::Canceled })
    ));
    assert!(control.uses_input_service());
    assert_eq!(
        control.stop_reason(),
        Some(EffectProcessorStopReason::Canceled)
    );
    assert!(control.input_binding.is_none() && control.current_occurrence.is_none());
}
