//! Clip image publication uses producer coordinates, not an eager viewport crop.
use super::*;
use mondrian_effects::{
    EffectAlphaContract, EffectAlphaOutputContract, EffectFloatFrame, EffectFloatImage,
    EffectFloatImageInput, EffectFloatImageLayout, EffectFloatImageOutput, EffectFloatImageRegion,
    EffectFloatProcessorFactory, EffectFloatProcessorInstance, EffectFloatProcessorPreparation,
    EffectFloatProcessorSizing, EffectFloatProcessorStorage, EffectFrameExtent, EffectImageSupport,
    EffectProcessorControl, EffectProcessorFeedback, EffectProcessorInputRegion,
    EffectProcessorInvocationError, EffectProcessorResources,
};
use std::sync::atomic::AtomicUsize;

#[path = "image_output/upstream.rs"]
mod upstream;

#[derive(Debug, Default)]
struct Calls {
    prepared: AtomicUsize,
    viewport: AtomicUsize,
    image: AtomicUsize,
    returned_bytes: AtomicUsize,
}

#[derive(Debug, Clone)]
struct Expanded {
    calls: Arc<Calls>,
    alpha: ColorFrameAlpha,
    sample_alpha: f32,
    empty: bool,
    regional: bool,
    support_offset_x: i32,
}

impl Expanded {
    fn new(calls: Arc<Calls>) -> Self {
        Self {
            calls,
            alpha: ColorFrameAlpha::StraightCoverage,
            sample_alpha: 1.,
            empty: false,
            regional: false,
            support_offset_x: 0,
        }
    }
    fn sample(&self, x: i32, y: i32) -> [f32; 4] {
        let mut value = pixel(x, y);
        value[3] = self.sample_alpha;
        value
    }
}

fn pixel(x: i32, y: i32) -> [f32; 4] {
    [x as f32 + 2., y as f32 + 1., -2., 1.]
}

fn layout(
    request: EffectFloatProcessorPreparation,
    sampling: mondrian_core::ImageSampling,
    empty: bool,
    support_offset_x: i32,
) -> EffectFloatImageLayout {
    let height = i64::from(request.height);
    let signed_offset = i64::from(support_offset_x);
    if empty {
        return EffectFloatImageLayout::new(None, request.format, sampling)
            .unwrap()
            .with_support(EffectImageSupport::new([0.; 4], [0; 4], [0, height]).unwrap())
            .unwrap();
    }
    EffectFloatImageLayout::new(
        Some((EffectFrameExtent::new(6, 4), [support_offset_x - 2, -1])),
        request.format,
        sampling,
    )
    .unwrap()
    .with_support(
        EffectImageSupport::new(
            [
                (signed_offset - 1) as f64,
                (height - 2) as f64,
                (signed_offset + 3) as f64,
                height as f64,
            ],
            [signed_offset - 1, height - 2, signed_offset + 3, height],
            [0, height],
        )
        .unwrap(),
    )
    .unwrap()
}

impl EffectFloatProcessorFactory for Expanded {
    fn supports_image_output(&self) -> bool {
        true
    }
    fn supports_image_layout(&self) -> bool {
        true
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::new(
            mondrian_core::ColorFrameAlphaFormats::ALL,
            EffectAlphaOutputContract::Fixed(self.alpha),
        )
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
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        control.check()?;
        self.calls.prepared.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(self.clone()))
    }
}

