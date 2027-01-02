use super::*;
use mondrian_effects::{
    EffectAlphaContract, EffectFloatFrame, EffectFloatProcessorFactory,
    EffectFloatProcessorInstance, EffectFloatProcessorPreparation, EffectFloatProcessorSizing,
    EffectFloatProcessorStorage, EffectProcessorControl, EffectProcessorFeedback,
    EffectProcessorInvocationError, EffectProcessorResources,
};
use std::sync::atomic::AtomicUsize;

#[derive(Clone)]
struct CompositeInput {
    owned: bool,
    alpha_contract: EffectAlphaContract,
    source: CpuColorFrame,
    identity: Arc<CompiledEffectGraph>,
    pass: Arc<CompiledEffectGraph>,
    cpu: TimelineCpuVisualExecutionLease,
    prepared: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    extra_held: Arc<AtomicUsize>,
    refusal: Arc<std::sync::Mutex<Option<(usize, usize)>>>,
    transform: [f32; 6],
}

impl std::fmt::Debug for CompositeInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CompositeInput")
    }
}

impl CompositeInput {
    fn elements(&self) -> [TimelineCompositeElement<'_>; 4] {
        let mut media = match identity_media(&self.source) {
            TimelineCompositeElement::Media(layer) => layer,
            _ => unreachable!(),
        };
        media.effect_graph = self.identity.clone();
        media.opacity = 0.5;
        media.transform = self.transform;
        let mut left = identity_solid(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 });
        left.effect_graph = self.identity.clone();
        left.opacity = 0.5;
        let mut right = media.clone();
        right.opacity = 0.25;
        [
            TimelineCompositeElement::SolidColor(identity_solid(Color {
                r: 0.1,
                g: 0.2,
                b: 0.3,
                a: 1.0,
            })),
            TimelineCompositeElement::Media(media),
            TimelineCompositeElement::Adjustment(TimelineAdjustmentLayer {
                processor_input_plan: None,
                effect_graph: self.pass.clone(),
                opacity: 0.25,
                blend_policy: mondrian_core::EffectPassBlendPolicy::Mix,
                frame_seed: 0,
            }),
            TimelineCompositeElement::CrossDissolve(TimelineCrossDissolveLayer {
                left: TimelineTransitionInput::SolidColor(left),
                right: TimelineTransitionInput::Media(right),
                progress: 0.25,
            }),
        ]
    }
}

impl EffectFloatProcessorFactory for CompositeInput {
    fn alpha_contract(&self) -> EffectAlphaContract {
        self.alpha_contract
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
        self.prepared.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(self.clone()))
    }
}

impl EffectFloatProcessorInstance for CompositeInput {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.owned {
            return self.process_owned(frame, control, resources);
        }
        let source = self.source.rgba_f32();
        let held = source.data.capacity() * std::mem::size_of::<[f32; 4]>()
            + self.extra_held.load(Ordering::SeqCst);
        let output = composite_timeline_input_f32_with_resources(
            source.width,
            source.height,
            &self.elements(),
            TimelineCompositeOptions::default(),
            source.sampling,
            source.color_space,
            &self.cpu,
            resources,
            held,
            control,
            None,
        )
        .map_err(|error| {
            let error = match error {
                TimelineCompositeError::FloatEffect { reason } => {
                    if let EffectFloatExecutionError::WorkingSetBudgetExceeded {
                        required_bytes,
                        budget_bytes,
                    } = &reason
                    {
                        *self.refusal.lock().unwrap() = Some((*required_bytes, *budget_bytes));
                    }
                    EffectExecutionError::FloatInput { error: Box::new(reason) }
                }
                error => EffectExecutionError::InputUnavailable { reason: error.to_string() },
            };
            EffectProcessorInvocationError::InputFailed(Box::new(error))
        })?;
        *frame = EffectFloatFrame::from_pixels(
            mondrian_effects::EffectFrameExtent::new(output.width, output.height),
            scene_linear_float_format(output.alpha),
            output.sampling,
            output.data,
        )
        .unwrap();
        Ok(None)
    }
}

