use super::*;
use mondrian_core::types::BlendMode as CoreBlendMode;
use mondrian_core::{
    effect_data::EffectType,
    timeline_data::{TimelineClipEndpointContext, TimelineClipExecutionRef},
    AssetId, ClipId, SequenceId, SequenceRevision, TimelineTime, VideoTransitionId,
};
use mondrian_effects::*;
use std::sync::atomic::AtomicUsize;

#[derive(Debug, Default)]
struct Counts {
    prepared: AtomicUsize,
    processed: AtomicUsize,
}

#[derive(Clone)]
struct Factory {
    counts: Arc<Counts>,
    graphs: Option<[Arc<CompiledEffectGraph>; 2]>,
    cpu: Option<TimelineCpuVisualExecutionLease>,
    cross: bool,
    reject: bool,
}

impl std::fmt::Debug for Factory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Generated input control")
    }
}

fn failure(error: impl std::fmt::Display) -> EffectProcessorInvocationError {
    EffectProcessorInvocationError::InputFailed(Box::new(EffectExecutionError::InputUnavailable {
        reason: error.to_string(),
    }))
}

impl EffectFloatProcessorFactory for Factory {
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        if self.graphs.is_none() {
            EffectFloatProcessorInputRole::NoImage
        } else {
            EffectFloatProcessorInputRole::SingleImage
        }
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        if self.graphs.is_none() {
            if self.cross {
                EffectAlphaContract::new(
                    ColorFrameAlphaFormats::NONE,
                    EffectAlphaOutputContract::Fixed(ColorFrameAlpha::StraightCoverage),
                )
            } else {
                EffectAlphaContract::SOURCE_FLOAT
            }
        } else {
            EffectAlphaContract::NATIVE_FLOAT
        }
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        let retained = std::mem::size_of::<Self>();
        EffectFloatProcessorStorage::new(retained, retained)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        control.check()?;
        if self.graphs.is_none() {
            self.counts.prepared.fetch_add(1, Ordering::SeqCst);
        }
        Ok(Box::new(self.clone()))
    }
}

