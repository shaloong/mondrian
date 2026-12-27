use super::*;
use crate::{CpuColorFrame, PreparedTimelineCompositeInput, TimelineCompositeInputSource};
use mondrian_core::WorkingColorSpace;
use mondrian_core::{ColorFrameAlpha, Resolution, WorkingRgbaF32Frame};
use mondrian_effects::{
    EffectAlphaContract, EffectFloatFrame, EffectFloatFrameView, EffectFloatProcessorFactory,
    EffectFloatProcessorInstance, EffectFloatProcessorPreparation, EffectFloatProcessorSizing,
    EffectFloatProcessorStorage, EffectProcessorFeedback, EffectProcessorInputImage,
    EffectProcessorInputRegion, EffectProcessorInputWork, EffectProcessorInvocationError,
    EffectProcessorResources,
};
use mondrian_effects::{
    EffectColorDomain, EffectExecutionError, EffectProcessorControl, EffectProcessorInputRequest,
    EffectProcessorInputService,
};
use std::{
    cell::Cell,
    sync::{OnceLock, Weak},
    time::{Duration, Instant},
};

const RASTER: Resolution = Resolution { width: 3, height: 2 };
const AFFINE: [f32; 6] = [1., 0., 0., 0., 1., 0.];

struct Facts {
    program: OnceLock<Weak<PreparedVisualProgram>>,
    cpu: crate::TimelineCpuVisualExecutionLease,
    source: CpuColorFrame,
    root_prepares: AtomicU64,
    child_prepares: AtomicU64,
}

#[derive(Clone)]
struct Processor {
    facts: Arc<Facts>,
    composite: bool,
    alpha: EffectAlphaContract,
}

impl std::fmt::Debug for Processor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScopedInputProcessor")
            .field("composite", &self.composite)
            .finish()
    }
}

fn invocation(error: EffectTemporalExecutionError) -> EffectProcessorInvocationError {
    let error = match error {
        EffectTemporalExecutionError::CustomProcessor(error) => error,
        EffectTemporalExecutionError::Canceled => EffectExecutionError::CustomProcessorStopped {
            reason: mondrian_effects::EffectProcessorStopReason::Canceled,
        },
        error => EffectExecutionError::InputUnavailable { reason: error.to_string() },
    };
    EffectProcessorInvocationError::InputFailed(Box::new(error))
}

impl EffectFloatProcessorFactory for Processor {
    fn requires_input_service(&self) -> bool {
        true
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        self.alpha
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
        let prepares = if self.composite {
            &self.facts.root_prepares
        } else {
            &self.facts.child_prepares
        };
        prepares.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(self.clone()))
    }
}