fn fixture(scratch: &TimelineCompositeScratch, space: WorkingColorSpace) -> CompositeInput {
    CompositeInput {
        owned: false,
        alpha_contract: EffectAlphaContract::COVERAGE_OPERATION,
        source: CpuColorFrame::working(WorkingRgbaF32Frame {
            width: 3,
            height: 2,
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: space,
            data: vec![[0.4, 0.8, 1.2, 1.0]; 6],
        }),
        identity: compile_reference_effect_graph(&EffectRenderPlan::default()).unwrap(),
        pass: compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![mondrian_effects::EffectRenderOp::ColorAdjust {
                exposure: 1.0,
                contrast: 1.0,
                saturation: 1.0,
                working_color_space: space,
            }],
        })
        .unwrap(),
        cpu: scratch.cpu_visual_execution_lease(),
        prepared: Arc::new(AtomicUsize::new(0)),
        calls: Arc::new(AtomicUsize::new(0)),
        extra_held: Arc::new(AtomicUsize::new(0)),
        refusal: Arc::new(std::sync::Mutex::new(None)),
        transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
    }
}

fn register(fixture: &CompositeInput) -> Arc<CompiledEffectGraph> {
    let space = fixture.source.rgba_f32().color_space;
    let key = format!(
        "test.renderer.borrowed-compositor.{}",
        mondrian_core::EffectId::new()
    );
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Borrowed compositor",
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
            Arc::new(fixture.clone()),
        ),
    )
    .unwrap();
    PreparedEffectProgram::prepare(
        &[mondrian_effects::instantiate_effect_node(EffectType::External(key)).unwrap()],
        &[],
        space,
    )
    .unwrap()
    .evaluate(mondrian_core::TimelineTime::ZERO)
    .unwrap()
}