impl EffectFloatProcessorInstance for Factory {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        params: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        control.check()?;
        let Some(graphs) = &self.graphs else {
            let bias = params["bias"].as_f64().unwrap() as f32;
            // Negotiate a real Float output while reusing the already admitted
            // output allocation. The temporary empty value owns no pixels.
            let empty = EffectFloatFrame::from_pixels(
                EffectFrameExtent::new(0, 0),
                scene_linear_float_format(ColorFrameAlpha::StraightFloat),
                frame.sampling(),
                Vec::new(),
            )
            .unwrap();
            let (extent, format, sampling, mut pixels) =
                std::mem::replace(frame, empty).into_parts();
            let alpha = if self.cross { 0.75 } else { 1.25 };
            let association = if self.cross {
                ColorFrameAlpha::StraightCoverage
            } else {
                ColorFrameAlpha::StraightFloat
            };
            pixels.fill([-2.0 + bias, 4.0 - bias, 0.5, alpha]);
            *frame = EffectFloatFrame::from_pixels(
                extent,
                format.with_alpha(association),
                sampling,
                pixels,
            )
            .unwrap();
            self.counts.processed.fetch_add(1, Ordering::SeqCst);
            return Ok(None);
        };
        let image = EffectProcessorInputImage {
            support: mondrian_effects::EffectProcessorInputSupport::Raster,
            time: TimelineTime::new(1, 2).unwrap(),
            extent: frame.extent(),
            sampling: frame.sampling(),
            format: scene_linear_float_format(ColorFrameAlpha::PremultipliedFloat),
            roi: if params["metadata"].as_bool().unwrap() {
                EffectPixelRoi::new(0, 0, 0, 0)
            } else {
                frame.extent().full_frame_roi()
            },
            origin: [0, 0],
        };
        let transition = VideoTransitionId::new();
        let sequence = SequenceId::new();
        let placement = |endpoint| TimelineClipExecutionRef {
            sequence_id: sequence,
            sequence_revision: SequenceRevision::INITIAL,
            clip_id: ClipId::new(),
            clip_time: image.time,
            endpoint,
        };
        let media = |placement, graph| crate::TimelineMediaPlan {
            analysis: None,
            placement,
            asset_id: AssetId::new(),
            color_space_override: None,
            pixel_aspect_ratio_override: None,
            field_order_override: None,
            alpha_interpretation: Default::default(),
            frame_rate_override: None,
            source_sample: mondrian_core::SourceSampleTarget::covering(image.time),
            opacity: 1.0,
            blend_mode: CoreBlendMode::Normal,
            transform: [1., 0., 0., 0., 1., 0.],
            effect_graph: graph,
            frame_seed: 12,
            auto_tone_map: false,
        };
        let count = if self.cross { 2 } else { 1 };
        let parent = frame.retained_bytes();
        let containers = std::mem::size_of::<crate::TimelineRenderPlanElement>()
            + count * std::mem::size_of::<crate::TimelineCompositeInputSource>()
            + usize::from(self.cross) * std::mem::size_of::<crate::TimelineCrossDissolvePlan>();
        resources
            .acquire_transient(parent + containers)
            .map_err(|e| failure(format!("{e:?}")))?;
        let mut sources = Vec::with_capacity(count);
        let mut selected = |side, graph| {
            let placement = placement(side);
            sources.push(crate::TimelineCompositeInputSource::Generated {
                placement,
                processor_input_plan: None,
            });
            media(placement, graph)
        };
        let graph = |i: usize| {
            if self.reject {
                identity_compiled_effect_graph().unwrap()
            } else {
                graphs[i].clone()
            }
        };
        let element = if self.cross {
            crate::TimelineRenderPlanElement::CrossDissolve(Box::new(
                crate::TimelineCrossDissolvePlan {
                    transition_id: transition,
                    left: crate::TimelineTransitionInputPlan::Media(selected(
                        TimelineClipEndpointContext::TransitionLeft { transition_id: transition },
                        graph(0),
                    )),
                    right: crate::TimelineTransitionInputPlan::Media(selected(
                        TimelineClipEndpointContext::TransitionRight { transition_id: transition },
                        graph(1),
                    )),
                    progress: 0.25,
                },
            ))
        } else {
            crate::TimelineRenderPlanElement::Media(selected(
                TimelineClipEndpointContext::Ordinary,
                graph(0),
            ))
        };
        let work = crate::PreparedTimelineCompositeInput::prepare(
            image,
            12,
            vec![element],
            sources,
            mondrian_core::Resolution {
                width: image.extent.width(),
                height: image.extent.height(),
            },
            WorkingColorSpace::LinearRec709,
            self.cpu.as_ref().unwrap().clone(),
        );
        if self.reject {
            assert!(
                work.is_err(),
                "Generated cannot stand in for a live original Source"
            );
            return Ok(None);
        }
        let work = work.map_err(failure)?;
        let held = parent + work.retained_source_bytes() + std::mem::size_of_val(&work);
        resources.acquire_transient(held).map_err(|e| failure(format!("{e:?}")))?;
        let tile = Box::new(work).execute(resources, held, control).map_err(failure)?;
        assert_eq!(tile.time(), image.time);
        assert_eq!(tile.sampling(), image.sampling);
        assert_eq!(tile.format(), image.format);
        if image.roi.is_empty() {
            assert!(tile.pixels().is_empty());
        } else {
            *frame = EffectFloatFrame::from_pixels(
                image.extent,
                tile.format(),
                image.sampling,
                tile.try_into_pixels().expect("owned composite output"),
            )
            .unwrap();
        }
        Ok(None)
    }
}

