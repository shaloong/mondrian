//! Actual author topology -> frozen program -> original source job/bank.
use super::*;
use mondrian_core::{
    timeline_data::ClipContent, AssetId, ExecutionCancellationToken, FramePosition, Rational,
    TimelineTime,
};
use mondrian_effects::*;
use mondrian_timeline::{Clip, EffectImageInput, EffectImageInputSource, Sequence, Track};
use std::num::NonZeroU16;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
struct Reader {
    expanded: bool,
    empty: bool,
}

impl EffectFloatProcessorFactory for Reader {
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        EffectFloatProcessorInputRole::NamedImages(NonZeroU16::new(2).unwrap())
    }
    fn requires_input_service(&self) -> bool {
        true
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::new(
            ColorFrameAlphaFormats::ALL,
            EffectAlphaOutputContract::Fixed(ColorFrameAlpha::PremultipliedFloat),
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
        Ok(Box::new(self.clone()))
    }
}

fn failed(error: EffectTemporalExecutionError) -> EffectProcessorInvocationError {
    EffectProcessorInvocationError::InputFailed(Box::new(EffectExecutionError::InputUnavailable {
        reason: error.to_string(),
    }))
}

impl EffectFloatProcessorInstance for Reader {
    fn process(
        &mut self,
        output: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        let scope = control.input_scope::<crate::PreparedTimelineClipInputPlan>().unwrap();
        let request = EffectProcessorInputRequest {
            time: scope.placement().clip_time,
            frame_extent: output.extent(),
            region: EffectProcessorInputRegion::FullFrame,
            sampling: output.sampling(),
            format: output.format().with_alpha(if self.expanded {
                ColorFrameAlpha::PremultipliedFloat
            } else {
                // Native ports request Float but raw Source actually declares
                // Coverage. The shared miss must retain the same producer
                // image when requested again with that returned format.
                ColorFrameAlpha::StraightFloat
            }),
            deadline: Instant::now() + Duration::from_secs(30),
        };
        let mut kept = Vec::new();
        for slot in 0..2 {
            let held = kept
                .iter()
                .map(|(tile, _): &(EffectFrameTileF32, [i32; 2])| tile.retained_bytes())
                .sum();
            let value = resources
                .resolve_named_input_f32(slot, request, held, control)
                .map_err(failed)?;
            kept.push(value.into_image().expect("connected input, including exact empty image"));
        }
        assert_eq!(kept[0].1, kept[1].1);
        assert_eq!(kept[0].0.pixels(), kept[1].0.pixels());
        let value = if self.empty {
            assert!(kept[0].0.pixels().is_empty());
            [0.; 4]
        } else if self.expanded {
            assert_eq!(kept[0].1, [-2, -1]);
            assert_eq!(kept[0].0.frame_extent(), EffectFrameExtent::new(6, 4));
            assert_eq!(
                kept[0].0.format().alpha(),
                ColorFrameAlpha::PremultipliedFloat
            );
            assert_eq!(kept[0].0.pixels()[7], [1., 1., -2., 1.5]);
            kept[0].0.pixels()[7]
        } else {
            assert_eq!(kept[0].1, [0, 0]);
            assert_eq!(
                kept[0].0.format().alpha(),
                ColorFrameAlpha::StraightCoverage
            );
            assert!(kept[0].0.pixels().iter().all(|pixel| *pixel == [0.25, 0.5, 0.75, 1.]));
            [0.25, 0.5, 0.75, 1.]
        };
        output.pixels_mut().fill(value);
        Ok(None)
    }
}