impl EffectFloatProcessorInstance for Processor {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        _: &serde_json::Value,
        seed: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        let tile = if self.composite {
            let program = self.facts.program.get().unwrap().upgrade().unwrap();
            let mut plan = input_scene_plan(&program);
            // The original canonical lower-stack plan, excluding this parent.
            assert_eq!(plan.elements.len(), 2);
            plan.elements.pop();
            let TimelineRenderPlanElement::Media(child) = &plan.elements[0] else {
                panic!("child media")
            };
            let scope =
                Arc::new(program.clip_processor_input_plan(child.placement, &owner()).unwrap());
            let sources = vec![TimelineCompositeInputSource::Pixels {
                placement: child.placement,
                frame: self.facts.source.clone(),
                source_authoring: RASTER,
                source_to_display_affine: AFFINE,
                processor_input_plan: Some(scope),
            }];
            let work = PreparedTimelineCompositeInput::prepare(
                EffectProcessorInputImage {
                    support: mondrian_effects::EffectProcessorInputSupport::Raster,
                    time: TimelineTime::new(2, 1).unwrap(),
                    extent: frame.extent(),
                    sampling: frame.sampling(),
                    format: frame.format(),
                    roi: frame.extent().full_frame_roi(),
                    origin: [0, 0],
                },
                seed,
                plan.elements,
                sources,
                RASTER,
                WorkingColorSpace::LinearRec709,
                self.facts.cpu.clone(),
            )
            .unwrap();
            let held = work.retained_source_bytes() + std::mem::size_of_val(&work);
            resources.acquire_transient(held).unwrap();
            Box::new(work).execute(resources, held, control).map_err(invocation)?
        } else {
            let request = EffectProcessorInputRequest {
                time: TimelineTime::new(-3, 16).unwrap(),
                frame_extent: frame.extent(),
                region: EffectProcessorInputRegion::FullFrame,
                format: frame.format(),
                sampling: frame.sampling(),
                deadline: Instant::now() + Duration::from_secs(30),
            };
            let (tile, origin) = resources
                .resolve_input_f32(request, 0, control)
                .map_err(invocation)?
                .into_image()
                .expect("fixture produces a real input image");
            assert_eq!(origin, [0, 0]);
            assert_eq!(tile.time(), request.time);
            assert_eq!(tile.format(), request.format);
            if self.alpha == EffectAlphaContract::NATIVE_FLOAT {
                let region = EffectProcessorInputRegion::PixelBounds { min: [1, 0], max: [3, 1] };
                let (cropped, crop_origin) = resources
                    .resolve_input_f32(
                        EffectProcessorInputRequest { region, ..request },
                        tile.retained_bytes(),
                        control,
                    )
                    .map_err(invocation)?
                    .into_image()
                    .unwrap();
                assert_eq!(crop_origin, origin);
                assert_eq!(
                    cropped.roi(),
                    region.pixel_roi(frame.extent(), origin).unwrap()
                );
                assert_eq!(cropped.format(), request.format);
                assert_eq!(cropped.pixels(), &tile.pixels()[1..3]);
                let (empty, _) = resources
                    .resolve_input_f32(
                        EffectProcessorInputRequest {
                            region: EffectProcessorInputRegion::PixelBounds {
                                min: [3, 2],
                                max: [3, 2],
                            },
                            ..request
                        },
                        tile.retained_bytes() + cropped.retained_bytes(),
                        control,
                    )
                    .map_err(invocation)?
                    .into_image()
                    .unwrap();
                assert!(empty.roi().is_empty());
                assert!(empty.pixels().is_empty());
                assert_eq!(empty.format(), request.format);
            }
            tile
        };
        frame.pixels_mut().copy_from_slice(tile.pixels());
        Ok(None)
    }
}

fn frame(value: f32) -> CpuColorFrame {
    CpuColorFrame::working(WorkingRgbaF32Frame {
        width: RASTER.width,
        height: RASTER.height,
        sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
        color_space: WorkingColorSpace::LinearRec709,
        alpha: ColorFrameAlpha::StraightCoverage,
        data: vec![[value, -0.5, 2., 1.]; (RASTER.width * RASTER.height) as usize],
    })
}

fn node(facts: &Arc<Facts>, composite: bool) -> EffectNode {
    node_with_alpha(facts, composite, EffectAlphaContract::COVERAGE_OPERATION)
}

fn node_with_alpha(facts: &Arc<Facts>, composite: bool, alpha: EffectAlphaContract) -> EffectNode {
    let key = format!("test.scoped-composite.{}", mondrian_core::EffectId::new());
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Scoped input",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: mondrian_effects::EffectDeterminism::Nondeterministic,
            roi_propagation: mondrian_effects::EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_custom_float_processor_factory(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            mondrian_effects::EffectCachePolicy::Uncacheable,
            Arc::new(Processor { facts: facts.clone(), composite, alpha }),
        ),
    )
    .unwrap();
    mondrian_effects::instantiate_effect_node(EffectType::External(key)).unwrap()
}

fn fixture() -> (
    Arc<PreparedVisualProgram>,
    Arc<Facts>,
    TimelineRenderPlan,
    Sequence,
) {
    let facts = Arc::new(Facts {
        program: OnceLock::new(),
        cpu: crate::TimelineCompositeScratch::default().cpu_visual_execution_lease(),
        source: frame(99.),
        root_prepares: AtomicU64::new(0),
        child_prepares: AtomicU64::new(0),
    });
    let mut sequence = Sequence::new("Owned complete input");
    sequence.settings.frame_rate = Rational::new(24, 1);
    sequence.settings.resolution = RASTER;
    sequence.settings.color.working_color_space = WorkingColorSpace::LinearRec709;
    sequence.video_tracks.clear();
    for composite in [false, true] {
        let mut track = Track::new_video("Source scope");
        let start = TimelineTime::new(if composite { 2 } else { 1 }, 1).unwrap();
        let mut clip = Clip::new(AssetId::new(), start, TimelineTime::new(5, 1).unwrap()).unwrap();
        clip.set_constant_source_time_map(
            TimelineTime::new(if composite { 10 } else { 20 }, 1).unwrap(),
            if composite {
                TimeScale::ONE
            } else {
                TimeScale::new(3, 2).unwrap()
            },
        )
        .unwrap();
        clip.add_effect_node(node(&facts, composite));
        track.add_clip(clip).unwrap();
        sequence.video_tracks.push(track);
    }
    let program = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
    facts.program.set(Arc::downgrade(&program)).unwrap(); // No program/factory Arc cycle.
    let plan = input_scene_plan(&program);
    (program, facts, plan, sequence)
}