fn definition(factory: Factory) -> EffectType {
    let kind = EffectType::External(format!("test.generated-input.{}", ClipId::new()));
    register_effect_definition(
        EffectDefinition::new(
            kind.key(),
            "Generated input control",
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
            Arc::new(|node, _| Ok(Some(node.params.clone()))),
            None,
            EffectCachePolicy::Uncacheable,
            Arc::new(factory),
        ),
    )
    .unwrap();
    kind
}

#[test]
fn complete_generated_media_and_endpoints_preserve_pixels_without_raw_frames() {
    for cross in [false, true] {
        let counts = Arc::new(Counts::default());
        let kind = definition(Factory {
            counts: counts.clone(),
            graphs: None,
            cpu: None,
            cross,
            reject: false,
        });
        let graphs = [0., 1.].map(|bias| {
            let mut node = EffectNode::new(kind.clone());
            node.params = serde_json::json!({"bias": bias});
            let graph =
                PreparedEffectProgram::prepare(&[node], &[], WorkingColorSpace::LinearRec709)
                    .unwrap()
                    .evaluate(TimelineTime::new(1, 2).unwrap())
                    .unwrap();
            assert!(!graph.requires_source_image());
            graph
        });
        let scratch = TimelineCompositeScratch::default();
        let parent = definition(Factory {
            counts: counts.clone(),
            graphs: Some(graphs),
            cpu: Some(scratch.cpu_visual_execution_lease()),
            cross,
            reject: false,
        });
        let mut node = EffectNode::new(parent);
        let programs = [true, false].map(|metadata| {
            node.params = serde_json::json!({"metadata": metadata});
            PreparedEffectProgram::prepare(
                std::slice::from_ref(&node),
                &[],
                WorkingColorSpace::LinearRec709,
            )
            .unwrap()
        });
        let graphs = programs
            .each_ref()
            .map(|program| program.evaluate(TimelineTime::new(1, 2).unwrap()).unwrap());
        let instances = 1 + if cross { 2 } else { 1 };
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: instances,
            max_processor_bytes: instances * std::mem::size_of::<Factory>(),
            ..EffectExecutionSessionConfig::uncached(1024 * 1024)
        });
        for (metadata, processed) in [
            (true, 0),
            (false, if cross { 2 } else { 1 }),
            (false, if cross { 4 } else { 2 }),
        ] {
            // Repeated pixels use one original immutable Program. Preparing
            // another Program would authorize a different instance lifetime.
            let graph = &graphs[usize::from(!metadata)];
            let frame = EffectFloatFrame::from_pixels(
                EffectFrameExtent::new(2, 1),
                scene_linear_float_format(ColorFrameAlpha::StraightFloat),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                vec![[0.; 4]; 2],
            )
            .unwrap();
            let output = session
                .apply_compiled_rgba_f32(
                    frame.view(),
                    graph,
                    12,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap();
            assert_eq!(counts.processed.load(Ordering::SeqCst), processed);
            if metadata {
                assert_eq!(counts.prepared.load(Ordering::SeqCst), 0);
            } else {
                let bias = if cross { 0.25 } else { 0.0 };
                let alpha = if cross { 0.75 } else { 1.25 };
                let expected: [f32; 4] = [
                    (-2.0 + bias) * alpha,
                    (4.0 - bias) * alpha,
                    0.5 * alpha,
                    alpha,
                ];
                assert_eq!(output.alpha(), ColorFrameAlpha::PremultipliedFloat);
                for pixel in output.pixels() {
                    assert_eq!(pixel.map(f32::to_bits), expected.map(f32::to_bits));
                }
                assert_eq!(
                    counts.prepared.load(Ordering::SeqCst),
                    if cross { 2 } else { 1 }
                );
            }
        }
        assert_eq!(session.diagnostics().processor_instances, instances);
        assert_eq!(session.diagnostics().cache_entries, 0);
    }
}