fn reader(expanded: bool, empty: bool) -> EffectNode {
    let kind = EffectType::External(format!(
        "test.authored-upstream.{}",
        mondrian_core::EffectId::new()
    ));
    register_effect_definition(
        EffectDefinition::new(
            kind.key(),
            "Authored input reader",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Nondeterministic,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_image_input_processor_factory(
            Box::new([]),
            Arc::new(|effect, _, _| Ok(Some(effect.params.clone()))),
            Arc::new(move |ports| {
                assert_eq!(ports, &["Right", "Left"]);
                Ok(Arc::new(Reader { expanded, empty }))
            }),
            std::mem::size_of::<Reader>(),
        ),
    )
    .unwrap();
    instantiate_effect_node(kind).unwrap()
}

fn scene(
    expanded: bool,
    empty: bool,
    calls: &Arc<Calls>,
) -> (Sequence, mondrian_core::ClipId, mondrian_core::EffectId) {
    let mut sequence = Sequence::new("Authored upstream");
    sequence.settings.resolution = mondrian_core::Resolution { width: 4, height: 3 };
    sequence.settings.frame_rate = Rational::new(24, 1);
    sequence.settings.color.working_color_space = WorkingColorSpace::LinearRec709;
    sequence.video_tracks.clear();
    let mut track = Track::new_video("Picture");
    let mut clip = Clip::new(
        AssetId::new(),
        TimelineTime::new(2, 1).unwrap(),
        TimelineTime::new(3, 1).unwrap(),
    )
    .unwrap();
    clip.content = ClipContent::SolidColor {
        color: Color { r: 0.25, g: 0.5, b: 0.75, a: 1. },
        asset_id: AssetId::new(),
    };
    if expanded {
        let mut factory = Expanded::new(calls.clone());
        factory.alpha = ColorFrameAlpha::PremultipliedFloat;
        factory.sample_alpha = 1.5;
        factory.empty = empty;
        clip.add_effect_node(effect_in_domain(
            factory,
            EffectColorDomainContract::SCENE_LINEAR,
        ));
    }
    let read = reader(expanded, empty);
    let effect = read.id;
    clip.add_effect_node(read);
    clip.set_effect_image_inputs(
        effect,
        Some(
            ["Right", "Left"]
                .map(|port| EffectImageInput {
                    port: port.into(),
                    source: EffectImageInputSource::Upstream,
                })
                .into(),
        ),
    )
    .unwrap();
    let id = clip.id;
    track.add_clip(clip).unwrap();
    sequence.video_tracks.push(track);
    (sequence, id, effect)
}

fn hidden_picture(
    sequence: &mut Sequence,
    consumer: mondrian_core::ClipId,
    effect: mondrian_core::EffectId,
    expanded: bool,
) -> mondrian_core::ClipId {
    let mut picture = Clip::new_solid_color(
        AssetId::new(),
        Color { r: 0.25, g: 0.5, b: 0.75, a: 1. },
        TimelineTime::new(3, 1).unwrap(),
        TimelineTime::new(1, 1).unwrap(),
    )
    .unwrap();
    picture.clip_time_in = TimelineTime::new(2, 1).unwrap();
    picture.transform.set_position(glam::Vec2::new(2., 1.));
    let id = picture.id;
    let clip = sequence.find_clip_mut(consumer).unwrap();
    if expanded {
        picture.add_effect_node(clip.effects.remove(0));
    }
    clip.set_effect_image_inputs(
        effect,
        Some(
            ["Right", "Left"]
                .map(|port| EffectImageInput {
                    port: port.into(),
                    source: EffectImageInputSource::ClipImage { clip_id: id },
                })
                .into(),
        ),
    )
    .unwrap();
    let mut track = Track::new_video("Hidden picture");
    track.is_visible = false;
    track.add_clip(picture).unwrap();
    sequence.video_tracks.push(track);
    id
}

fn render_case(expanded: bool, empty: bool, external: bool) {
    let calls = Arc::new(Calls::default());
    let (mut sequence, clip, effect) = scene(expanded, empty, &calls);
    let picture = if external {
        hidden_picture(&mut sequence, clip, effect, expanded)
    } else {
        clip
    };
    let saved = serde_json::to_value(&sequence).unwrap();
    let program = Arc::new(crate::PreparedVisualProgram::prepare(&sequence).unwrap());
    assert!(program.blockers().is_empty());
    let mut scratch = TimelineCompositeScratch::default();
    let source_resolves = std::cell::Cell::new(0usize);
    for (attempt, frame) in [60, 63, 61, 63].into_iter().enumerate() {
        let evaluation = crate::TimelineEvaluationRequest::preview(
            FramePosition::new(frame, Rational::new(1, 24)),
            1.,
        );
        let plan = scratch.evaluate_prepared_visual_program(&program, evaluation).unwrap();
        let [crate::TimelineRenderPlanElement::SolidColor(layer)] = plan.elements.as_slice() else {
            panic!("actual author Solid plan")
        };
        assert_eq!(layer.placement.clip_id, clip);
        let extent = EffectFrameExtent::new(4, 3);
        let owner = crate::TimelineFrameExecutionRequest::new(
            evaluation,
            attempt as u64 + 1,
            EffectExecutionContinuity::Discontinuous,
            extent,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let scope = Arc::new(program.clip_processor_input_plan(layer.placement, &owner).unwrap());
        let authority = crate::TimelineFrameExecutionAuthority::new(
            owner.generation(),
            owner.continuity(),
            owner.cancellation().clone(),
        );
        let mut fetch =
            |selected: &crate::PreparedTimelineClipInputPlan,
             batch: &crate::TimelineTemporalDemandBatch,
             _: Option<&CpuColorFrame>,
             space,
             admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
             control: &mut EffectProcessorControl<'_>| {
                if batch
                    .source_demands()
                    .iter()
                    .any(|demand| !demand.effect_request.input_roi().region().is_empty())
                {
                    source_resolves.set(source_resolves.get() + 1);
                }
                assert_eq!(batch.source_demands().len(), 1);
                assert_eq!(selected.placement().clip_id, picture);
                assert_eq!(
                    batch.source_demands()[0].effect_request.time(),
                    if external {
                        TimelineTime::new(frame - 24, 24).unwrap()
                    } else {
                        layer.placement.clip_time
                    }
                );
                selected.prepare_sources(
                    batch,
                    space,
                    &mut |_, _| panic!("Solid has an original host-owned source"),
                    admit,
                    control,
                )
            };
        let mut inputs = crate::TimelineProcessorInputExecution::new(authority, &mut fetch);
        let element = TimelineCompositeElement::SolidColor(TimelineSolidColorLayer {
            color: layer.color,
            opacity: layer.opacity,
            blend_mode: layer.blend_mode,
            transform: layer.transform,
            effect_graph: layer.effect_graph.clone(),
            frame_seed: layer.frame_seed,
            processor_input_plan: Some(scope.clone()),
        });
        let output = inputs
            .with_clip_inputs(
                &scope,
                None,
                WorkingColorSpace::LinearRec709,
                &mut EffectProcessorControl::uncancelled(),
                |control| {
                    composite_timeline_elements_color_frame(
                        4,
                        3,
                        &[element],
                        TimelineCompositeOptions::default(),
                        test_color_runtime(WorkingColorSpace::LinearRec709),
                        &mut scratch,
                        control,
                    )
                },
            )
            .unwrap()
            .unwrap();
        let expected = if empty {
            [0.; 4]
        } else if expanded {
            [1., 1., -2., 1.5]
        } else {
            [0.25, 0.5, 0.75, 1.]
        };
        assert!(output.rgba_f32().data.iter().all(|value| *value == expected));
        assert_eq!(serde_json::to_value(&sequence).unwrap(), saved);
        assert_eq!(
            calls.image.load(Ordering::SeqCst),
            if expanded && !empty { attempt + 1 } else { 0 },
            "one prefix DSP per named call, shared by both ports"
        );
        assert_eq!(calls.viewport.load(Ordering::SeqCst), 0);
        assert_eq!(
            source_resolves.get(),
            if empty { 0 } else { attempt + 1 },
            "one pixel source resolution per invocation, shared by all ports"
        );
    }
}

#[test]
fn authored_upstream_ports_share_complete_float_prefix_on_the_original_bank() {
    render_case(true, false, false);
}

#[test]
fn authored_upstream_fixed_source_and_empty_prefix_keep_their_actual_domains() {
    render_case(false, false, false);
    render_case(true, true, false);
}

#[test]
fn authored_hidden_picture_ports_share_one_complete_producer_at_its_own_time() {
    render_case(true, false, true);
}

#[test]
fn moving_hidden_picture_refreshes_nominal_range_and_preserves_the_factory() {
    let (mut sequence, consumer, effect) = scene(false, false, &Arc::new(Calls::default()));
    let picture = hidden_picture(&mut sequence, consumer, effect, false);
    let evaluation =
        crate::TimelineEvaluationRequest::preview(FramePosition::new(60, Rational::new(1, 24)), 1.);
    let layout = |program: &crate::PreparedVisualProgram| {
        let plan = crate::evaluate_prepared_visual_program(program, evaluation).unwrap();
        let [crate::TimelineRenderPlanElement::SolidColor(layer)] = plan.elements.as_slice() else {
            panic!("only the consumer contributes")
        };
        program
            .clip_effect_program(layer.placement)
            .unwrap()
            .image_input_layout(effect)
            .unwrap()
            .clone()
    };
    let (old, new) = crate::prepared_visual_program::with_stable_effect_registry(|| {
        let mut cache = crate::PreparedVisualProgramCache::default();
        let mut sequence = sequence.clone();
        let prepare =
            |cache: &mut crate::PreparedVisualProgramCache, sequence: &Sequence| match cache
                .prepare(sequence)
            {
                Ok(program) => Some(layout(&program)),
                Err(crate::PreparedVisualProgramError::EffectRegistryChanged { .. }) => None,
                Err(error) => panic!("visual program preparation failed: {error}"),
            };
        let old = prepare(&mut cache, &sequence)?;
        sequence.find_clip_mut(picture).unwrap().position = TimelineTime::new(9, 2).unwrap();
        let new = prepare(&mut cache, &sequence)?;
        Some((old, new))
    });
    assert_eq!(new.provider_revision(), old.provider_revision());
    for (before, after) in old.ports().iter().zip(new.ports()) {
        assert_eq!(before.name, after.name);
        assert_eq!(
            before.nominal_range,
            EffectImageInputNominalRange::Finite(
                mondrian_core::TimelineTimeRange::new(
                    TimelineTime::new(1, 1).unwrap(),
                    TimelineTime::new(1, 1).unwrap()
                )
                .unwrap(),
            )
        );
        assert_eq!(
            after.nominal_range,
            EffectImageInputNominalRange::Finite(
                mondrian_core::TimelineTimeRange::new(
                    TimelineTime::new(5, 2).unwrap(),
                    TimelineTime::new(1, 1).unwrap()
                )
                .unwrap(),
            )
        );
    }
}

#[test]
fn authored_upstream_rejects_foreign_program_proof_and_out_of_layout_slot() {
    let (sequence, _, effect) = scene(false, false, &Arc::new(Calls::default()));
    let first = crate::PreparedVisualProgram::prepare(&sequence).unwrap();
    let second = crate::PreparedVisualProgram::prepare(&sequence).unwrap();
    let plan = crate::evaluate_prepared_visual_program(
        &first,
        crate::TimelineEvaluationRequest::preview(FramePosition::new(60, Rational::new(1, 24)), 1.),
    )
    .unwrap();
    let crate::TimelineRenderPlanElement::SolidColor(layer) = &plan.elements[0] else {
        panic!()
    };
    let binding = first
        .clip_effect_program(layer.placement)
        .unwrap()
        .named_image_input_binding(effect)
        .unwrap();
    assert_eq!(
        first.clip_named_image_source(layer.placement, binding, 0).unwrap().0,
        EffectImageInputSource::Upstream
    );
    assert!(first
        .clip_named_image_source(layer.placement, binding, binding.slot_count().get())
        .is_err());
    assert!(second.clip_named_image_source(layer.placement, binding, 0).is_err());
    assert!(second.clip_requires_source_image(layer.placement, &layer.effect_graph).is_err());
}

#[test]
fn authored_media_upstream_uses_actual_bank_reference_instead_of_canvas_or_allocation() {
    let calls = Arc::new(Calls::default());
    let (mut sequence, clip, _) = scene(true, false, &calls);
    sequence.find_clip_mut(clip).unwrap().content = ClipContent::Media {
        asset_id: AssetId::new(),
        interpretation: Default::default(),
    };
    let program = Arc::new(crate::PreparedVisualProgram::prepare(&sequence).unwrap());
    let evaluation =
        crate::TimelineEvaluationRequest::preview(FramePosition::new(60, Rational::new(1, 24)), 1.);
    let plan = crate::evaluate_prepared_visual_program(&program, evaluation).unwrap();
    let [crate::TimelineRenderPlanElement::Media(media)] = plan.elements.as_slice() else {
        panic!("named Upstream must not erase the original Media source")
    };
    assert!(!media.effect_graph.requires_source_image()); // Actual NoImage role.
    assert!(program
        .clip_requires_source_image(media.placement, &media.effect_graph)
        .unwrap());
    let canvas = EffectFrameExtent::new(4, 3);
    let raw = EffectFrameExtent::new(2, 2);
    let owner = crate::TimelineFrameExecutionRequest::new(
        evaluation,
        31,
        EffectExecutionContinuity::Continuous,
        canvas,
        canvas.full_frame_roi(),
        ExecutionCancellationToken::new(),
    );
    let scope = Arc::new(program.clip_processor_input_plan(media.placement, &owner).unwrap());
    let current = CpuColorFrame::working(WorkingRgbaF32Frame {
        width: raw.width(),
        height: raw.height(),
        sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
        alpha: ColorFrameAlpha::StraightCoverage,
        color_space: WorkingColorSpace::LinearRec709,
        data: vec![[0.25, 0.5, 0.75, 1.]; 4],
    });
    let saved = current.rgba_f32().data.clone();
    let mut fetch = |selected: &crate::PreparedTimelineClipInputPlan,
                     batch: &crate::TimelineTemporalDemandBatch,
                     _: Option<&CpuColorFrame>,
                     space,
                     admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
                     control: &mut EffectProcessorControl<'_>| {
        assert_eq!(batch.source_demands().len(), 1);
        assert_eq!(batch.source_demands()[0].effect_request.frame_extent(), raw);
        selected.prepare_sources(
            batch,
            space,
            &mut |_, _| Ok(current.clone()),
            admit,
            control,
        )
    };
    let mut inputs = crate::TimelineProcessorInputExecution::new(
        crate::TimelineFrameExecutionAuthority::new(
            owner.generation(),
            owner.continuity(),
            owner.cancellation().clone(),
        ),
        &mut fetch,
    );
    let mut bank =
        EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(64 * 1024 * 1024));
    let frame = current.rgba_f32();
    let input = EffectFloatFrameView::new(
        raw,
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            frame.alpha,
        ),
        frame.sampling,
        &frame.data,
    );
    let result = inputs
        .with_clip_inputs(
            &scope,
            Some(&current),
            WorkingColorSpace::LinearRec709,
            &mut EffectProcessorControl::uncancelled(),
            |control| {
                control.with_input_scope(scope.clone(), |control| {
                    bank.execute_compiled_image_from_frame_f32(
                        input,
                        &media.effect_graph,
                        media.frame_seed,
                        control,
                    )
                })
            },
        )
        .unwrap()
        .unwrap();
    let (frame, origin) = result.image().unwrap();
    assert_eq!(origin, [0, 0]);
    assert_eq!(frame.extent(), raw);
    assert!(frame.pixels().iter().all(|pixel| *pixel == [1., 1., -2., 1.5]));
    assert_eq!(calls.image.load(Ordering::SeqCst), 1);
    assert_eq!(calls.viewport.load(Ordering::SeqCst), 0);
    assert_eq!(current.rgba_f32().data, saved);
}