fn owner() -> TimelineFrameExecutionRequest {
    let extent = EffectFrameExtent::new(RASTER.width, RASTER.height);
    TimelineFrameExecutionRequest::new(
        crate::TimelineEvaluationRequest::export(FramePosition::new(48, Rational::new(1, 24))),
        89,
        EffectExecutionContinuity::Continuous,
        extent,
        extent.full_frame_roi(),
        ExecutionCancellationToken::new(),
    )
}

#[test]
fn source_free_float_clip_input_preserves_extended_alpha_on_original_bank() {
    let facts = Arc::new(Facts {
        program: OnceLock::new(),
        cpu: crate::TimelineCompositeScratch::default().cpu_visual_execution_lease(),
        source: frame(99.),
        root_prepares: AtomicU64::new(0),
        child_prepares: AtomicU64::new(0),
    });
    let pixel = [0.25, -0.5, 1.75, 1.5];
    let (generator, probe) =
        crate::timeline_composite::source_materialization_tests::source_node_with_pixel_when(
            pixel,
            |_| true,
        );
    let mut sequence = Sequence::new("Float upstream Title input");
    sequence.settings.frame_rate = Rational::new(24, 1);
    sequence.settings.resolution = RASTER;
    sequence.settings.color.working_color_space = WorkingColorSpace::LinearRec709;
    sequence.video_tracks.clear();
    let mut clip = Clip::new_basic_title(
        "Unreachable glyphs",
        "Uninstalled font: source-free Float input needs no glyph producer",
        TimelineTime::ONE,
        TimelineTime::new(5, 1).unwrap(),
    )
    .unwrap();
    clip.add_effect_node(generator);
    clip.add_effect_node(node_with_alpha(
        &facts,
        false,
        EffectAlphaContract::NATIVE_FLOAT,
    ));
    let mut track = Track::new_video("Title");
    track.add_clip(clip).unwrap();
    sequence.video_tracks.push(track);
    let program = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
    let plan = input_scene_plan(&program);
    let TimelineRenderPlanElement::SolidColor(title) = &plan.elements[0] else {
        panic!("source-free graph retains its original Clip on the output canvas");
    };
    let scope = program.clip_processor_input_plan(title.placement, &owner()).unwrap();
    assert!(scope.title_image_domain().is_none());
    probe.assert_untouched();
    let mut resolve = |_: &PreparedTimelineClipInputPlan,
                       _: &TimelineTemporalDemandBatch,
                       _: Option<&CpuColorFrame>,
                       _: WorkingColorSpace,
                       _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
                       _: &mut EffectProcessorControl<'_>| {
        panic!("ordinary source-free Float graph must not ask a raw producer for pixels")
    };
    let mut runtime = TimelineProcessorInputExecution::new(
        TimelineFrameExecutionAuthority::new(
            owner().generation(),
            owner().continuity(),
            owner().cancellation().clone(),
        ),
        &mut resolve,
    );
    let input = EffectFloatFrameView::new(
        owner().frame_extent(),
        mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        &facts.source.rgba_f32().data,
    );
    let mut session = EffectExecutionSession::default();
    for canceled in [false, false, true] {
        let mut check =
            || canceled.then_some(mondrian_effects::EffectProcessorStopReason::Canceled);
        let mut control = EffectProcessorControl::new(&mut check);
        let result = runtime
            .with_clip_inputs(
                &scope,
                None,
                WorkingColorSpace::LinearRec709,
                &mut control,
                |control| {
                    session.apply_compiled_rgba_f32(
                        input,
                        &title.effect_graph,
                        title.frame_seed,
                        control,
                    )
                },
            )
            .unwrap();
        if canceled {
            assert!(matches!(
                result,
                Err(mondrian_effects::EffectFloatExecutionError::Stopped { .. })
            ));
        } else {
            let output = result.expect("Float upstream input preserves alpha above coverage range");
            assert_eq!(output.format().alpha(), ColorFrameAlpha::StraightFloat);
            assert_eq!(output.pixels(), &[pixel; 6]);
            assert_eq!(
                session.diagnostics().processor_instances,
                2,
                "original generator and consumer"
            );
        }
        assert!(!control.has_input_scope());
        assert!(!control.resolves_processor_input());
    }
    assert_eq!(
        probe.process_count(),
        6,
        "current, full and cropped history once; empty/canceled requests do no DSP"
    );
    assert_eq!(facts.child_prepares.load(Ordering::SeqCst), 1);
    assert_eq!(session.diagnostics().cache_entries, 0);
}