#[test]
fn generated_cross_dissolve_preserves_float_alpha_without_clamping() {
    let counts = Arc::new(Counts::default());
    let kind = definition(Factory {
        counts: counts.clone(),
        graphs: None,
        cpu: None,
        cross: false,
        reject: false,
    });
    let graphs = [0., 1.].map(|bias| {
        let mut node = EffectNode::new(kind.clone());
        node.params = serde_json::json!({"bias": bias});
        PreparedEffectProgram::prepare(&[node], &[], WorkingColorSpace::LinearRec709)
            .unwrap()
            .evaluate(TimelineTime::new(1, 2).unwrap())
            .unwrap()
    });
    let scratch = TimelineCompositeScratch::default();
    let kind = definition(Factory {
        counts: counts.clone(),
        graphs: Some(graphs),
        cpu: Some(scratch.cpu_visual_execution_lease()),
        cross: true,
        reject: false,
    });
    let mut node = EffectNode::new(kind);
    node.params = serde_json::json!({"metadata": false});
    let graph = PreparedEffectProgram::prepare(&[node], &[], WorkingColorSpace::LinearRec709)
        .unwrap()
        .evaluate(TimelineTime::new(1, 2).unwrap())
        .unwrap();
    let frame = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(2, 1),
        scene_linear_float_format(ColorFrameAlpha::StraightFloat),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        vec![[0.; 4]; 2],
    )
    .unwrap();
    let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
        max_processor_instances: 3,
        max_processor_bytes: 3 * std::mem::size_of::<Factory>(),
        ..EffectExecutionSessionConfig::uncached(1024 * 1024)
    });
    let output = session
        .apply_compiled_rgba_f32(
            frame.view(),
            &graph,
            12,
            &mut EffectProcessorControl::uncancelled(),
        )
        .expect("finite Float Cross Dissolve uses the original complete-image mix law");
    let alpha = 1.25;
    let interpolated_bias = 0.25;
    let expected: [f32; 4] = [
        (-2.0 + interpolated_bias) * alpha,
        (4.0 - interpolated_bias) * alpha,
        0.5 * alpha,
        alpha,
    ];
    assert_eq!(output.alpha(), ColorFrameAlpha::PremultipliedFloat);
    assert_eq!(output.pixels().len(), frame.pixels().len());
    for pixel in output.pixels() {
        assert_eq!(pixel.map(f32::to_bits), expected.map(f32::to_bits));
    }
    assert_eq!(counts.processed.load(Ordering::SeqCst), 2);
    assert_eq!(counts.prepared.load(Ordering::SeqCst), 2);
    assert_eq!(session.diagnostics().processor_instances, 3);
    assert_eq!(
        frame.pixels(),
        &[[0.; 4]; 2],
        "original source remains unchanged"
    );
}

#[test]
fn generated_binding_refuses_a_source_dependent_media_graph_before_execution() {
    let counts = Arc::new(Counts::default());
    let scratch = TimelineCompositeScratch::default();
    let kind = definition(Factory {
        counts: counts.clone(),
        graphs: Some([
            identity_compiled_effect_graph().unwrap(),
            identity_compiled_effect_graph().unwrap(),
        ]),
        cpu: Some(scratch.cpu_visual_execution_lease()),
        cross: false,
        reject: true,
    });
    let mut node = EffectNode::new(kind);
    node.params = serde_json::json!({"metadata": false});
    let graph = PreparedEffectProgram::prepare(&[node], &[], WorkingColorSpace::LinearRec709)
        .unwrap()
        .evaluate(TimelineTime::ZERO)
        .unwrap();
    let frame = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(2, 1),
        scene_linear_float_format(ColorFrameAlpha::StraightFloat),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        vec![[0.; 4]; 2],
    )
    .unwrap();
    EffectExecutionSession::default()
        .apply_compiled_rgba_f32(
            frame.view(),
            &graph,
            12,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    assert_eq!(counts.prepared.load(Ordering::SeqCst), 0);
    assert_eq!(counts.processed.load(Ordering::SeqCst), 0);
}