#[test]
fn authored_source_dependencies_follow_named_prefixes_and_keep_true_source_cuts() {
    let (mut sequence, clip, _) = scene(false, false, &Arc::new(Calls::default()));
    let source = sequence.find_clip_mut(clip).unwrap();
    source.content = ClipContent::Media {
        asset_id: AssetId::new(),
        interpretation: Default::default(),
    };
    let second = reader(false, false);
    let id = second.id;
    source.add_effect_node(second);
    source
        .set_effect_image_inputs(
            id,
            Some(
                ["Right", "Left"]
                    .map(|port| EffectImageInput {
                        port: port.into(),
                        source: EffectImageInputSource::Upstream,
                    })
                    .into(),
            ),
        )
        .unwrap();
    let evaluation =
        crate::TimelineEvaluationRequest::preview(FramePosition::new(60, Rational::new(1, 24)), 1.);
    let original = crate::PreparedVisualProgram::prepare(&sequence).unwrap();
    let plan = crate::evaluate_prepared_visual_program(&original, evaluation).unwrap();
    assert!(matches!(
        plan.elements.as_slice(),
        [crate::TimelineRenderPlanElement::Media(_)]
    ));
    let (generator, probe) =
        crate::timeline_composite::source_materialization_tests::source_node_with_pixel_when(
            [0.25, -0.5, 1.75, 1.5],
            |_| true,
        );
    sequence.find_clip_mut(clip).unwrap().effects.insert(0, generator);
    let cut = crate::PreparedVisualProgram::prepare(&sequence).unwrap();
    let plan = crate::evaluate_prepared_visual_program(&cut, evaluation).unwrap();
    assert!(matches!(
        plan.elements.as_slice(),
        [crate::TimelineRenderPlanElement::SolidColor(_)]
    ));
    probe.assert_untouched();
}