impl EffectFloatProcessorInstance for Expanded {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        _: &mut EffectProcessorControl<'_>,
        _: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        self.calls.viewport.fetch_add(1, Ordering::SeqCst);
        let empty = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(0, 0),
            frame.format(),
            frame.sampling(),
            Vec::new(),
        )
        .unwrap();
        let (extent, format, sampling, mut data) = std::mem::replace(frame, empty).into_parts();
        let width = extent.width() as usize;
        for (i, value) in data.iter_mut().enumerate() {
            *value = if self.empty {
                [0.; 4]
            } else {
                self.sample((i % width) as i32, (i / width) as i32)
            };
        }
        *frame =
            EffectFloatFrame::from_pixels(extent, format.with_alpha(self.alpha), sampling, data)
                .unwrap();
        Ok(None)
    }
    fn query_image_layout(
        &mut self,
        request: EffectFloatProcessorPreparation,
        _: Option<EffectFloatImageInput<'_>>,
        sampling: mondrian_core::ImageSampling,
        _: &serde_json::Value,
        _: i64,
        _: &mut EffectProcessorControl<'_>,
        _: &mut EffectProcessorResources<'_>,
    ) -> Result<
        (EffectFloatImageLayout, Option<EffectProcessorFeedback>),
        EffectProcessorInvocationError,
    > {
        let mut request = request;
        request.format = request.format.with_alpha(self.alpha);
        Ok((
            layout(request, sampling, self.empty, self.support_offset_x),
            None,
        ))
    }
    fn produce_image(
        &mut self,
        request: EffectFloatProcessorPreparation,
        _: Option<EffectFloatImageInput<'_>>,
        sampling: mondrian_core::ImageSampling,
        coverage: EffectProcessorInputRegion,
        _: &serde_json::Value,
        _: i64,
        _: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<
        (
            mondrian_effects::EffectFloatImageOutput,
            Option<EffectProcessorFeedback>,
        ),
        EffectProcessorInvocationError,
    > {
        self.calls.image.fetch_add(1, Ordering::SeqCst);
        let mut request = request;
        request.format = request.format.with_alpha(self.alpha);
        let layout = layout(request, sampling, self.empty, self.support_offset_x);
        let Some((extent, origin)) = layout.raster() else {
            resources.acquire_image_output(0, 0).map_err(|refusal| {
                EffectProcessorInvocationError::PreflightBudgetRefused { refusal, feedback: None }
            })?;
            return Ok((
                mondrian_effects::EffectFloatImageOutput::Complete(
                    EffectFloatImage::empty(layout.format(), sampling)
                        .unwrap()
                        .with_support(layout.support().unwrap())
                        .unwrap(),
                ),
                None,
            ));
        };
        let regional = self.regional && coverage != EffectProcessorInputRegion::FullFrame;
        let (extent, origin) = if regional {
            let roi = coverage.pixel_roi(extent, origin).unwrap();
            (
                EffectFrameExtent::new(roi.width(), roi.height()),
                [origin[0] + roi.x() as i32, origin[1] + roi.y() as i32],
            )
        } else {
            (extent, origin)
        };
        let bytes = (extent.width() * extent.height()) as usize * size_of::<[f32; 4]>();
        resources.acquire_image_output(bytes, bytes).map_err(|refusal| {
            EffectProcessorInvocationError::PreflightBudgetRefused { refusal, feedback: None }
        })?;
        let mut data = Vec::with_capacity((extent.width() * extent.height()) as usize);
        data.extend((0..extent.height() as i32).flat_map(|y| {
            let this = &*self;
            (0..extent.width() as i32).map(move |x| {
                let [x, y] = [origin[0] + x - this.support_offset_x, origin[1] + y];
                if (-1..3).contains(&x) && (0..2).contains(&y) {
                    this.sample(x, y)
                } else {
                    // Valid emission in padding must not enter logical coverage.
                    [
                        90.,
                        90.,
                        90.,
                        if this.alpha == ColorFrameAlpha::Opaque {
                            1.
                        } else {
                            0.
                        },
                    ]
                }
            })
        }));
        let frame = (!data.is_empty()).then(|| {
            EffectFloatFrame::from_pixels(extent, request.format, sampling, data).unwrap()
        });
        let image = if regional {
            let backing = frame.map(|frame| (frame, origin));
            EffectFloatImageOutput::Region(
                EffectFloatImageRegion::new(layout, coverage, backing).unwrap(),
            )
        } else {
            let frame = frame.expect("complete expanded fixture has pixels");
            EffectFloatImageOutput::Complete(
                EffectFloatImage::from_frame(frame, origin)
                    .unwrap()
                    .with_support(layout.support().unwrap())
                    .unwrap(),
            )
        };
        self.calls.returned_bytes.store(image.retained_bytes(), Ordering::SeqCst);
        resources
            .acquire_image_output(image.retained_bytes(), image.retained_bytes())
            .map_err(
                |refusal| EffectProcessorInvocationError::PreflightBudgetRefused {
                    refusal,
                    feedback: None,
                },
            )?;
        Ok((image, None))
    }
}

