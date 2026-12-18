use super::*;
use crate::*;
use mondrian_core::{ColorFrameAlpha, EffectId, TimelineTime, WorkingColorSpace};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};

const PROBE_ACTIVE_BYTES: usize = 128;
const PROBE_IMAGE_ACTIVE_BYTES: usize = 64;

#[test]
fn ordered_history_materializes_only_the_admitted_region() {
    use crate::processor_residency::{
        FloatProcessorExecution, FloatProcessorImageResult, FloatProcessorResidency,
    };
    use crate::sequential_render::{OrderedImage, OrderedImageKey};

    let extent = EffectFrameExtent::new(4, 3);
    let sampling = ImageSampling::UNIT_SQUARE;
    let origin = [-4, 9];
    let pixels: Vec<_> = (0..12).map(|red| [red as f32, -0.5, 1.25, 1.0]).collect();
    let frame = EffectFloatFrame::from_pixels(extent, format(), sampling, pixels.clone()).unwrap();
    let support = EffectImageSupport::rectangular_raster(extent, origin, extent, sampling).unwrap();
    let image = |frame| {
        EffectFloatImage::from_frame(frame, origin)
            .unwrap()
            .with_support(support)
            .unwrap()
    };
    let preparation = EffectFloatProcessorPreparation {
        project_geometry: None,
        input_role: EffectFloatProcessorInputRole::SingleImage,
        format: format(),
        occurrence_id: EffectId::new().into(),
        width: extent.width(),
        height: extent.height(),
    };
    let key = |frame| OrderedImageKey {
        preparation,
        scope: EffectSequentialRenderScope::default(),
        frame,
        seed: frame,
        sampling,
    };
    let discarded = frame.retained_bytes();
    let mut history = EffectSequentialRender::default();
    history.push_image(OrderedImage { key: key(2), image: image(frame.clone()) });
    history.push_image(OrderedImage { key: key(3), image: image(frame) });
    let resident = history.retained_image_bytes() - discarded;
    let region_bytes = 4 * std::mem::size_of::<[f32; 4]>();
    let budget = resident + region_bytes;
    let mut bank = FloatProcessorResidency::default();
    bank.sequential = Some(history);
    let mut execution = FloatProcessorExecution {
        bank: &mut bank,
        working_bytes: budget,
        retention_limits: (0, 0),
        feedback_base_bytes: 0,
    };
    let mut control = EffectProcessorControl::uncancelled();
    let request = EffectProcessorInputRegion::PixelBounds { min: [-5, 10], max: [-2, 13] };
    let (value, peak) =
        execution.read_ordered_image(1, Some(request), budget, &mut control).unwrap();
    let FloatProcessorImageResult::Output(EffectFloatImageOutput::Region(result)) = value else {
        panic!("expected owned region coverage");
    };
    assert!(result.matches(request));
    assert_eq!(result.layout().raster(), Some((extent, origin)));
    assert_eq!(result.layout().support(), Some(support));
    let compact = result.frame().unwrap();
    assert_eq!(
        compact.pixels(),
        &[pixels[4], pixels[5], pixels[8], pixels[9]]
    );
    assert_eq!(compact.retained_bytes(), region_bytes);
    assert_eq!(peak, budget);
    let history = execution.bank.sequential.as_ref().unwrap();
    assert_eq!(history.images.len(), 1);
    assert_eq!(history.images[0].key.frame, 3);
    drop(result);

    for (coverage, limit) in [
        (request, budget - 1),
        (EffectProcessorInputRegion::FullFrame, budget),
    ] {
        assert!(matches!(
            execution.read_ordered_image(0, Some(coverage), limit, &mut control),
            Err(EffectExecutionError::FloatInput { error })
                if matches!(*error, EffectFloatExecutionError::WorkingSetBudgetExceeded { .. })
        ));
    }

    let empty = EffectProcessorInputRegion::PixelBounds { min: [0, 12], max: [1, 13] };
    let (value, peak) =
        execution.read_ordered_image(0, Some(empty), resident, &mut control).unwrap();
    let FloatProcessorImageResult::Output(EffectFloatImageOutput::Region(result)) = value else {
        panic!("expected empty region metadata");
    };
    assert!(result.matches(empty));
    assert!(result.frame().is_none());
    assert_eq!(result.layout().raster(), Some((extent, origin)));
    assert_eq!(peak, resident);
}