#[test]
fn source_free_title_prefix_uses_original_input_plane_without_a_glyph_producer() {
    let facts = Arc::new(Facts {
        program: OnceLock::new(),
        cpu: crate::TimelineCompositeScratch::default().cpu_visual_execution_lease(),
        source: frame(99.),
        root_prepares: AtomicU64::new(0),
        child_prepares: AtomicU64::new(0),
    });
    let (generator, probe) = crate::timeline_composite::source_materialization_tests::source_node();
    let mut sequence = Sequence::new("Source-free input on a Title placement");
    sequence.settings.frame_rate = Rational::new(24, 1);
    sequence.settings.resolution = RASTER;
    sequence.settings.color.working_color_space = WorkingColorSpace::LinearRec709;
    sequence.video_tracks.clear();
    let mut clip = Clip::new_basic_title(
        "Unreachable glyphs",
        "Uninstalled font: unreachable source must not require shaping",
        TimelineTime::ONE,
        TimelineTime::new(5, 1).unwrap(),
    )
    .unwrap();
    clip.add_effect_node(generator);
    clip.add_effect_node(node(&facts, false));
    let mut track = Track::new_video("Title");
    track.add_clip(clip).unwrap();
    sequence.video_tracks.push(track);
    let program = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
    let plan = input_scene_plan(&program);
    let TimelineRenderPlanElement::SolidColor(title) = &plan.elements[0] else {
        panic!("unobservable staging retains the original Title placement");
    };
    assert!(!title.effect_graph.requires_source_image());
    let scope = program.clip_processor_input_plan(title.placement, &owner()).unwrap();
    assert!(scope.title_image_domain().is_none());
    probe.assert_untouched();
    let requests = Cell::new(0);
    let mut resolve = |selected: &PreparedTimelineClipInputPlan,
                       batch: &TimelineTemporalDemandBatch,
                       _: Option<&CpuColorFrame>,
                       space: WorkingColorSpace,
                       admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
                       control: &mut EffectProcessorControl<'_>| {
        requests.set(requests.get() + 1);
        assert!(selected.shares_source_origin(&scope));
        assert!(selected.title_image_domain().is_none());
        assert!(
            batch.source_demands().is_empty(),
            "generator cuts the raw Title"
        );
        assert_eq!(
            batch.execution_request().frame_extent(),
            owner().frame_extent()
        );
        assert_eq!(
            batch.execution_request().sampling(),
            mondrian_core::ImageSampling::UNIT_SQUARE
        );
        selected.prepare_sources(
            batch,
            space,
            &mut |_, _| panic!("source-free work must not request title pixels"),
            admit,
            control,
        )
    };
    let mut runtime = TimelineProcessorInputExecution::new(
        TimelineFrameExecutionAuthority::new(
            owner().generation(),
            owner().continuity(),
            owner().cancellation().clone(),
        ),
        &mut resolve,
    );
    let input = EffectFloatFrameView::new(
        owner().frame_extent(),
        mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        &facts.source.rgba_f32().data,
    );
    let mut session = EffectExecutionSession::default();
    let mut control = EffectProcessorControl::uncancelled();
    let output = runtime
        .with_clip_inputs(
            &scope,
            None,
            WorkingColorSpace::LinearRec709,
            &mut control,
            |control| {
                session.apply_compiled_rgba_f32(
                    input,
                    &title.effect_graph,
                    title.frame_seed,
                    control,
                )
            },
        )
        .unwrap()
        .expect("source-free upstream input needs no glyph anchor");
    assert_eq!(output.pixels(), &[[0.25, 0.5, 0.75, 1.0]; 6]);
    assert_eq!(requests.get(), 1, "one historical prefix request");
    assert_eq!(
        probe.process_count(),
        2,
        "current generator plus its historical value, no replay"
    );
    assert_eq!(facts.child_prepares.load(Ordering::SeqCst), 1);
    assert_eq!(session.diagnostics().cache_entries, 0);
    assert!(!control.has_input_scope());
    assert!(!control.resolves_processor_input());
}