fn graph(calls: &Arc<Calls>) -> Arc<CompiledEffectGraph> {
    graph_for(Expanded::new(calls.clone()))
}

fn graph_for(factory: Expanded) -> Arc<CompiledEffectGraph> {
    graph_in_domain(factory, EffectColorDomainContract::SCENE_LINEAR)
}

fn graph_in_domain(
    factory: Expanded,
    domain: EffectColorDomainContract,
) -> Arc<CompiledEffectGraph> {
    PreparedEffectProgram::prepare(
        &[effect_in_domain(factory, domain)],
        &[],
        WorkingColorSpace::LinearRec709,
    )
    .unwrap()
    .evaluate(mondrian_core::TimelineTime::ZERO)
    .unwrap()
}

fn effect_in_domain(
    factory: Expanded,
    domain: EffectColorDomainContract,
) -> mondrian_effects::EffectNode {
    let kind = EffectType::External(format!(
        "test.clip-image.{}",
        mondrian_core::EffectId::new()
    ));
    register_effect_definition(
        EffectDefinition::new(
            kind.key(),
            "Expanded Clip output",
            Default::default(),
            domain,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Nondeterministic,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_custom_float_processor_factory(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            EffectCachePolicy::Uncacheable,
            Arc::new(factory),
        )
        .with_extension_contract(
            mondrian_effects::EffectExtensionContract::new("fixture-v1")
                .with_runtime_failure_policy(
                    mondrian_effects::EffectExtensionRuntimeFailurePolicy::DisableDefinition,
                ),
        ),
    )
    .unwrap();
    mondrian_effects::instantiate_effect_node(kind).unwrap()
}

#[test]
fn expanded_clip_image_uses_original_transform_and_excludes_allocation_fringe() {
    let calls = Arc::new(Calls::default());
    let input = working_frame(&[128; 2 * 2 * 4], 2, 2);
    let element = TimelineCompositeElement::Media(TimelineMediaLayer {
        frame: &input,
        opacity: 1.,
        blend_mode: BlendMode::Normal,
        transform: [1., 0., 1., 0., 1., 0.],
        effect_graph: graph(&calls),
        frame_seed: 37,
        processor_input_plan: None,
    });
    let mut scratch = TimelineCompositeScratch::default();
    let output = composite_timeline_elements_color_frame_with_diagnostics(
        4,
        3,
        &[element],
        TimelineCompositeOptions::default(),
        test_color_runtime(WorkingColorSpace::LinearRec709),
        &mut scratch,
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    for (i, actual) in output.frame.rgba_f32().data.iter().enumerate() {
        let [x, y] = [(i % 4) as i32, (i / 4) as i32];
        let expected = if y < 2 { pixel(x - 1, y) } else { [0.; 4] };
        assert_eq!(*actual, expected, "expanded Clip pixel at ({x},{y})");
    }
    assert_eq!(calls.viewport.load(Ordering::SeqCst), 0);
    assert_eq!(calls.image.load(Ordering::SeqCst), 1);
}

fn render(
    scratch: &mut TimelineCompositeScratch,
    graph: Arc<CompiledEffectGraph>,
    source_extent: (u32, u32),
    transform: [f32; 6],
) -> Result<(WorkingRgbaF32Frame, TimelineCompositeExecutionDiagnostics), TimelineCompositeError> {
    let source = working_frame(
        &vec![128; (source_extent.0 * source_extent.1 * 4) as usize],
        source_extent.0,
        source_extent.1,
    );
    let saved = source.rgba_f32().data.clone();
    let element = TimelineCompositeElement::Media(TimelineMediaLayer {
        frame: &source,
        opacity: 1.,
        blend_mode: BlendMode::Normal,
        transform,
        effect_graph: graph,
        frame_seed: 37,
        processor_input_plan: None,
    });
    let result = composite_timeline_elements_color_frame_with_diagnostics(
        4,
        3,
        &[element],
        TimelineCompositeOptions::default(),
        test_color_runtime(WorkingColorSpace::LinearRec709),
        scratch,
        &mut EffectProcessorControl::uncancelled(),
    );
    assert_eq!(
        source.rgba_f32().data,
        saved,
        "borrowed input remains immutable"
    );
    result.map(|result| (result.frame.rgba_f32().clone(), result.execution))
}

#[test]
fn independent_image_output_does_not_enter_fixed_canvas_first_layer_initialization() {
    let calls = Arc::new(Calls::default());
    let (output, evidence) = render(
        &mut TimelineCompositeScratch::default(),
        graph(&calls),
        (4, 3),
        [1., 0., 0., 0., 1., 0.],
    )
    .unwrap();
    for (i, actual) in output.data.iter().enumerate() {
        let [x, y] = [(i % 4) as i32, (i / 4) as i32];
        assert_eq!(*actual, if x < 3 && y < 2 { pixel(x, y) } else { [0.; 4] });
    }
    assert_eq!(evidence.direct_first_layer_initializations, 0);
    assert_eq!(calls.viewport.load(Ordering::SeqCst), 0);
    assert_eq!(calls.image.load(Ordering::SeqCst), 1);
}

#[test]
fn identity_composition_pulls_only_canvas_pixels_and_preserves_signed_support() {
    for alpha in [
        ColorFrameAlpha::StraightCoverage,
        ColorFrameAlpha::PremultipliedFloat,
    ] {
        for offset in [0., 0.25] {
            let execute = |regional| {
                let calls = Arc::new(Calls::default());
                let mut factory = Expanded::new(calls.clone());
                factory.alpha = alpha;
                factory.sample_alpha = 0.625;
                factory.regional = regional;
                let (output, _) = render(
                    &mut TimelineCompositeScratch::default(),
                    graph_for(factory),
                    (4, 3),
                    [1., 0., offset, 0., 1., 0.],
                )
                .unwrap();
                assert_eq!(calls.image.load(Ordering::SeqCst), 1);
                (output, calls.returned_bytes.load(Ordering::SeqCst))
            };
            let (complete, full_bytes) = execute(false);
            let (regional, requested_bytes) = execute(true);
            assert_eq!(regional.alpha, complete.alpha);
            assert_eq!(regional.data, complete.data);
            if offset == 0. {
                assert!(requested_bytes < full_bytes);
            } else {
                assert_eq!(requested_bytes, full_bytes);
            }
        }
    }
}

#[test]
fn regional_composition_preserves_alpha_when_producer_support_misses_the_canvas() {
    for (support_offset_x, expected_regional_bytes) in [(8, 0), (5, 3 * size_of::<[f32; 4]>())] {
        // First no backing intersects the canvas. Then only backing outside
        // the producer's declared support intersects it.
        let execute = |regional| {
            let calls = Arc::new(Calls::default());
            let mut factory = Expanded::new(calls.clone());
            factory.alpha = ColorFrameAlpha::PremultipliedFloat;
            factory.sample_alpha = 0.625;
            factory.regional = regional;
            factory.support_offset_x = support_offset_x;
            let (output, _) = render(
                &mut TimelineCompositeScratch::default(),
                graph_for(factory),
                (4, 3),
                [1., 0., 0., 0., 1., 0.],
            )
            .unwrap();
            assert_eq!(calls.image.load(Ordering::SeqCst), 1);
            (output, calls.returned_bytes.load(Ordering::SeqCst))
        };
        let (complete, _) = execute(false);
        let (regional, regional_bytes) = execute(true);
        assert_eq!(regional_bytes, expected_regional_bytes);
        assert_eq!(complete.alpha, ColorFrameAlpha::PremultipliedFloat);
        assert_eq!(regional.alpha, complete.alpha);
        assert_eq!(regional.data, complete.data);
    }
}

#[test]
fn empty_image_and_opaque_exterior_preserve_actual_coverage() {
    for empty in [false, true] {
        let calls = Arc::new(Calls::default());
        let mut factory = Expanded::new(calls.clone());
        factory.empty = empty;
        if !empty {
            factory.alpha = ColorFrameAlpha::Opaque;
        }
        let (output, _) = render(
            &mut TimelineCompositeScratch::default(),
            graph_for(factory),
            (2, 2),
            [1., 0., 1., 0., 1., 0.],
        )
        .unwrap();
        assert_eq!(output.alpha, ColorFrameAlpha::StraightCoverage);
        for (i, actual) in output.data.iter().enumerate() {
            let [x, y] = [(i % 4) as i32, (i / 4) as i32];
            assert_eq!(
                *actual,
                if !empty && y < 2 {
                    pixel(x - 1, y)
                } else {
                    [0.; 4]
                }
            );
        }
        assert_eq!(calls.viewport.load(Ordering::SeqCst), 0);
        assert_eq!(calls.image.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn image_integer_placement_preserves_float_signal_and_resampling_excludes_fringe() {
    for (fractional, sample_alpha) in [(false, 1.5), (true, 0.5), (true, 0.0)] {
        let calls = Arc::new(Calls::default());
        let mut factory = Expanded::new(calls.clone());
        factory.alpha = ColorFrameAlpha::PremultipliedFloat;
        factory.sample_alpha = sample_alpha;
        let (output, _) = render(
            &mut TimelineCompositeScratch::default(),
            graph_for(factory),
            (2, 2),
            [1., 0., if fractional { 0.5 } else { 1. }, 0., 1., 0.],
        )
        .unwrap();
        assert_eq!(output.alpha, ColorFrameAlpha::PremultipliedFloat);
        for (i, actual) in output.data.iter().enumerate() {
            let [x, y] = [(i % 4) as i32, (i / 4) as i32];
            let expected = if y >= 2 || fractional && x >= 3 {
                [0.; 4]
            } else if fractional {
                [x as f32 + 1.5, y as f32 + 1.0, -2.0, sample_alpha]
            } else {
                let mut value = pixel(x - 1, y);
                value[3] = sample_alpha;
                value
            };
            assert_eq!(
                *actual, expected,
                "fractional={fractional}, alpha={sample_alpha}, ({x},{y})"
            );
        }
        assert_eq!(calls.viewport.load(Ordering::SeqCst), 0);
        assert_eq!(calls.image.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn image_capacity_refusal_does_not_replay_or_quarantine_the_valid_processor() {
    let calls = Arc::new(Calls::default());
    let graph = graph(&calls);
    let key = graph
        .graph()
        .nodes
        .iter()
        .find_map(|node| match &node.kind {
            mondrian_effects::EffectGraphNodeKind::UnaryEffect {
                op: mondrian_effects::EffectRenderOp::Custom { key, .. },
                ..
            } => Some(key.clone()),
            _ => None,
        })
        .unwrap();
    let mut scratch = TimelineCompositeScratch::default();
    // Explicit fixture capacity, not a project/default limit. Its six-by-four
    // backing exceeds the fixed-frame estimate; the actual transfer must refuse.
    let grant = (6 * 4 * std::mem::size_of::<[f32; 4]>() - 1) as u64;
    scratch.reconfigure_cpu_working_set(TimelineCpuWorkingSetGrant {
        max_active_bytes: grant,
        max_retained_scratch_bytes: 0,
    });
    let error = render(
        &mut scratch,
        graph.clone(),
        (2, 2),
        [1., 0., 1., 0., 1., 0.],
    )
    .unwrap_err();
    let TimelineCompositeError::FloatEffect {
        reason: EffectFloatExecutionError::WorkingSetBudgetExceeded { required_bytes, budget_bytes },
    } = error
    else {
        panic!("actual capacity transfer must refuse: {error:?}")
    };
    assert_eq!(budget_bytes as u64, grant);
    assert!(required_bytes > budget_bytes);
    assert!(required_bytes >= calls.returned_bytes.load(Ordering::SeqCst));
    assert_eq!(
        calls.image.load(Ordering::SeqCst),
        1,
        "no replay after actual DSP"
    );
    assert_eq!(
        scratch.effect_execution.diagnostics().processor_instances,
        1
    );
    assert!(!mondrian_effects::effect_extension_runtime_status(&key).unwrap().disabled);
    scratch.reconfigure_cpu_working_set(TimelineCpuWorkingSetGrant {
        max_active_bytes: required_bytes as u64,
        max_retained_scratch_bytes: 0,
    });
    let (output, _) = render(&mut scratch, graph, (2, 2), [1., 0., 1., 0., 1., 0.]).unwrap();
    assert_eq!(output.data[0], pixel(-1, 0));
    assert_eq!(
        calls.prepared.load(Ordering::SeqCst),
        1,
        "healthy original owner retained"
    );
    assert_eq!(calls.image.load(Ordering::SeqCst), 2);
    assert_eq!(calls.viewport.load(Ordering::SeqCst), 0);
}

#[derive(Clone)]
struct CompositeProxy {
    source: CpuColorFrame,
    graph: Arc<CompiledEffectGraph>,
    cpu: TimelineCpuVisualExecutionLease,
    endpoint: bool,
    prepared: Arc<AtomicUsize>,
}

impl std::fmt::Debug for CompositeProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CompositeProxy")
    }
}

impl EffectFloatProcessorFactory for CompositeProxy {
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::COVERAGE_OPERATION
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        let bytes = std::mem::size_of::<Self>()
            + self.source.rgba_f32().data.capacity() * std::mem::size_of::<[f32; 4]>();
        EffectFloatProcessorStorage::new(bytes, bytes)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        control.check()?;
        self.prepared.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(self.clone()))
    }
}

impl EffectFloatProcessorInstance for CompositeProxy {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        let media = TimelineMediaLayer {
            frame: &self.source,
            opacity: 1.,
            blend_mode: BlendMode::Normal,
            transform: [1., 0., 1., 0., 1., 0.],
            effect_graph: self.graph.clone(),
            frame_seed: 37,
            processor_input_plan: None,
        };
        let element = if self.endpoint {
            TimelineCompositeElement::CrossDissolve(TimelineCrossDissolveLayer {
                left: TimelineTransitionInput::Media(media),
                right: TimelineTransitionInput::Transparent,
                progress: 0.,
            })
        } else {
            TimelineCompositeElement::Media(media)
        };
        let held = self.source.rgba_f32().data.capacity() * std::mem::size_of::<[f32; 4]>();
        let output = composite_timeline_input_f32_with_resources(
            4,
            3,
            &[element],
            TimelineCompositeOptions::default(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            WorkingColorSpace::LinearRec709,
            &self.cpu,
            resources,
            held,
            control,
            None,
        )
        .map_err(|error| {
            EffectProcessorInvocationError::InputFailed(Box::new(match error {
                TimelineCompositeError::FloatEffect { reason } => {
                    EffectExecutionError::FloatInput { error: Box::new(reason) }
                }
                error => EffectExecutionError::InputUnavailable { reason: error.to_string() },
            }))
        })?;
        *frame = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(output.width, output.height),
            scene_linear_float_format(output.alpha),
            output.sampling,
            output.data,
        )
        .unwrap();
        Ok(None)
    }
}

fn proxy_graph(proxy: CompositeProxy) -> Arc<CompiledEffectGraph> {
    let kind = EffectType::External(format!(
        "test.clip-image.parent.{}",
        mondrian_core::EffectId::new()
    ));
    register_effect_definition(
        EffectDefinition::new(
            kind.key(),
            "Original-bank image publication",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Nondeterministic,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_custom_float_processor_factory(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            EffectCachePolicy::Uncacheable,
            Arc::new(proxy),
        ),
    )
    .unwrap();
    PreparedEffectProgram::prepare(
        &[mondrian_effects::instantiate_effect_node(kind).unwrap()],
        &[],
        WorkingColorSpace::LinearRec709,
    )
    .unwrap()
    .evaluate(mondrian_core::TimelineTime::ZERO)
    .unwrap()
}

#[test]
fn expanded_clip_and_transition_endpoint_borrow_the_original_processing_bank() {
    for endpoint in [false, true] {
        let calls = Arc::new(Calls::default());
        let prepared = Arc::new(AtomicUsize::new(0));
        let scratch = TimelineCompositeScratch::default();
        let graph = proxy_graph(CompositeProxy {
            source: working_frame(&[128; 2 * 2 * 4], 2, 2),
            graph: graph(&calls),
            cpu: scratch.cpu_visual_execution_lease(),
            endpoint,
            prepared: prepared.clone(),
        });
        let input = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(4, 3),
            scene_linear_float_format(ColorFrameAlpha::StraightCoverage),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.; 4]; 12],
        )
        .unwrap();
        let mut owner = EffectExecutionSession::default();
        for invocation in 1..=2 {
            let output = owner
                .apply_compiled_rgba_f32(
                    input.view(),
                    &graph,
                    37,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap();
            for (i, actual) in output.pixels().iter().enumerate() {
                let [x, y] = [(i % 4) as i32, (i / 4) as i32];
                assert_eq!(*actual, if y < 2 { pixel(x - 1, y) } else { [0.; 4] });
            }
            assert_eq!(owner.diagnostics().processor_instances, 2);
            assert_eq!(calls.image.load(Ordering::SeqCst), invocation);
            assert_eq!(calls.viewport.load(Ordering::SeqCst), 0);
            assert_eq!(prepared.load(Ordering::SeqCst), 1);
            assert_eq!(calls.prepared.load(Ordering::SeqCst), 1);
        }
    }
}

#[test]
fn complete_image_publication_uses_the_same_owner_rgb_converter_in_both_modes() {
    let calls = Arc::new(Calls::default());
    let producer = graph_in_domain(
        Expanded::new(calls.clone()),
        EffectColorDomainContract::preserving(EffectColorDomain::DisplayEncodedRgb {
            color_space: mondrian_core::ColorSpace::Rec709,
        }),
    );
    let transition = *producer
        .domain_plan()
        .transitions
        .iter()
        .find(|transition| transition.consumer.is_none())
        .unwrap();
    let runtime = test_color_runtime(WorkingColorSpace::LinearRec709);
    let mut expected = [pixel(-1, 0)];
    runtime
        .process_transition(
            &mut expected,
            transition,
            &mut crate::RenderCpuColorExecutionSession::default(),
        )
        .unwrap();
    let (resident, _) = render(
        &mut TimelineCompositeScratch::default(),
        producer.clone(),
        (2, 2),
        [1., 0., 1., 0., 1., 0.],
    )
    .unwrap();
    assert_eq!(resident.data[0], expected[0]);
    let scratch = TimelineCompositeScratch::default();
    let parent = proxy_graph(CompositeProxy {
        source: working_frame(&[128; 2 * 2 * 4], 2, 2),
        graph: producer,
        cpu: scratch.cpu_visual_execution_lease(),
        endpoint: false,
        prepared: Arc::new(AtomicUsize::new(0)),
    });
    assert!(
        !parent.domain_plan().requires_conversion(),
        "only the nested image graph crosses RGB domains"
    );
    let input = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(4, 3),
        scene_linear_float_format(ColorFrameAlpha::StraightCoverage),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        vec![[0.; 4]; 12],
    )
    .unwrap();
    let mut owner = EffectExecutionSession::default();
    let mut color = crate::RenderCpuColorExecutionSession::default();
    let mut conversions = 0;
    let borrowed = owner
        .apply_compiled_rgba_f32_with_domain_processor(
            input.view(),
            &parent,
            37,
            runtime.cache_key(),
            |pixels, transition| {
                conversions += 1;
                runtime.process_transition(pixels, transition, &mut color)
            },
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    assert_eq!(
        conversions, 2,
        "the original converter is loaned into nested complete-image work"
    );
    assert_eq!(borrowed.pixels(), resident.data);
    assert_eq!(owner.diagnostics().processor_instances, 2);
    assert_eq!(calls.viewport.load(Ordering::SeqCst), 0);
}