#[test]
fn metadata_only_inputs_query_without_pixel_grants_and_refuse_image_actions() {
    let sampling = ImageSampling::new(
        mondrian_core::SampleAspectRatio::new(3, 2).unwrap(),
        [mondrian_core::Rational::new(1, 2); 2],
    )
    .unwrap();
    let support =
        EffectImageSupport::new([-51., 0., 3021., 1024.], [-17, 0, 1007, 512], [0, 521]).unwrap();
    let unknown = EffectFloatImageLayout::new(
        Some((EffectFrameExtent::new(1024, 512), [-17, 9])),
        format(),
        sampling,
    )
    .unwrap();
    let empty = EffectFloatImageLayout::new(None, format(), sampling).unwrap();
    let layouts = [unknown.with_support(support).unwrap(), empty, unknown];
    let probe = Arc::new(Probe::default());
    let (key, compiled, node) = graph(Arc::new(Factory {
        probe: probe.clone(),
        role: EffectFloatProcessorInputRole::SingleImage,
        supported: true,
    }));
    // The image would exceed this grant; its metadata owns no pixel allocation.
    assert!(unknown.pixel_bytes() > PROBE_ACTIVE_BYTES);
    let mut bank = session(PROBE_ACTIVE_BYTES);
    for layout in layouts {
        let value = EffectFloatImageInput::Layout(layout);
        assert_eq!(value.retained_bytes(), 0);
        assert!(value.frame().is_none());
        for attempt in 0..2 {
            let output = bank
                .query_processor_image_layout_f32(
                    &compiled,
                    node,
                    Some(value),
                    EffectFrameExtent::new(3, 2),
                    format(),
                    sampling,
                    19,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap();
            assert_eq!(
                output.raster(),
                Some((EffectFrameExtent::new(7, 3), [-4, 9]))
            );
            assert_eq!(output.sampling(), sampling);
            if attempt == 0 {
                let result = bank.produce_processor_image_f32(
                    &compiled,
                    node,
                    Some(value),
                    EffectFrameExtent::new(3, 2),
                    format(),
                    sampling,
                    19,
                    &mut EffectProcessorControl::uncancelled(),
                );
                assert!(matches!(
                    result,
                    Err(EffectFloatExecutionError::CustomProcessor(
                        EffectExecutionError::InputUnavailable { .. }
                    ))
                ));
            }
        }
    }
    let observed = probe.inputs.lock().unwrap();
    let expected: Vec<_> = layouts
        .into_iter()
        .flat_map(|layout| [Some(InputFact { layout, pointer: None }); 2])
        .collect();
    assert_eq!(*observed, expected);
    assert!(observed[0].unwrap().layout.raster().is_some());
    assert!(observed[2].unwrap().layout.raster().is_none());
    assert_eq!(observed[4].unwrap().layout.support(), None);
    assert_eq!(probe.created.load(Ordering::SeqCst), 1);
    assert_eq!(probe.queries.load(Ordering::SeqCst), expected.len());
    assert_eq!(probe.renders.load(Ordering::SeqCst), 0);
    assert_eq!(probe.dropped.load(Ordering::SeqCst), 0);
    assert_eq!(bank.diagnostics().processor_instances, 1);
    assert!(!effect_extension_runtime_status(&key).unwrap().disabled);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InputFact {
    layout: EffectFloatImageLayout,
    pointer: Option<usize>,
}

#[derive(Debug, Default)]
struct Probe {
    separate_image_storage: bool,
    image_preparations: AtomicUsize,
    created: AtomicUsize,
    dropped: AtomicUsize,
    queries: AtomicUsize,
    renders: AtomicUsize,
    entered: AtomicUsize,
    query_owner: AtomicUsize,
    render_owner: AtomicUsize,
    complete: AtomicBool,
    mode: AtomicUsize,
    inputs: Mutex<Vec<Option<InputFact>>>,
}
impl Probe {
    fn observe_input(&self, input: Option<EffectFloatImageInput<'_>>) {
        self.inputs.lock().unwrap().push(input.map(|input| InputFact {
            layout: input.layout(),
            pointer: input.frame().map(|frame| frame.pixels().as_ptr() as usize),
        }));
    }
}

#[derive(Debug)]
struct Factory {
    probe: Arc<Probe>,
    role: EffectFloatProcessorInputRole,
    supported: bool,
}
impl EffectFloatProcessorFactory for Factory {
    fn supports_image_output(&self) -> bool {
        self.supported
    }
    fn supports_image_layout(&self) -> bool {
        self.supported
    }
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        self.role
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        if self.role == EffectFloatProcessorInputRole::SingleImage {
            EffectAlphaContract::NATIVE_FLOAT
        } else {
            EffectAlphaContract::SOURCE_FLOAT
        }
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(PROBE_ACTIVE_BYTES, 32)
    }
    fn image_storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<Option<EffectFloatProcessorStorage>> {
        self.probe
            .separate_image_storage
            .then(|| EffectFloatProcessorStorage::new(PROBE_IMAGE_ACTIVE_BYTES, 16))
            .transpose()
    }
    fn prepare_image(
        &self,
        request: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        self.probe.image_preparations.fetch_add(1, Ordering::SeqCst);
        self.prepare(request, control)
    }
    fn prepare(
        &self,
        request: EffectFloatProcessorPreparation,
        _: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        let id = self.probe.created.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(Box::new(Instance {
            probe: self.probe.clone(),
            request,
            id,
        }))
    }
}

#[derive(Debug)]
struct Instance {
    probe: Arc<Probe>,
    request: EffectFloatProcessorPreparation,
    id: usize,
}
impl Drop for Instance {
    fn drop(&mut self) {
        self.probe.dropped.fetch_add(1, Ordering::SeqCst);
    }
}
impl Instance {
    fn reject_input(&self) -> Option<EffectProcessorInvocationError> {
        let mode = self.probe.mode.load(Ordering::SeqCst);
        if matches!(mode, 11 | 12) {
            self.probe.complete.store(true, Ordering::SeqCst);
            let error = Box::new(EffectExecutionError::InputUnavailable {
                reason: "controlled source refusal".into(),
            });
            return Some(if mode == 11 {
                EffectProcessorInvocationError::PreflightInputFailed(error)
            } else {
                self.probe.entered.fetch_add(1, Ordering::SeqCst);
                EffectProcessorInvocationError::InputFailed(error)
            });
        }
        None
    }
}
impl EffectFloatProcessorInstance for Instance {
    fn produce_image(
        &mut self,
        request: EffectFloatProcessorPreparation,
        input: Option<EffectFloatImageInput<'_>>,
        sampling: ImageSampling,
        _: crate::EffectProcessorInputRegion,
        _: &serde_json::Value,
        _: i64,
        _: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<
        (
            crate::EffectFloatImageOutput,
            Option<EffectProcessorFeedback>,
        ),
        EffectProcessorInvocationError,
    > {
        assert_eq!(request, self.request);
        assert_eq!(
            input.is_some(),
            request.input_role == EffectFloatProcessorInputRole::SingleImage
        );
        if let Some(error) = self.reject_input() {
            return Err(error);
        }
        self.probe.entered.fetch_add(1, Ordering::SeqCst);
        self.probe.observe_input(input);
        let mode = self.probe.mode.load(Ordering::SeqCst);
        if mode == 1 {
            return Ok((
                crate::EffectFloatImageOutput::Complete(
                    EffectFloatImage::empty(request.format, sampling).unwrap(),
                ),
                None,
            ));
        }
        let extent = EffectFrameExtent::new(7, 3);
        let bytes = 7 * 3 * std::mem::size_of::<[f32; 4]>();
        if mode != 8 {
            resources
                .acquire_image_output(
                    if mode == 9 { bytes - 16 } else { bytes },
                    if mode == 3 { usize::MAX } else { bytes * 2 },
                )
                .map_err(
                    |refusal| EffectProcessorInvocationError::PreflightBudgetRefused {
                        refusal,
                        feedback: None,
                    },
                )?;
        }
        if mode == 7 {
            return Err(EffectProcessorInvocationError::PreflightResourceRefused {
                refusal: EffectProcessorHostResourceRefusal::OutputAllocation {
                    required_bytes: bytes * 2,
                },
                feedback: None,
            });
        }
        self.probe.renders.fetch_add(1, Ordering::SeqCst);
        self.probe.render_owner.store(self.id, Ordering::SeqCst);
        let mut frame = EffectFloatFrame::from_pixels(
            extent,
            request.format,
            sampling,
            vec![[0.25, -0.5, 1.5, 1.]; 21],
        )
        .unwrap();
        if mode == 10 {
            frame.pixels_mut().last_mut().unwrap()[0] = f32::NAN;
        }
        self.probe.complete.store(true, Ordering::SeqCst);
        Ok((
            crate::EffectFloatImageOutput::Complete(
                EffectFloatImage::from_frame(frame, [-4, 9]).unwrap(),
            ),
            None,
        ))
    }
    fn query_image_layout(
        &mut self,
        request: EffectFloatProcessorPreparation,
        input: Option<EffectFloatImageInput<'_>>,
        sampling: ImageSampling,
        _: &serde_json::Value,
        _: i64,
        _: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<
        (EffectFloatImageLayout, Option<EffectProcessorFeedback>),
        EffectProcessorInvocationError,
    > {
        assert_eq!(
            request, self.request,
            "query keeps the original preparation key"
        );
        assert_eq!(
            input.is_some(),
            request.input_role == EffectFloatProcessorInputRole::SingleImage
        );
        if let Some(error) = self.reject_input() {
            return Err(error);
        }
        self.probe.entered.fetch_add(1, Ordering::SeqCst);
        self.probe.observe_input(input);
        self.probe.queries.fetch_add(1, Ordering::SeqCst);
        self.probe.query_owner.store(self.id, Ordering::SeqCst);
        let mode = self.probe.mode.load(Ordering::SeqCst);
        if mode == 3 {
            return Err(EffectProcessorInvocationError::PreflightBudgetRefused {
                refusal: resources.acquire_transient(usize::MAX).unwrap_err(),
                feedback: None,
            });
        }
        if mode == 4 {
            panic!("layout query panic");
        }
        self.probe.complete.store(true, Ordering::SeqCst);
        let format = if mode == 2 {
            request.format.with_domain(EffectColorDomain::Data)
        } else {
            request.format
        };
        let format = if mode == 6 {
            format.with_alpha(ColorFrameAlpha::StraightCoverage)
        } else {
            format
        };
        let sampling = if mode == 5 {
            ImageSampling::new(
                mondrian_core::SampleAspectRatio::new(2, 1).unwrap(),
                [mondrian_core::Rational::new(1, 1); 2],
            )
            .unwrap()
        } else {
            sampling
        };
        let raster = (mode != 1).then_some((EffectFrameExtent::new(7, 3), [-4, 9]));
        Ok((
            EffectFloatImageLayout::new(raster, format, sampling).unwrap(),
            None,
        ))
    }
    fn process(
        &mut self,
        pixels: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        _: &mut EffectProcessorControl<'_>,
        _: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        self.probe.renders.fetch_add(1, Ordering::SeqCst);
        self.probe.render_owner.store(self.id, Ordering::SeqCst);
        pixels.pixels_mut().fill([0.25, -0.5, 1.5, 1.]);
        Ok(None)
    }
}

#[test]
fn preflight_input_rejection_keeps_healthy_owner_but_interrupted_input_retires_it() {
    for output in [false, true] {
        for mode in [11, 12] {
            let probe = Arc::new(Probe::default());
            let (key, compiled, node) = graph(Arc::new(Factory {
                probe: probe.clone(),
                role: EffectFloatProcessorInputRole::NoImage,
                supported: true,
            }));
            let mut bank = session(8192);
            let mut control = EffectProcessorControl::uncancelled();
            query(&mut bank, &compiled, node, None, &mut control).unwrap();
            let original = probe.query_owner.load(Ordering::SeqCst);
            let queries = probe.queries.load(Ordering::SeqCst);
            let renders = probe.renders.load(Ordering::SeqCst);
            let entered = probe.entered.load(Ordering::SeqCst);
            probe.mode.store(mode, Ordering::SeqCst);
            let result = if output {
                produce(&mut bank, &compiled, node, None, &mut control).map(|_| ())
            } else {
                query(&mut bank, &compiled, node, None, &mut control).map(|_| ())
            };
            assert!(matches!(
                result,
                Err(EffectFloatExecutionError::CustomProcessor(
                    EffectExecutionError::InputUnavailable { .. }
                ))
            ));
            assert_eq!(probe.queries.load(Ordering::SeqCst), queries);
            assert_eq!(probe.renders.load(Ordering::SeqCst), renders);
            assert_eq!(
                probe.entered.load(Ordering::SeqCst),
                entered + usize::from(mode == 12)
            );
            assert!(control.take_feedback().unwrap().is_empty());
            let kept = usize::from(mode == 11);
            assert_eq!(
                bank.diagnostics().processor_instances,
                kept,
                "input rejection before native work must keep the healthy original owner"
            );
            assert_eq!(probe.dropped.load(Ordering::SeqCst), 1 - kept);
            assert!(!effect_extension_runtime_status(&key).unwrap().disabled);
            probe.mode.store(0, Ordering::SeqCst);
            query(&mut bank, &compiled, node, None, &mut control).unwrap();
            assert_eq!(probe.created.load(Ordering::SeqCst), 2 - kept);
            assert_eq!(
                probe.query_owner.load(Ordering::SeqCst) == original,
                kept == 1
            );
        }
    }
}

#[test]
fn preflight_input_rejection_respects_stop_and_optional_retention_limits() {
    for reason in [
        EffectProcessorStopReason::Canceled,
        EffectProcessorStopReason::DeadlineExpired,
    ] {
        let probe = Arc::new(Probe::default());
        let (key, compiled, node) = graph(Arc::new(Factory {
            probe: probe.clone(),
            role: EffectFloatProcessorInputRole::NoImage,
            supported: true,
        }));
        let mut bank = session(8192);
        query(
            &mut bank,
            &compiled,
            node,
            None,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        probe.complete.store(false, Ordering::SeqCst);
        probe.mode.store(11, Ordering::SeqCst);
        let mut checkpoint = || probe.complete.load(Ordering::SeqCst).then_some(reason);
        let result = query(
            &mut bank,
            &compiled,
            node,
            None,
            &mut EffectProcessorControl::new(&mut checkpoint),
        );
        assert!(
            matches!(result, Err(EffectFloatExecutionError::Stopped { reason: actual }) if actual == reason)
        );
        assert_eq!(bank.diagnostics().processor_instances, 0);
        assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
        assert!(!effect_extension_runtime_status(&key).unwrap().disabled);
    }
    let probe = Arc::new(Probe::default());
    let (_, compiled, node) = graph(Arc::new(Factory {
        probe: probe.clone(),
        role: EffectFloatProcessorInputRole::NoImage,
        supported: true,
    }));
    let mut bank = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 0,
        ..EffectExecutionSessionConfig::uncached(8192)
    });
    probe.mode.store(11, Ordering::SeqCst);
    assert!(query(
        &mut bank,
        &compiled,
        node,
        None,
        &mut EffectProcessorControl::uncancelled()
    )
    .is_err());
    assert_eq!(probe.created.load(Ordering::SeqCst), 1);
    assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
    assert_eq!(bank.diagnostics().processor_instances, 0);
}

fn graph(
    factory: Arc<dyn EffectFloatProcessorFactory>,
) -> (String, Arc<CompiledEffectGraph>, EffectGraphNodeId) {
    let key = format!("test.processor-layout.{}", EffectId::new());
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Processor layout",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Nondeterministic,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_extension_contract(
            EffectExtensionContract::new("1.0.0").with_runtime_failure_policy(
                EffectExtensionRuntimeFailurePolicy::DisableDefinition,
            ),
        )
        .with_custom_float_processor_factory(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            EffectCachePolicy::Uncacheable,
            factory,
        ),
    )
    .unwrap();
    let author = instantiate_effect_node(EffectType::External(key.clone())).unwrap();
    let compiled = PreparedEffectProgram::prepare(&[author], &[], WorkingColorSpace::LinearRec709)
        .unwrap()
        .evaluate(TimelineTime::ZERO)
        .unwrap();
    let node = compiled
        .graph()
        .nodes
        .iter()
        .find(|node| {
            matches!(
                node.kind,
                EffectGraphNodeKind::CustomSource { .. }
                    | EffectGraphNodeKind::UnaryEffect { .. }
                    | EffectGraphNodeKind::DomainEffect { .. }
            )
        })
        .unwrap()
        .id;
    (key, compiled, node)
}
fn format() -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightFloat,
    )
}
fn input() -> EffectFloatFrame {
    EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(3, 2),
        format(),
        ImageSampling::UNIT_SQUARE,
        vec![[0.125, 0.25, 0.5, 1.]; 6],
    )
    .unwrap()
}
fn session(working: usize) -> EffectExecutionSession {
    EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 4,
        max_processor_bytes: 1024,
        ..EffectExecutionSessionConfig::uncached(working)
    })
}
fn query(
    bank: &mut EffectExecutionSession,
    compiled: &CompiledEffectGraph,
    node: EffectGraphNodeId,
    input: Option<&EffectFloatFrame>,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatImageLayout, EffectFloatExecutionError> {
    bank.query_processor_image_layout_f32(
        compiled,
        node,
        input.map(EffectFloatImageInput::Viewport),
        EffectFrameExtent::new(3, 2),
        format(),
        ImageSampling::UNIT_SQUARE,
        19,
        control,
    )
}

#[test]
fn layout_metadata_preserves_empty_origin_and_checked_storage() {
    let format = input().format();
    let layout = EffectFloatImageLayout::new(
        Some((EffectFrameExtent::new(7, 3), [-4, 9])),
        format,
        ImageSampling::UNIT_SQUARE,
    )
    .unwrap();
    assert_eq!(
        layout.raster(),
        Some((EffectFrameExtent::new(7, 3), [-4, 9]))
    );
    assert_eq!(
        layout.pixel_bytes(),
        7 * 3 * std::mem::size_of::<[f32; 4]>()
    );
    let empty = EffectFloatImageLayout::new(None, format, ImageSampling::UNIT_SQUARE).unwrap();
    assert_eq!(empty.raster(), None);
    assert_eq!(empty.pixel_bytes(), 0);
    assert_eq!(empty.format(), format);
    for extent in [
        EffectFrameExtent::new(0, 2),
        EffectFrameExtent::new(2, 0),
        EffectFrameExtent::new(u32::MAX, u32::MAX),
    ] {
        assert!(EffectFloatImageLayout::new(
            Some((extent, [0, 0])),
            format,
            ImageSampling::UNIT_SQUARE
        )
        .is_err());
    }
}

#[test]
fn independent_complete_image_owner_matches_the_backing_used_by_each_action() {
    let probe = Arc::new(Probe { separate_image_storage: true, ..Probe::default() });
    let (_, compiled, node) = graph(Arc::new(Factory {
        probe: probe.clone(),
        role: EffectFloatProcessorInputRole::SingleImage,
        supported: true,
    }));
    let mut control = EffectProcessorControl::uncancelled();
    let input = input();
    let image = EffectFloatImage::from_frame(input.clone(), [0, 0]).unwrap();
    let query_layout = |bank: &mut EffectExecutionSession, control: &mut _| {
        bank.query_processor_image_layout_f32(
            &compiled,
            node,
            Some(EffectFloatImageInput::Layout(image.layout())),
            input.extent(),
            input.format(),
            input.sampling(),
            19,
            control,
        )
    };
    let mut tight = session(input.retained_bytes() + PROBE_IMAGE_ACTIVE_BYTES);
    assert!(matches!(
        query(&mut tight, &compiled, node, Some(&input), &mut control),
        Err(EffectFloatExecutionError::CustomProcessor(
            EffectExecutionError::CustomProcessorBudgetExceeded { .. }
        ))
    ));
    assert_eq!(probe.created.load(Ordering::SeqCst), 0);
    let layout = query_layout(&mut tight, &mut control).unwrap();
    assert_eq!(probe.image_preparations.load(Ordering::SeqCst), 1);
    drop(tight);

    let mut bank =
        session(input.retained_bytes() + PROBE_IMAGE_ACTIVE_BYTES + 2 * layout.pixel_bytes());
    query(&mut bank, &compiled, node, Some(&input), &mut control).unwrap();
    let viewport_owner = probe.query_owner.load(Ordering::SeqCst);
    let drops_before_switch = probe.dropped.load(Ordering::SeqCst);
    assert_eq!(query_layout(&mut bank, &mut control).unwrap(), layout);
    let image_owner = probe.query_owner.load(Ordering::SeqCst);
    assert_ne!(viewport_owner, image_owner);
    assert_eq!(
        probe.dropped.load(Ordering::SeqCst),
        drops_before_switch + 1
    );
    let output = bank
        .produce_processor_image_f32(
            &compiled,
            node,
            Some(EffectFloatImageInput::Complete(image.view())),
            input.extent(),
            input.format(),
            input.sampling(),
            19,
            &mut control,
        )
        .unwrap();
    assert_eq!(output.layout(), layout);
    assert_eq!(probe.render_owner.load(Ordering::SeqCst), image_owner);
    assert_eq!(bank.diagnostics().processor_instances, 1);
    assert_eq!(probe.image_preparations.load(Ordering::SeqCst), 2);

    query(&mut bank, &compiled, node, Some(&input), &mut control).unwrap();
    assert_ne!(probe.query_owner.load(Ordering::SeqCst), image_owner);
    assert_eq!(
        probe.dropped.load(Ordering::SeqCst),
        drops_before_switch + 2
    );
    assert_eq!(bank.diagnostics().processor_instances, 1);
    assert_eq!(probe.image_preparations.load(Ordering::SeqCst), 2);
}

#[test]
fn compiled_layout_queries_and_pixels_reuse_the_original_bank_owner() {
    for role in [
        EffectFloatProcessorInputRole::SingleImage,
        EffectFloatProcessorInputRole::NoImage,
    ] {
        let probe = Arc::new(Probe::default());
        let (key, compiled, node) = graph(Arc::new(Factory {
            probe: probe.clone(),
            role,
            supported: true,
        }));
        let mut bank = session(8192);
        let input = input();
        let original = input.clone();
        for empty in [false, true, false] {
            probe.mode.store(usize::from(empty), Ordering::SeqCst);
            let layout = query(
                &mut bank,
                &compiled,
                node,
                (role == EffectFloatProcessorInputRole::SingleImage).then_some(&input),
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
            assert_eq!(
                layout.raster(),
                (!empty).then_some((EffectFrameExtent::new(7, 3), [-4, 9]))
            );
            assert_eq!(probe.renders.load(Ordering::SeqCst), 0);
        }
        assert_eq!(
            probe.renders.load(Ordering::SeqCst),
            0,
            "queries do not render output"
        );
        let mut control = EffectProcessorControl::uncancelled();
        let output = if role == EffectFloatProcessorInputRole::SingleImage {
            bank.apply_compiled_rgba_f32(input.view(), &compiled, 19, &mut control)
        } else {
            bank.generate_compiled_rgba_f32(
                input.extent(),
                input.format(),
                input.sampling(),
                &compiled,
                19,
                &mut control,
            )
        }
        .unwrap();
        assert_eq!(
            output.extent(),
            input.extent(),
            "legacy processing still owns its fixed viewport contract"
        );
        assert_eq!(output.pixels(), &[[0.25, -0.5, 1.5, 1.]; 6]);
        assert_eq!(input, original);
        assert_eq!(
            probe.query_owner.load(Ordering::SeqCst),
            probe.render_owner.load(Ordering::SeqCst)
        );
        assert_eq!(probe.created.load(Ordering::SeqCst), 1);
        assert_eq!(probe.queries.load(Ordering::SeqCst), 3);
        assert_eq!(bank.diagnostics().processor_instances, 1);
        assert!(instantiate_effect_node(EffectType::External(key)).is_ok());
        bank.retire_processor_resources();
        assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn unavailable_layout_or_wrong_input_refuses_without_prepare_or_quarantine() {
    for (supported, preloaded) in [(false, false), (false, true), (true, false), (true, true)] {
        let probe = Arc::new(Probe::default());
        let (key, compiled, node) = graph(Arc::new(Factory {
            probe: probe.clone(),
            role: EffectFloatProcessorInputRole::SingleImage,
            supported,
        }));
        let mut bank = session(8192);
        if preloaded {
            bank.apply_compiled_rgba_f32(
                input().view(),
                &compiled,
                19,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        }
        let result = query(
            &mut bank,
            &compiled,
            node,
            None,
            &mut EffectProcessorControl::uncancelled(),
        );
        if supported {
            assert!(matches!(
                result,
                Err(EffectFloatExecutionError::CustomProcessor(
                    EffectExecutionError::InputUnavailable { .. }
                ))
            ));
        } else {
            assert!(matches!(
                result,
                Err(EffectFloatExecutionError::CustomProcessor(
                    EffectExecutionError::ProcessorImageLayoutUnavailable { .. }
                ))
            ));
        }
        assert_eq!(probe.created.load(Ordering::SeqCst), usize::from(preloaded));
        assert_eq!(probe.queries.load(Ordering::SeqCst), 0);
        assert!(instantiate_effect_node(EffectType::External(key)).is_ok());
        bank.apply_compiled_rgba_f32(
            input().view(),
            &compiled,
            19,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(probe.created.load(Ordering::SeqCst), 1);
        assert_eq!(
            probe.dropped.load(Ordering::SeqCst),
            0,
            "refusal keeps the healthy original owner"
        );
        assert_eq!(
            probe.renders.load(Ordering::SeqCst),
            1 + usize::from(preloaded)
        );
    }
}

#[test]
fn layout_preflight_budget_refusal_keeps_the_same_valid_bank_owner() {
    let probe = Arc::new(Probe::default());
    let (key, compiled, node) = graph(Arc::new(Factory {
        probe: probe.clone(),
        role: EffectFloatProcessorInputRole::NoImage,
        supported: true,
    }));
    let mut bank = session(127);
    assert!(matches!(
        query(
            &mut bank,
            &compiled,
            node,
            None,
            &mut EffectProcessorControl::uncancelled()
        ),
        Err(EffectFloatExecutionError::CustomProcessor(
            EffectExecutionError::CustomProcessorBudgetExceeded { .. }
        ))
    ));
    assert_eq!(
        probe.created.load(Ordering::SeqCst),
        0,
        "static admission precedes prepare"
    );
    bank.reconfigure(EffectExecutionSessionConfig {
        max_processor_instances: 4,
        max_processor_bytes: 1024,
        ..EffectExecutionSessionConfig::uncached(8192)
    });
    query(
        &mut bank,
        &compiled,
        node,
        None,
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    probe.mode.store(3, Ordering::SeqCst);
    assert!(matches!(
        query(
            &mut bank,
            &compiled,
            node,
            None,
            &mut EffectProcessorControl::uncancelled()
        ),
        Err(EffectFloatExecutionError::CustomProcessor(
            EffectExecutionError::CustomProcessorBudgetExceeded { .. }
        ))
    ));
    assert_eq!(bank.diagnostics().processor_instances, 1);
    probe.mode.store(0, Ordering::SeqCst);
    query(
        &mut bank,
        &compiled,
        node,
        None,
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    assert_eq!(probe.created.load(Ordering::SeqCst), 1);
    assert_eq!(probe.dropped.load(Ordering::SeqCst), 0);
    assert!(instantiate_effect_node(EffectType::External(key)).is_ok());
}

#[test]
fn stopped_layout_retires_the_original_owner_without_quarantine() {
    for reason in [
        EffectProcessorStopReason::Canceled,
        EffectProcessorStopReason::DeadlineExpired,
    ] {
        let probe = Arc::new(Probe::default());
        let (key, compiled, node) = graph(Arc::new(Factory {
            probe: probe.clone(),
            role: EffectFloatProcessorInputRole::NoImage,
            supported: true,
        }));
        let mut bank = session(8192);
        let mut checkpoint = || probe.complete.load(Ordering::SeqCst).then_some(reason);
        let result = query(
            &mut bank,
            &compiled,
            node,
            None,
            &mut EffectProcessorControl::new(&mut checkpoint),
        );
        assert!(
            matches!(result, Err(EffectFloatExecutionError::Stopped { reason: actual }) if actual == reason)
        );
        assert_eq!(probe.queries.load(Ordering::SeqCst), 1);
        assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(bank.diagnostics().processor_instances, 0);
        assert!(instantiate_effect_node(EffectType::External(key)).is_ok());
    }
}

#[test]
fn layout_fault_or_panic_retires_the_owner_and_uses_the_existing_failure_policy() {
    for mode in [2, 4, 5, 6] {
        let probe = Arc::new(Probe::default());
        probe.mode.store(mode, Ordering::SeqCst);
        let (key, compiled, node) = graph(Arc::new(Factory {
            probe: probe.clone(),
            role: EffectFloatProcessorInputRole::NoImage,
            supported: true,
        }));
        let mut bank = session(8192);
        assert!(matches!(
            query(
                &mut bank,
                &compiled,
                node,
                None,
                &mut EffectProcessorControl::uncancelled()
            ),
            Err(EffectFloatExecutionError::CustomProcessor(
                EffectExecutionError::CustomProcessorFailed { .. }
            ))
        ));
        assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(bank.diagnostics().processor_instances, 0);
        assert!(effect_extension_runtime_status(&key).unwrap().disabled);
    }
}

#[derive(Debug)]
struct BorrowingFactory {
    graph: Arc<CompiledEffectGraph>,
    node: EffectGraphNodeId,
    image_output: bool,
    entering: Option<Arc<EffectFloatImage>>,
}
impl EffectFloatProcessorFactory for BorrowingFactory {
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
        EffectFloatProcessorStorage::new(8, 8)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        _: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        Ok(Box::new(Self {
            graph: self.graph.clone(),
            node: self.node,
            image_output: self.image_output,
            entering: self.entering.clone(),
        }))
    }
}
impl EffectFloatProcessorInstance for BorrowingFactory {
    fn process(
        &mut self,
        pixels: &mut EffectFloatFrame,
        _: &serde_json::Value,
        seed: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        let entering = self
            .entering
            .as_deref()
            .map(|image| EffectFloatImageInput::Complete(image.view()));
        let held = entering.map_or(0, EffectFloatImageInput::retained_bytes);
        let layout = resources
            .query_processor_image_layout_f32(
                &self.graph,
                self.node,
                entering,
                pixels.extent(),
                pixels.format(),
                pixels.sampling(),
                seed,
                held,
                control,
            )
            .map_err(|error| {
                EffectProcessorInvocationError::InputFailed(Box::new(
                    EffectExecutionError::FloatInput { error: Box::new(error) },
                ))
            })?;
        assert_eq!(
            layout.raster(),
            Some((EffectFrameExtent::new(7, 3), [-4, 9]))
        );
        let image = if self.image_output {
            Some(
                resources
                    .produce_processor_image_f32(
                        &self.graph,
                        self.node,
                        entering,
                        pixels.extent(),
                        pixels.format(),
                        pixels.sampling(),
                        seed,
                        held,
                        control,
                    )
                    .map_err(|error| {
                        EffectProcessorInvocationError::InputFailed(Box::new(
                            EffectExecutionError::FloatInput { error: Box::new(error) },
                        ))
                    })?,
            )
        } else {
            None
        };
        if let Some(image) = &image {
            assert_eq!(image.layout(), layout);
        }
        if entering.is_some() {
            pixels.pixels_mut().fill(image.as_ref().unwrap().image().unwrap().0.pixels()[0]);
            return Ok(None);
        }
        *pixels = resources
            .generate_compiled_input_f32(
                pixels.extent(),
                pixels.format(),
                pixels.sampling(),
                &self.graph,
                seed,
                image.as_ref().map_or(0, EffectFloatImage::retained_bytes),
                control,
            )
            .map_err(|error| {
                EffectProcessorInvocationError::InputFailed(Box::new(
                    EffectExecutionError::FloatInput { error: Box::new(error) },
                ))
            })?;
        Ok(None)
    }
}

#[test]
fn nested_layout_then_processing_borrows_one_bank_and_restores_the_waiting_owner() {
    nested_case(false);
}
#[test]
fn nested_complete_image_handoff_uses_original_bank_and_exact_simultaneous_grant() {
    nested_case(true);
}
fn nested_case(image_output: bool) {
    let probe = Arc::new(Probe::default());
    let (_, child, node) = graph(Arc::new(Factory {
        probe: probe.clone(),
        role: EffectFloatProcessorInputRole::NoImage,
        supported: true,
    }));
    let (_, parent, _) = graph(Arc::new(BorrowingFactory {
        graph: child,
        node,
        image_output,
        entering: None,
    }));
    let input = input();
    let mut bank = session(if image_output {
        2 * input.retained_bytes() + 8 + 128 + 2 * 7 * 3 * std::mem::size_of::<[f32; 4]>()
    } else {
        8192
    });
    for seed in [3, 11] {
        let output = bank
            .apply_compiled_rgba_f32(
                input.view(),
                &parent,
                seed,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(output.pixels(), &[[0.25, -0.5, 1.5, 1.]; 6]);
        assert_eq!(
            bank.diagnostics().processor_instances,
            2,
            "the original bank retains both actual owners"
        );
    }
    assert_eq!(probe.created.load(Ordering::SeqCst), 1);
    assert_eq!(probe.queries.load(Ordering::SeqCst), 2);
    assert_eq!(
        probe.renders.load(Ordering::SeqCst),
        if image_output { 4 } else { 2 }
    );
    assert_eq!(
        probe.query_owner.load(Ordering::SeqCst),
        probe.render_owner.load(Ordering::SeqCst)
    );
    bank.retire_processor_resources();
    assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
}

fn produce(
    bank: &mut EffectExecutionSession,
    graph: &CompiledEffectGraph,
    node: EffectGraphNodeId,
    input: Option<&EffectFloatFrame>,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatImage, EffectFloatExecutionError> {
    bank.produce_processor_image_f32(
        graph,
        node,
        input.map(EffectFloatImageInput::Viewport),
        EffectFrameExtent::new(3, 2),
        format(),
        ImageSampling::UNIT_SQUARE,
        19,
        control,
    )
}

#[test]
fn complete_image_moves_admitted_pixels_without_changing_the_original_instance_key() {
    for role in [
        EffectFloatProcessorInputRole::SingleImage,
        EffectFloatProcessorInputRole::NoImage,
    ] {
        let probe = Arc::new(Probe::default());
        let (_, compiled, node) = graph(Arc::new(Factory {
            probe: probe.clone(),
            role,
            supported: true,
        }));
        let mut bank = session(8192);
        let input = input();
        let entering = (role == EffectFloatProcessorInputRole::SingleImage).then_some(&input);
        let layout = query(
            &mut bank,
            &compiled,
            node,
            entering,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        let output = produce(
            &mut bank,
            &compiled,
            node,
            entering,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(output.layout(), layout);
        assert_eq!(
            output.image().unwrap().0.pixels(),
            &[[0.25, -0.5, 1.5, 1.]; 21]
        );
        let original_pointer = output.image().unwrap().0.pixels().as_ptr();
        let next = produce(
            &mut bank,
            &compiled,
            node,
            entering,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_ne!(original_pointer, next.image().unwrap().0.pixels().as_ptr());
        assert_eq!(probe.created.load(Ordering::SeqCst), 1);
        assert_eq!(
            probe.query_owner.load(Ordering::SeqCst),
            probe.render_owner.load(Ordering::SeqCst)
        );
        probe.mode.store(1, Ordering::SeqCst);
        let empty = produce(
            &mut bank,
            &compiled,
            node,
            entering,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(empty.layout().raster(), None);
        assert_eq!(empty.retained_bytes(), 0);
        assert!(empty.into_image().is_none());
        assert_eq!(
            probe.renders.load(Ordering::SeqCst),
            2,
            "empty support does not run DSP"
        );
        bank.retire_processor_resources();
        assert_eq!(
            output.image().unwrap().0.pixels().as_ptr(),
            original_pointer
        );
        assert_eq!(
            output.into_image().unwrap().0.pixels(),
            &[[0.25, -0.5, 1.5, 1.]; 21]
        );
        assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn complete_image_budget_and_post_preflight_allocation_refusals_preserve_the_valid_owner() {
    let probe = Arc::new(Probe::default());
    let (key, compiled, node) = graph(Arc::new(Factory {
        probe: probe.clone(),
        role: EffectFloatProcessorInputRole::NoImage,
        supported: true,
    }));
    let required = 128 + 2 * 7 * 3 * std::mem::size_of::<[f32; 4]>();
    let mut bank = session(required - 1);
    let result = produce(
        &mut bank,
        &compiled,
        node,
        None,
        &mut EffectProcessorControl::uncancelled(),
    );
    assert!(
        matches!(result, Err(EffectFloatExecutionError::CustomProcessor(EffectExecutionError::CustomProcessorBudgetExceeded { required_bytes, budget_bytes, .. })) if required_bytes == required && budget_bytes == required - 1)
    );
    assert_eq!(probe.renders.load(Ordering::SeqCst), 0);
    assert_eq!(bank.diagnostics().processor_instances, 1);
    bank.reconfigure(EffectExecutionSessionConfig {
        max_processor_instances: 4,
        max_processor_bytes: 1024,
        ..EffectExecutionSessionConfig::uncached(required)
    });
    probe.mode.store(7, Ordering::SeqCst);
    let result = produce(
        &mut bank,
        &compiled,
        node,
        None,
        &mut EffectProcessorControl::uncancelled(),
    );
    assert!(
        matches!(result, Err(EffectFloatExecutionError::CustomProcessor(EffectExecutionError::ProcessorPreflightResourceRefused { receipt, .. })) if receipt.retention == EffectProcessorRetention::Retained)
    );
    assert_eq!(probe.renders.load(Ordering::SeqCst), 0);
    probe.mode.store(0, Ordering::SeqCst);
    produce(
        &mut bank,
        &compiled,
        node,
        None,
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    assert_eq!(probe.created.load(Ordering::SeqCst), 1);
    assert_eq!(probe.renders.load(Ordering::SeqCst), 1);
    assert!(!effect_extension_runtime_status(&key).unwrap().disabled);
}

#[test]
fn complete_image_missing_or_undersized_grant_and_invalid_samples_cannot_publish() {
    for mode in [8, 9, 10] {
        let probe = Arc::new(Probe::default());
        probe.mode.store(mode, Ordering::SeqCst);
        let (key, compiled, node) = graph(Arc::new(Factory {
            probe: probe.clone(),
            role: EffectFloatProcessorInputRole::NoImage,
            supported: true,
        }));
        let mut bank = session(8192);
        assert!(matches!(
            produce(
                &mut bank,
                &compiled,
                node,
                None,
                &mut EffectProcessorControl::uncancelled()
            ),
            Err(EffectFloatExecutionError::CustomProcessor(
                EffectExecutionError::CustomProcessorFailed { .. }
            ))
        ));
        assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(bank.diagnostics().processor_instances, 0);
        assert!(effect_extension_runtime_status(&key).unwrap().disabled);
    }
}

#[test]
fn complete_image_publication_obeys_the_original_stop_and_drops_the_unpublished_output() {
    for reason in [
        EffectProcessorStopReason::Canceled,
        EffectProcessorStopReason::DeadlineExpired,
    ] {
        let probe = Arc::new(Probe::default());
        let (key, compiled, node) = graph(Arc::new(Factory {
            probe: probe.clone(),
            role: EffectFloatProcessorInputRole::NoImage,
            supported: true,
        }));
        let mut bank = session(8192);
        let mut checkpoint = || probe.complete.load(Ordering::SeqCst).then_some(reason);
        assert!(
            matches!(produce(&mut bank, &compiled, node, None, &mut EffectProcessorControl::new(&mut checkpoint)), Err(EffectFloatExecutionError::Stopped { reason: actual }) if actual == reason)
        );
        assert_eq!(bank.diagnostics().processor_instances, 0);
        assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
        assert!(!effect_extension_runtime_status(&key).unwrap().disabled);
    }
}

fn signed_input(sampling: ImageSampling) -> EffectFloatImage {
    // Capacity deliberately exceeds addressed storage; admission must use it.
    let mut pixels = Vec::with_capacity(128);
    pixels.resize(20, [-2., 4., 0.5, 1.5]);
    let frame =
        EffectFloatFrame::from_pixels(EffectFrameExtent::new(5, 4), format(), sampling, pixels)
            .unwrap();
    let support =
        EffectImageSupport::new([-1.875, 1e-300, 1.875, 1e-200], [-2, 0, 2, 1], [-1, 9]).unwrap();
    EffectFloatImage::from_frame(frame, [-4, 7])
        .unwrap()
        .with_support(support)
        .unwrap()
}

#[test]
fn complete_entering_values_keep_their_domain_and_backing_on_one_original_owner() {
    let sampling = ImageSampling::new(
        mondrian_core::SampleAspectRatio::new(3, 2).unwrap(),
        [
            mondrian_core::Rational::new(1, 2),
            mondrian_core::Rational::new(2, 3),
        ],
    )
    .unwrap();
    let viewport = input();
    let expanded = signed_input(sampling);
    let empty = EffectFloatImage::empty(format(), sampling)
        .unwrap()
        .with_support(
            EffectImageSupport::new([7.5, -3.25, 7.5, 2.25], [7, -4, 7, 3], [99, -17]).unwrap(),
        )
        .unwrap();
    let unknown = EffectFloatImage::from_frame(input(), [31, -17]).unwrap();
    let probe = Arc::new(Probe::default());
    let (_, compiled, node) = graph(Arc::new(Factory {
        probe: probe.clone(),
        role: EffectFloatProcessorInputRole::SingleImage,
        supported: true,
    }));
    let mut bank = session(8192);
    let entering = [
        EffectFloatImageInput::Viewport(&viewport),
        EffectFloatImageInput::Complete(expanded.view()),
        EffectFloatImageInput::Complete(empty.view()),
        EffectFloatImageInput::Complete(unknown.view()),
        EffectFloatImageInput::Viewport(&viewport),
    ];
    for value in entering {
        let sampling = value.layout().sampling();
        let layout = bank
            .query_processor_image_layout_f32(
                &compiled,
                node,
                Some(value),
                viewport.extent(),
                format(),
                sampling,
                19,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        let output = bank
            .produce_processor_image_f32(
                &compiled,
                node,
                Some(value),
                viewport.extent(),
                format(),
                sampling,
                19,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(output.layout(), layout);
        // Empty input does not prescribe empty output; the processor decides.
        assert_eq!(
            output.image().unwrap().0.pixels(),
            &[[0.25, -0.5, 1.5, 1.]; 21]
        );
    }
    let observed = probe.inputs.lock().unwrap();
    assert_eq!(observed.len(), 2 * entering.len());
    for (pair, value) in observed.chunks_exact(2).zip(entering) {
        let expected = Some(InputFact {
            layout: value.layout(),
            pointer: value.frame().map(|frame| frame.pixels().as_ptr() as usize),
        });
        assert_eq!(pair, &[expected, expected]);
    }
    assert_eq!(
        observed[4].as_ref().unwrap().pointer,
        None,
        "connected empty, not no input"
    );
    assert_eq!(
        observed[6].as_ref().unwrap().layout.support(),
        None,
        "unknown stays unknown"
    );
    let actual = observed[2].as_ref().unwrap().layout.support().unwrap();
    assert_eq!(
        actual.continuous_region().map(f64::to_bits),
        [-1.875f64, 1e-300, 1.875, 1e-200].map(f64::to_bits)
    );
    assert_eq!(actual.raster_reference(), [-1, 9]);
    assert_eq!(
        expanded.image().unwrap().0.pixels(),
        &[[-2., 4., 0.5, 1.5]; 20]
    );
    assert_eq!(probe.created.load(Ordering::SeqCst), 1);
    assert_eq!(
        probe.query_owner.load(Ordering::SeqCst),
        probe.render_owner.load(Ordering::SeqCst)
    );
    bank.retire_processor_resources();
    assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
}

#[test]
fn complete_input_representation_role_and_samples_refuse_before_provider_work() {
    let viewport = input();
    let empty = EffectFloatImage::empty(format(), ImageSampling::UNIT_SQUARE).unwrap();
    let expanded = signed_input(ImageSampling::UNIT_SQUARE);
    let wrong_format = EffectFloatImage::empty(
        format().with_domain(EffectColorDomain::Data),
        ImageSampling::UNIT_SQUARE,
    )
    .unwrap();
    let wrong_sampling = EffectFloatImage::empty(
        format(),
        ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(2, 1).unwrap(),
            [mondrian_core::Rational::new(1, 1); 2],
        )
        .unwrap(),
    )
    .unwrap();
    let mut invalid = input();
    invalid.pixels_mut().last_mut().unwrap()[0] = f32::NAN;
    let invalid = EffectFloatImage::from_frame(invalid, [-7, 9]).unwrap();
    for role in [
        EffectFloatProcessorInputRole::SingleImage,
        EffectFloatProcessorInputRole::NoImage,
    ] {
        let probe = Arc::new(Probe::default());
        let (key, compiled, node) = graph(Arc::new(Factory {
            probe: probe.clone(),
            role,
            supported: true,
        }));
        let mut bank = session(8192);
        let cases = if role == EffectFloatProcessorInputRole::SingleImage {
            vec![
                None,
                Some(EffectFloatImageInput::Viewport(expanded.image().unwrap().0)),
                Some(EffectFloatImageInput::Complete(wrong_format.view())),
                Some(EffectFloatImageInput::Complete(wrong_sampling.view())),
                Some(EffectFloatImageInput::Complete(invalid.view())),
            ]
        } else {
            vec![
                Some(EffectFloatImageInput::Complete(empty.view())),
                Some(EffectFloatImageInput::Complete(expanded.view())),
            ]
        };
        for value in cases {
            for produce in [false, true] {
                let mut control = EffectProcessorControl::uncancelled();
                let result = if produce {
                    bank.produce_processor_image_f32(
                        &compiled,
                        node,
                        value,
                        viewport.extent(),
                        format(),
                        viewport.sampling(),
                        19,
                        &mut control,
                    )
                    .map(|image| image.layout())
                } else {
                    bank.query_processor_image_layout_f32(
                        &compiled,
                        node,
                        value,
                        viewport.extent(),
                        format(),
                        viewport.sampling(),
                        19,
                        &mut control,
                    )
                };
                assert!(
                    matches!(
                        result,
                        Err(EffectFloatExecutionError::CustomProcessor(
                            EffectExecutionError::InputUnavailable { .. }
                                | EffectExecutionError::FloatInput { .. }
                        ))
                    ),
                    "{result:?}"
                );
            }
        }
        assert_eq!(probe.created.load(Ordering::SeqCst), 0);
        assert!(probe.inputs.lock().unwrap().is_empty());
        assert!(!effect_extension_runtime_status(&key).unwrap().disabled);
    }
}

#[test]
fn complete_input_capacity_is_charged_beside_the_original_active_and_output_grants() {
    let viewport = input();
    let input = signed_input(ImageSampling::UNIT_SQUARE);
    let probe = Arc::new(Probe::default());
    let (key, compiled, node) = graph(Arc::new(Factory {
        probe: probe.clone(),
        role: EffectFloatProcessorInputRole::SingleImage,
        supported: true,
    }));
    assert!(input.retained_bytes() > input.layout().pixel_bytes());
    let exact = input.retained_bytes() + PROBE_ACTIVE_BYTES;
    let mut bank = session(exact - 1);
    let query = |bank: &mut EffectExecutionSession| {
        bank.query_processor_image_layout_f32(
            &compiled,
            node,
            Some(EffectFloatImageInput::Complete(input.view())),
            viewport.extent(),
            format(),
            viewport.sampling(),
            19,
            &mut EffectProcessorControl::uncancelled(),
        )
    };
    assert!(matches!(
        query(&mut bank),
        Err(EffectFloatExecutionError::CustomProcessor(
            EffectExecutionError::CustomProcessorBudgetExceeded { .. }
        ))
    ));
    assert_eq!(probe.created.load(Ordering::SeqCst), 0);
    bank.reconfigure(EffectExecutionSessionConfig {
        max_processor_instances: 4,
        max_processor_bytes: 1024,
        ..EffectExecutionSessionConfig::uncached(exact)
    });
    query(&mut bank).unwrap();
    let output = bank.produce_processor_image_f32(
        &compiled,
        node,
        Some(EffectFloatImageInput::Complete(input.view())),
        viewport.extent(),
        format(),
        viewport.sampling(),
        19,
        &mut EffectProcessorControl::uncancelled(),
    );
    assert!(matches!(
        output,
        Err(EffectFloatExecutionError::CustomProcessor(
            EffectExecutionError::CustomProcessorBudgetExceeded { .. }
        ))
    ));
    assert_eq!(
        probe.renders.load(Ordering::SeqCst),
        0,
        "output admission precedes allocation/DSP"
    );
    query(&mut bank).unwrap();
    assert_eq!(
        probe.created.load(Ordering::SeqCst),
        1,
        "refusal retains the healthy owner"
    );
    assert!(!effect_extension_runtime_status(&key).unwrap().disabled);
    bank.retire_processor_resources();
    assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
}

#[test]
fn borrowed_bank_accepts_complete_input_under_the_waiting_invocations_exact_grant() {
    let entering = Arc::new(signed_input(ImageSampling::UNIT_SQUARE));
    let layout = entering.layout();
    let pointer = entering.image().unwrap().0.pixels().as_ptr() as usize;
    let probe = Arc::new(Probe::default());
    let (_, child, node) = graph(Arc::new(Factory {
        probe: probe.clone(),
        role: EffectFloatProcessorInputRole::SingleImage,
        supported: true,
    }));
    let viewport = input();
    let working = 2 * viewport.retained_bytes()
        + 8
        + PROBE_ACTIVE_BYTES
        + entering.retained_bytes()
        + 2 * 7 * 3 * std::mem::size_of::<[f32; 4]>();
    let (_, parent, _) = graph(Arc::new(BorrowingFactory {
        graph: child,
        node,
        image_output: true,
        entering: Some(entering),
    }));
    let mut bank = session(working);
    for seed in [3, 11] {
        let output = bank
            .apply_compiled_rgba_f32(
                viewport.view(),
                &parent,
                seed,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(output.pixels(), &[[0.25, -0.5, 1.5, 1.]; 6]);
        assert_eq!(bank.diagnostics().processor_instances, 2);
    }
    assert_eq!(probe.created.load(Ordering::SeqCst), 1);
    assert_eq!(probe.queries.load(Ordering::SeqCst), 2);
    assert_eq!(probe.renders.load(Ordering::SeqCst), 2);
    let observed = probe.inputs.lock().unwrap();
    assert_eq!(
        *observed,
        vec![Some(InputFact { layout, pointer: Some(pointer) }); 4]
    );
    bank.retire_processor_resources();
    assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
}