#[test]
fn owned_composite_rebinds_each_clip_on_the_original_source_service_and_recovers_after_stop() {
    let (program, facts, plan, _) = fixture();
    let TimelineRenderPlanElement::Media(root) = &plan.elements[1] else {
        panic!("parent")
    };
    let TimelineRenderPlanElement::Media(child) = &plan.elements[0] else {
        panic!("child")
    };
    let parent_scope = program.clip_processor_input_plan(root.placement, &owner()).unwrap();
    let current = frame(10.); // Same raster as the child, completely different source.
    let input = EffectFloatFrameView::new(
        owner().frame_extent(),
        mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        current.rgba_f32().sampling,
        &current.rgba_f32().data,
    );
    let mut session = EffectExecutionSession::default();
    let calls = Cell::new(0);
    let cancel = Cell::new(false);
    for stopped in [false, false, true, false] {
        let token = ExecutionCancellationToken::new();
        let callback_token = token.clone();
        let mut resolve =
            |selected: &PreparedTimelineClipInputPlan,
             batch: &TimelineTemporalDemandBatch,
             reused: Option<&CpuColorFrame>,
             _: WorkingColorSpace,
             admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
             _: &mut EffectProcessorControl<'_>| {
                calls.set(calls.get() + 1);
                assert_eq!(selected.placement(), child.placement);
                assert!(
                    reused.is_none(),
                    "equal dimensions never authorize another Clip's current image"
                );
                selected.validate_source_demands(batch)?;
                assert_eq!(batch.execution_request().generation(), 89);
                if cancel.get() {
                    callback_token.cancel();
                    return Err(EffectTemporalExecutionError::Canceled);
                }
                admit(batch.effect_demands().coverage_bytes())?;
                let tiles: Vec<_> = batch
                    .source_demands()
                    .iter()
                    .map(|demand| {
                        let TimelineTemporalSource::Media { source_sample, .. } = demand.source
                        else {
                            panic!("media")
                        };
                        // Independent source-clock oracle: 20 + (-3/16) * 3/2.
                        assert_eq!(source_sample.time(), TimelineTime::new(631, 32).unwrap());
                        let roi = demand.effect_request.input_roi().region();
                        let pixels = vec![
                            [source_sample.time().to_f64() as f32, -0.5, 2., 1.];
                            (roi.width() * roi.height()) as usize
                        ];
                        let tile = EffectFrameTileF32::new(
                            demand.effect_request.time(),
                            batch.execution_request().frame_extent(),
                            batch.execution_request().sampling(),
                            roi,
                            0,
                            pixels,
                        )
                        .unwrap();
                        (demand.effect_request, tile)
                    })
                    .collect();
                Ok(PreparedTemporalFrameSet::prepare(
                    EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([91; 32]),
                    batch.effect_demands().clone(),
                    tiles,
                )
                .unwrap())
            };
        let mut runtime = TimelineProcessorInputExecution::new(
            TimelineFrameExecutionAuthority::new(
                89,
                EffectExecutionContinuity::Continuous,
                token.clone(),
            ),
            &mut resolve,
        );
        let mut check = || {
            token
                .is_canceled()
                .then_some(mondrian_effects::EffectProcessorStopReason::Canceled)
        };
        let mut control = EffectProcessorControl::new(&mut check);
        cancel.set(stopped);
        let result = runtime
            .with_clip_inputs(
                &parent_scope,
                Some(&current),
                WorkingColorSpace::LinearRec709,
                &mut control,
                |control| {
                    session.apply_compiled_rgba_f32(
                        input,
                        &root.effect_graph,
                        root.frame_seed,
                        control,
                    )
                },
            )
            .unwrap();
        assert!(!control.has_input_scope());
        assert!(!control.resolves_processor_input());
        if stopped {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap().pixels(), &[[631. / 32., -0.5, 2., 1.]; 6]);
        }
        assert_eq!(session.diagnostics().cache_entries, 0);
    }
    assert_eq!(calls.get(), 4);
    assert_eq!(facts.root_prepares.load(Ordering::SeqCst), 2);
    assert_eq!(facts.child_prepares.load(Ordering::SeqCst), 2);
    assert_eq!(current.rgba_f32().data[0][0], 10.);
}