#[test]
fn borrowed_ordered_compositor_matches_independent_pixels_and_resident_owner() {
    let space = WorkingColorSpace::LinearRec709;
    let mut scratch = TimelineCompositeScratch::default();
    let fixture = fixture(&scratch, space);
    // Opaque base, media at 1/2, gain at 1/4, two endpoints over the
    // same complete base, then a dissolve at 1/4. HDR source values survive.
    let expected = [0.57578125_f64, 0.4015625, 0.60234375, 1.0];
    let resident = composite_timeline_elements_color_frame(
        3,
        2,
        &fixture.elements(),
        TimelineCompositeOptions::default(),
        test_color_runtime(space),
        &mut scratch,
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    let graph = register(&fixture);
    let mut session = EffectExecutionSession::default();
    session.bind_generation(91);
    for _ in 0..3 {
        let actual = apply_effect_graph_f32(
            &mut session,
            &mut scratch.color_execution,
            working_float_view(fixture.source.rgba_f32()),
            &graph,
            0,
            mondrian_effects::IDENTITY_AFFINE,
            test_color_runtime(space),
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(actual.pixels(), resident.rgba_f32().data);
        for pixel in actual.pixels() {
            for (actual, expected) in pixel.iter().zip(expected) {
                assert!(
                    (f64::from(*actual) - expected).abs() < 1e-6,
                    "{pixel:?} != {expected:?}"
                );
            }
        }
        assert_eq!(session.diagnostics().generation, Some(91));
        assert_eq!(session.diagnostics().cache_entries, 0);
    }
    assert_eq!(fixture.prepared.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 3);
}

impl CompositeInput {
    fn process_owned(
        &self,
        frame: &mut EffectFloatFrame,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        use crate::{
            TimelineCompositeInputSource as Source, TimelineRenderPlanElement as Element,
            TimelineTransitionInputPlan as Endpoint,
        };
        use mondrian_core::{
            timeline_data::{TimelineClipEndpointContext, TimelineClipExecutionRef},
            Resolution, TimelineTime,
        };
        use mondrian_effects::{
            EffectPixelRoi, EffectProcessorInputImage, EffectProcessorInputWork,
        };
        let resolution = Resolution { width: 3, height: 2 };
        let extent = mondrian_effects::EffectFrameExtent::new(resolution.width, resolution.height);
        let time = TimelineTime::new(-1, 7).unwrap();
        let transition_id = mondrian_core::VideoTransitionId::new();
        let placement = |endpoint| TimelineClipExecutionRef {
            sequence_id: mondrian_core::SequenceId::new(),
            sequence_revision: mondrian_core::SequenceRevision::INITIAL,
            clip_id: mondrian_core::ClipId::new(),
            clip_time: time,
            endpoint,
        };
        let solid = |color, opacity, endpoint| crate::TimelineSolidColorPlan {
            placement: placement(endpoint),
            color,
            opacity,
            blend_mode: BlendMode::Normal,
            transform: self.transform,
            effect_graph: self.identity.clone(),
            frame_seed: 17,
        };
        let media = |opacity, endpoint| crate::TimelineMediaPlan {
            analysis: None,
            placement: placement(endpoint),
            asset_id: mondrian_core::AssetId::new(),
            color_space_override: None,
            pixel_aspect_ratio_override: None,
            field_order_override: None,
            alpha_interpretation: Default::default(),
            frame_rate_override: None,
            source_sample: mondrian_core::SourceSampleTarget::covering(time),
            opacity,
            blend_mode: BlendMode::Normal,
            transform: self.transform,
            effect_graph: self.identity.clone(),
            frame_seed: 17,
            auto_tone_map: false,
        };
        for (roi, invalid_order) in [
            (extent.full_frame_roi(), true),
            (extent.full_frame_roi(), false),
            (EffectPixelRoi::new(1, 0, 2, 2), false),
            (EffectPixelRoi::new(2, 1, 0, 1), false),
        ] {
            // The fixture's frozen source already exists. Admit every newly
            // materialized canonical container/Box before constructing it.
            let expected_retained = 4 * std::mem::size_of::<Element>()
                + 4 * std::mem::size_of::<Source>()
                + std::mem::size_of::<crate::TimelineCrossDissolvePlan>()
                + self.source.rgba_f32().data.capacity() * std::mem::size_of::<[f32; 4]>();
            resources.acquire_transient(expected_retained).unwrap();
            let bottom = solid(
                Color { r: 0.1, g: 0.2, b: 0.3, a: 1. },
                0.5,
                TimelineClipEndpointContext::Ordinary,
            );
            let current = media(0.5, TimelineClipEndpointContext::Ordinary);
            let left = solid(
                Color { r: 1., g: 0., b: 0., a: 1. },
                0.5,
                TimelineClipEndpointContext::TransitionLeft { transition_id },
            );
            let right = media(
                0.25,
                TimelineClipEndpointContext::TransitionRight { transition_id },
            );
            let pixel_source = |placement| Source::Pixels {
                placement,
                frame: self.source.clone(),
                source_authoring: resolution,
                source_to_display_affine: [1., 0., 0., 0., 1., 0.],
                processor_input_plan: None,
            };
            let sources = vec![
                Source::SolidColor {
                    placement: bottom.placement,
                    processor_input_plan: None,
                },
                pixel_source(current.placement),
                Source::SolidColor {
                    placement: left.placement,
                    processor_input_plan: None,
                },
                pixel_source(right.placement),
            ];
            let mut elements = vec![
                Element::SolidColor(bottom),
                Element::Media(current),
                Element::Adjustment(crate::TimelineAdjustmentPlan {
                    placement: placement(TimelineClipEndpointContext::Ordinary),
                    effect_graph: self.pass.clone(),
                    opacity: 0.25,
                    blend_policy: mondrian_core::EffectPassBlendPolicy::Mix,
                    frame_seed: 17,
                }),
                Element::CrossDissolve(Box::new(crate::TimelineCrossDissolvePlan {
                    transition_id,
                    left: Endpoint::SolidColor(left),
                    right: Endpoint::Media(right),
                    progress: 0.25,
                })),
            ];
            let image = EffectProcessorInputImage {
                support: mondrian_effects::EffectProcessorInputSupport::Raster,
                time,
                extent,
                sampling: frame.sampling(),
                format: frame.format().with_alpha(ColorFrameAlpha::PremultipliedCoverage),
                roi,
                origin: [0, 0],
            };
            if invalid_order {
                elements.swap(0, 1);
            }
            let prepared = crate::PreparedTimelineCompositeInput::prepare(
                image,
                17,
                elements,
                sources,
                resolution,
                self.source.rgba_f32().color_space,
                self.cpu.clone(),
            );
            if invalid_order {
                assert!(prepared.is_err());
                continue;
            }
            let work = prepared.unwrap();
            assert_eq!(
                work.retained_source_bytes(),
                expected_retained,
                "aliased pixel producers retain one actual backing"
            );
            let held = work.retained_source_bytes() + std::mem::size_of_val(&work);
            resources.acquire_transient(held).unwrap();
            let tile = Box::new(work).execute(resources, held, control).unwrap();
            assert_eq!(tile.time(), time);
            assert_eq!(tile.frame_extent(), extent);
            assert_eq!(tile.sampling(), image.sampling);
            assert_eq!(tile.format(), image.format);
            assert_eq!(tile.roi(), roi);
            assert_eq!(tile.frame_seed(), 17);
            assert_eq!(tile.pixels().len(), (roi.width() * roi.height()) as usize);
            // Independent premultiplied oracle, evaluated at the requested
            // source pixel so a misplaced crop cannot pass on a uniform image.
            for (index, pixel) in tile.pixels().iter().enumerate() {
                let x = roi.x() as usize + index % roi.width() as usize;
                let y = roi.y() as usize + index / roi.width() as usize;
                let source = self.source.rgba_f32().data[y * resolution.width as usize + x];
                let background = [0.1_f64, 0.2, 0.3];
                for channel in 0..3 {
                    let expected = (if channel == 0 { 0.375 } else { 0.0 })
                        + 0.4140625 * f64::from(source[channel])
                        + 0.17578125 * background[channel];
                    assert!((f64::from(pixel[channel]) - expected).abs() < 1e-6);
                }
                assert_eq!(pixel[3], 0.859375);
            }
        }
        Ok(None)
    }
}

#[test]
fn owned_complete_input_preserves_order_aliases_exact_time_roi_and_explicit_alpha() {
    let mut scratch = TimelineCompositeScratch::default();
    let space = WorkingColorSpace::LinearRec709;
    let mut fixture = fixture(&scratch, space);
    fixture.source = CpuColorFrame::working(WorkingRgbaF32Frame {
        width: 3,
        height: 2,
        sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
        color_space: space,
        alpha: ColorFrameAlpha::StraightCoverage,
        data: (0..6)
            .map(|index| {
                [
                    0.125 * index as f32,
                    -0.25 * (index + 1) as f32,
                    1.5 + index as f32,
                    1.,
                ]
            })
            .collect(),
    });
    fixture.owned = true;
    let graph = register(&fixture);
    let mut session = EffectExecutionSession::default();
    apply_effect_graph_f32(
        &mut session,
        &mut scratch.color_execution,
        working_float_view(fixture.source.rgba_f32()),
        &graph,
        0,
        mondrian_effects::IDENTITY_AFFINE,
        test_color_runtime(space),
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn borrowed_compositor_admits_transition_capacity_without_copying_the_source() {
    for (association, translation) in [
        (None, 0.0),
        (Some(ColorFrameAlpha::PremultipliedCoverage), 1.0),
        (Some(ColorFrameAlpha::PremultipliedFloat), 0.5),
    ] {
        let mut scratch = TimelineCompositeScratch::default();
        let space = WorkingColorSpace::LinearRec709;
        let mut fixture = fixture(&scratch, space);
        if let Some(association) = association {
            fixture.alpha_contract = EffectAlphaContract::NORMAL_OVER;
            let mut source = fixture.source.rgba_f32().clone();
            source.alpha = association;
            source.data.fill([0.2, 0.4, 0.6, 0.5]);
            fixture.source = CpuColorFrame::working(source);
            fixture.transform[2] = translation;
        }
        let resident = composite_timeline_elements_color_frame(
            3,
            2,
            &fixture.elements(),
            TimelineCompositeOptions::default(),
            test_color_runtime(space),
            &mut scratch,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        let graph = register(&fixture);
        let configured_budget = 64 * 1024;
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_working_bytes: configured_budget,
            max_cache_entries: 0,
            max_cache_bytes: 0,
            ..Default::default()
        });
        let mut run = |fixture: &CompositeInput| {
            apply_effect_graph_f32(
                &mut session,
                &mut scratch.color_execution,
                working_float_view(fixture.source.rgba_f32()),
                &graph,
                0,
                mondrian_effects::IDENTITY_AFFINE,
                test_color_runtime(space),
                &mut EffectProcessorControl::uncancelled(),
            )
        };
        // Learn this invocation's actual remaining grant through an intrinsic
        // refusal; no dependency on the Session's default or its overhead size.
        fixture.extra_held.store(configured_budget * 2, Ordering::SeqCst);
        assert!(run(&fixture).is_err());
        let (_, available) = fixture.refusal.lock().unwrap().take().unwrap();
        let source_bytes =
            fixture.source.rgba_f32().data.capacity() * std::mem::size_of::<[f32; 4]>();
        let canvas_bytes = Vec::<[f32; 4]>::with_capacity(fixture.source.rgba_f32().data.len())
            .capacity()
            * std::mem::size_of::<[f32; 4]>();
        // Main canvas, both endpoints and the solid source. Normal Over
        // filters borrowed associated samples without allocating a conversion.
        let simultaneous = canvas_bytes * 4;
        let padding = available.checked_sub(source_bytes + simultaneous).unwrap();
        fixture.extra_held.store(padding + 1, Ordering::SeqCst);
        assert!(run(&fixture).is_err(), "one byte short must refuse");
        let (required, budget) = fixture.refusal.lock().unwrap().take().unwrap();
        assert_eq!(required, budget + 1);
        fixture.extra_held.store(padding, Ordering::SeqCst);
        for _ in 0..2 {
            let output = run(&fixture).expect("exact simultaneous capacity must fit");
            assert_eq!(output.pixels(), resident.rgba_f32().data);
        }
        assert_eq!(
            fixture.prepared.load(Ordering::SeqCst),
            3,
            "two interrupted instances retire; completed one reuses"
        );
        assert_eq!(session.diagnostics().cache_entries, 0);
    }
}

#[test]
fn borrowed_compositor_inherits_original_ocio_for_adjustment_domains() {
    for space in [
        WorkingColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020,
    ] {
        let mut scratch = TimelineCompositeScratch::default();
        let mut fixture = fixture(&scratch, space);
        fixture.pass = Arc::new(
            mondrian_effects::compile_reference_effect_graph_in_domain(
                &EffectRenderPlan {
                    ops: vec![mondrian_effects::EffectRenderOp::ColorAdjust {
                        exposure: 0.5,
                        contrast: 1.0,
                        saturation: 1.0,
                        working_color_space: space,
                    }],
                },
                EffectColorDomainContract::preserving(EffectColorDomain::DisplayEncodedRgb {
                    color_space: mondrian_core::ColorSpace::Rec709,
                }),
            )
            .unwrap(),
        );
        assert!(fixture.pass.domain_plan().requires_conversion());
        let expected = composite_timeline_elements_color_frame(
            3,
            2,
            &fixture.elements(),
            TimelineCompositeOptions::default(),
            test_color_runtime(space),
            &mut scratch,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        let graph = register(&fixture);
        assert!(
            !graph.domain_plan().requires_conversion(),
            "only nested work needs OCIO"
        );
        let mut session = EffectExecutionSession::default();
        for _ in 0..2 {
            let actual = apply_effect_graph_f32(
                &mut session,
                &mut scratch.color_execution,
                working_float_view(fixture.source.rgba_f32()),
                &graph,
                0,
                mondrian_effects::IDENTITY_AFFINE,
                test_color_runtime(space),
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
            assert_eq!(actual.pixels(), expected.rgba_f32().data);
            assert_eq!(
                actual.format(),
                scene_linear_float_format(expected.rgba_f32().alpha)
            );
            assert_eq!(session.diagnostics().cache_entries, 0);
        }
        assert_eq!(fixture.prepared.load(Ordering::SeqCst), 1);
    }
}

#[derive(Debug, Default)]
struct GainFacts {
    prepared: AtomicUsize,
    calls: AtomicUsize,
    dropped: AtomicUsize,
    cancel_on_process: std::sync::atomic::AtomicBool,
    stopped: std::sync::atomic::AtomicBool,
}

#[derive(Debug)]
struct Gain(Arc<GainFacts>);

impl EffectFloatProcessorFactory for Gain {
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
        EffectFloatProcessorStorage::new(64, 64)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        control.check()?;
        self.0.prepared.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Self(self.0.clone())))
    }
}

impl EffectFloatProcessorInstance for Gain {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        _: &mut EffectProcessorControl<'_>,
        _: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        self.0.calls.fetch_add(1, Ordering::SeqCst);
        for pixel in frame.pixels_mut() {
            for channel in &mut pixel[..3] {
                *channel *= 2.0;
            }
        }
        if self.0.cancel_on_process.load(Ordering::SeqCst) {
            self.0.stopped.store(true, Ordering::SeqCst);
        }
        Ok(None)
    }
}

impl Drop for Gain {
    fn drop(&mut self) {
        self.0.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn borrowed_compositor_reuses_original_nested_instances_and_retires_them_on_stop() {
    let space = WorkingColorSpace::LinearRec709;
    let mut scratch = TimelineCompositeScratch::default();
    let mut fixture = fixture(&scratch, space);
    let facts = Arc::new(GainFacts::default());
    let key = format!(
        "test.renderer.borrowed-compositor-gain.{}",
        mondrian_core::EffectId::new()
    );
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Nested gain",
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
            Arc::new(Gain(facts.clone())),
        ),
    )
    .unwrap();
    fixture.pass = PreparedEffectProgram::prepare(
        &[mondrian_effects::instantiate_effect_node(EffectType::External(key)).unwrap()],
        &[],
        space,
    )
    .unwrap()
    .evaluate(mondrian_core::TimelineTime::ZERO)
    .unwrap();
    let graph = register(&fixture);
    let mut session = EffectExecutionSession::default();
    session.bind_generation(91);
    for _ in 0..2 {
        let output = apply_effect_graph_f32(
            &mut session,
            &mut scratch.color_execution,
            working_float_view(fixture.source.rgba_f32()),
            &graph,
            0,
            mondrian_effects::IDENTITY_AFFINE,
            test_color_runtime(space),
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        for pixel in output.pixels() {
            for (actual, expected) in pixel.iter().zip([0.57578125_f64, 0.4015625, 0.60234375, 1.0])
            {
                assert!((f64::from(*actual) - expected).abs() < 1e-6);
            }
        }
        assert_eq!(
            session.diagnostics().processor_instances,
            2,
            "one original bank owns both processors"
        );
    }
    assert_eq!(fixture.prepared.load(Ordering::SeqCst), 1);
    assert_eq!(facts.prepared.load(Ordering::SeqCst), 1);
    facts.cancel_on_process.store(true, Ordering::SeqCst);
    let mut checkpoint = || {
        facts
            .stopped
            .load(Ordering::SeqCst)
            .then_some(mondrian_effects::EffectProcessorStopReason::Canceled)
    };
    let error = apply_effect_graph_f32(
        &mut session,
        &mut scratch.color_execution,
        working_float_view(fixture.source.rgba_f32()),
        &graph,
        0,
        mondrian_effects::IDENTITY_AFFINE,
        test_color_runtime(space),
        &mut EffectProcessorControl::new(&mut checkpoint),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        EffectFloatExecutionError::Stopped {
            reason: mondrian_effects::EffectProcessorStopReason::Canceled,
        }
    ));
    assert_eq!(session.diagnostics().processor_instances, 0);
    assert_eq!(facts.dropped.load(Ordering::SeqCst), 1);
    facts.cancel_on_process.store(false, Ordering::SeqCst);
    facts.stopped.store(false, Ordering::SeqCst);
    apply_effect_graph_f32(
        &mut session,
        &mut scratch.color_execution,
        working_float_view(fixture.source.rgba_f32()),
        &graph,
        0,
        mondrian_effects::IDENTITY_AFFINE,
        test_color_runtime(space),
        &mut EffectProcessorControl::uncancelled(),
    )
    .expect("same owner recovers with fresh instances and unchanged providers");
    assert_eq!(fixture.prepared.load(Ordering::SeqCst), 2);
    assert_eq!(facts.prepared.load(Ordering::SeqCst), 2);
    assert_eq!(facts.calls.load(Ordering::SeqCst), 4);
    assert_eq!(session.diagnostics().processor_instances, 2);
    assert_eq!(session.diagnostics().generation, Some(91));
    assert_eq!(session.diagnostics().cache_entries, 0);
    session.retire_processor_resources();
    assert_eq!(facts.dropped.load(Ordering::SeqCst), 2);
}

#[test]
fn borrowed_compositor_scene_lighting_tracks_the_original_layer_after_grow_bounds() {
    use mondrian_core::{SceneLightFalloff, SceneLightSample, SceneLightSource};
    use mondrian_effects::{
        EffectRenderOp, GlassChannel, GlassEffectLight, GlassGrade, GlassMaterial, GrowBoundsGrade,
        SceneLighting,
    };
    let grade = GlassGrade::new(
        GlassChannel::Alpha,
        0.,
        0.,
        0.,
        100.,
        [1.; 3],
        GlassEffectLight::Distant { direction_degrees: 0., height: 100. },
        GlassMaterial {
            ambient: 0.,
            diffuse: 100.,
            specular: 0.,
            roughness: 0.1,
            metal: 0.,
        },
        true,
    )
    .unwrap();
    let light = Arc::new(
        SceneLighting::freeze(&[SceneLightSample {
            source: SceneLightSource::Point {
                position: [0.5, 0.5, 1.0],
                falloff: SceneLightFalloff::None,
            },
            ..Default::default()
        }])
        .unwrap(),
    );
    let graph = |pad| {
        let mut ops = vec![];
        if pad {
            ops.push(EffectRenderOp::GrowBounds { grade: GrowBoundsGrade::new(1.0).unwrap() });
        }
        ops.push(EffectRenderOp::Glass { grade, lighting: None, projection: None });
        compile_reference_effect_graph(&EffectRenderPlan { ops })
            .unwrap()
            .bind_scene_lighting(Some(&light), None)
    };

    let space = WorkingColorSpace::LinearRec709;
    let mut scratch = TimelineCompositeScratch::default();
    let mut layers = fixture(&scratch, space);
    layers.pass = graph(false);
    let mut render = |padded| {
        layers.identity = graph(padded);
        let resident = composite_timeline_elements_color_frame(
            3,
            2,
            &layers.elements(),
            TimelineCompositeOptions::default(),
            test_color_runtime(space),
            &mut scratch,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        let mut session = EffectExecutionSession::default();
        session.bind_generation(92);
        let borrowed = apply_effect_graph_f32(
            &mut session,
            &mut scratch.color_execution,
            working_float_view(layers.source.rgba_f32()),
            &register(&layers),
            0,
            mondrian_effects::IDENTITY_AFFINE,
            test_color_runtime(space),
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(borrowed.pixels(), resident.rgba_f32().data);
        borrowed.pixels().to_vec()
    };
    let unpadded = render(false);
    assert!(unpadded[0][0] > unpadded[2][0]);
    // Transparent padding leaves every original flat-surface sample fixed.
    // A transform translated once by the final bounds and again at the
    // illumination stage moves the point light and breaks this equality.
    assert_eq!(render(true), unpadded);
}