#[test]
fn scoped_sources_reject_foreign_program_frame_type_and_stage_before_materialization() {
    let (program, _, plan, sequence) = fixture();
    let TimelineRenderPlanElement::Media(root) = &plan.elements[1] else {
        panic!("parent")
    };
    let TimelineRenderPlanElement::Media(child) = &plan.elements[0] else {
        panic!("child")
    };
    let request = EffectProcessorInputRequest {
        time: TimelineTime::new(-3, 16).unwrap(),
        frame_extent: owner().frame_extent(),
        region: EffectProcessorInputRegion::FullFrame,
        sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
        format: mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        deadline: Instant::now() + Duration::from_secs(30),
    };
    let owner = owner();
    let mut resolve = |_: Option<&PreparedTimelineClipInputPlan>,
                       _: &TimelineTemporalDemandBatch,
                       _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
                       _: &mut EffectProcessorControl<'_>|
     -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
        panic!("rejected scope must not perform source I/O")
    };
    let mut service = program
        .clip_processor_inputs_with_scopes(root.placement, &owner, None, &mut resolve)
        .unwrap();
    let mut admit = |_| panic!("rejected scope must not admit pixels");
    let mut control = EffectProcessorControl::uncancelled();
    let root_scope = Arc::new(program.clip_processor_input_plan(root.placement, &owner).unwrap());
    control.with_input_scope(root_scope, |control| {
        assert!(service
            .prepare_input(
                &child.effect_graph.stage_bindings()[0],
                request,
                &mut admit,
                control
            )
            .is_err())
    });
    control.with_input_scope(Arc::new(String::from("unknown type")), |control| {
        assert!(service
            .prepare_input(
                &root.effect_graph.stage_bindings()[0],
                request,
                &mut admit,
                control
            )
            .is_err())
    });
    let mut wrong_frame = program.clip_processor_input_plan(child.placement, &owner).unwrap();
    wrong_frame.evaluation.position = FramePosition::new(49, Rational::new(1, 24));
    control.with_input_scope(Arc::new(wrong_frame), |control| {
        assert!(service
            .prepare_input(
                &child.effect_graph.stage_bindings()[0],
                request,
                &mut admit,
                control
            )
            .is_err())
    });
    let foreign = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
    let foreign_plan = input_scene_plan(&foreign);
    let TimelineRenderPlanElement::Media(foreign_child) = &foreign_plan.elements[0] else {
        panic!("child")
    };
    let foreign_scope = foreign.clip_processor_input_plan(foreign_child.placement, &owner).unwrap();
    control.with_input_scope(Arc::new(foreign_scope), |control| {
        assert!(service
            .prepare_input(
                &child.effect_graph.stage_bindings()[0],
                request,
                &mut admit,
                control
            )
            .is_err())
    });
    assert!(!control.has_input_scope());
}

#[test]
fn recursive_source_free_input_requires_original_owner_attestation_before_prefix_dsp() {
    struct Sources<'a> {
        expected: &'a PreparedTimelineClipInputPlan,
        allow: bool,
        attestations: &'a Cell<usize>,
    }
    impl crate::TimelineProcessorSources for Sources<'_> {
        fn validate_clip_scope(
            &mut self,
            scope: &PreparedTimelineClipInputPlan,
            space: WorkingColorSpace,
        ) -> Result<(), EffectTemporalExecutionError> {
            self.attestations.set(self.attestations.get() + 1);
            if self.allow
                && scope.shares_source_origin(self.expected)
                && space == WorkingColorSpace::LinearRec709
            {
                Ok(())
            } else {
                Err(EffectExecutionError::InputUnavailable {
                    reason: "original test owner refuses this frozen scope".into(),
                }
                .into())
            }
        }
        fn resolve_clip(
            &mut self,
            _: &PreparedTimelineClipInputPlan,
            _: &TimelineTemporalDemandBatch,
            _: Option<&CpuColorFrame>,
            _: WorkingColorSpace,
            _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
            _: &mut EffectProcessorControl<'_>,
        ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
            panic!("source-free prefix must not request raw images");
        }
        fn prepare_transition_input(
            &mut self,
            _: &mondrian_effects::EffectProcessorNamedInputBinding,
            _: u16,
            _: EffectProcessorInputRequest,
            _: &crate::TimelineFrameExecutionAuthority,
            _: WorkingColorSpace,
            _: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
            _: &mut EffectProcessorControl<'_>,
        ) -> Result<mondrian_effects::PreparedEffectProcessorInput, EffectTemporalExecutionError>
        {
            panic!("Clip request must not become a Transition");
        }
    }
    let facts = Arc::new(Facts {
        program: OnceLock::new(),
        cpu: crate::TimelineCompositeScratch::default().cpu_visual_execution_lease(),
        source: frame(99.),
        root_prepares: AtomicU64::new(0),
        child_prepares: AtomicU64::new(0),
    });
    let pixel = [0.25, -0.5, 1.75, 1.5];
    let (generator, probe) =
        crate::timeline_composite::source_materialization_tests::source_node_with_pixel_when(
            pixel,
            |_| true,
        );
    let mut sequence = Sequence::new("Attested source-free child");
    sequence.settings.frame_rate = Rational::new(24, 1);
    sequence.settings.resolution = RASTER;
    sequence.settings.color.working_color_space = WorkingColorSpace::LinearRec709;
    sequence.video_tracks.clear();
    let mut clip = Clip::new_basic_title(
        "Unreachable glyphs",
        "Unavailable font: raw source is cut",
        TimelineTime::ONE,
        TimelineTime::new(5, 1).unwrap(),
    )
    .unwrap();
    clip.add_effect_node(generator);
    clip.add_effect_node(node_with_alpha(
        &facts,
        false,
        EffectAlphaContract::NATIVE_FLOAT,
    ));
    let mut track = Track::new_video("Child");
    track.add_clip(clip).unwrap();
    sequence.video_tracks.push(track);
    let root = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
    let child = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
    let plan = input_scene_plan(&child);
    let TimelineRenderPlanElement::SolidColor(element) = &plan.elements[0] else {
        panic!("source-free child retains only unobservable staging");
    };
    let request = owner();
    let root_scope = root.clip_processor_input_plan(element.placement, &request).unwrap();
    let child_scope =
        Arc::new(child.clip_processor_input_plan(element.placement, &request).unwrap());
    let input = EffectFloatFrameView::new(
        request.frame_extent(),
        mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        &facts.source.rgba_f32().data,
    );
    let mut session = EffectExecutionSession::default();
    for allow in [false, true] {
        let attestations = Cell::new(0);
        let before = probe.process_count();
        let mut sources = Sources {
            expected: &child_scope,
            allow,
            attestations: &attestations,
        };
        let mut runtime = TimelineProcessorInputExecution::with_sources(
            TimelineFrameExecutionAuthority::new(
                request.generation(),
                request.continuity(),
                request.cancellation().clone(),
            ),
            &mut sources,
        );
        let mut control = EffectProcessorControl::uncancelled();
        let output = runtime
            .with_clip_inputs(
                &root_scope,
                None,
                WorkingColorSpace::LinearRec709,
                &mut control,
                |control| {
                    control.with_input_scope(child_scope.clone(), |control| {
                        session.apply_compiled_rgba_f32(
                            input,
                            &element.effect_graph,
                            element.frame_seed,
                            control,
                        )
                    })
                },
            )
            .unwrap();
        assert!(
            attestations.get() > 0,
            "source-free work still needs the original owner"
        );
        if allow {
            assert_eq!(output.unwrap().pixels(), &[pixel; 6]);
            assert!(probe.process_count() > before + 1);
        } else {
            assert!(output.is_err());
            assert_eq!(
                probe.process_count(),
                before + 1,
                "refusal precedes historical prefix DSP"
            );
        }
        assert!(!control.has_input_scope());
        assert!(!control.resolves_processor_input());
    }
}
