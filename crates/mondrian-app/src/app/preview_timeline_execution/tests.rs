use mondrian_core::types::Rational;
use mondrian_core::{
    ensure_mondrian_default_ocio_loaded, BasicTitleContentKind, Color, TimelineTime,
};
use mondrian_timeline::clip::Clip;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

use super::*;
use crate::app::preview_cpu_execution::composite_resolved_preview_working;

#[path = "processor_sources_tests.rs"]
mod processor_sources;

fn pending_media_frame() -> PreviewTimelineMediaFrame {
    PreviewTimelineMediaFrame::Pending { wait: PreviewTimelineMediaWait::Producer }
}

fn tt(frame: i64, time_base: Rational) -> mondrian_core::TimelineTime {
    mondrian_core::TimelineTime::new(
        frame.checked_mul(time_base.num).expect("test time fits"),
        time_base.den,
    )
    .expect("valid test time")
}

fn solid_sequence(name: &str, color: Color) -> Sequence {
    let mut sequence = Sequence::new(name);
    let time_base = sequence.time_base();
    sequence.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(AssetId::new(), color, tt(0, time_base), tt(24, time_base))
                .expect("valid solid clip"),
        )
        .expect("insert solid clip");
    sequence
}

fn color_context(sequence: &Sequence) -> ProgramColorContext {
    sequence
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .expect("valid test context")
}

#[test]
fn preview_prepares_nested_programs_under_the_requested_project_color_engine() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let child = solid_sequence("Nested color", Color::from_rgba8(20, 40, 80, 255));
    let mut root = Sequence::new("Preview color owner");
    let time_base = root.time_base();
    root.video_tracks[0]
        .add_clip(
            Clip::new_nested_sequence(child.id, tt(0, time_base), tt(10, time_base), None).unwrap(),
        )
        .unwrap();
    let sequences = [child];
    let programs = RefCell::new(PreparedVisualProgramCache::for_auxiliary_preview());
    let scratch = RefCell::new(TimelineCompositeScratch::default());
    let cancellation = ExecutionCancellationToken::new();
    let graph = PreviewTimelineGraph {
        programs: &programs,
        scratch: &scratch,
        dependency_observer: None,
        generation: 7,
        cancellation: &cancellation,
        author_snapshot: Some(PreparedVisualAuthorSnapshotIdentity::new(3)),
        heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
    };
    let prepare = |package| {
        let engine = mondrian_core::ColorEngine::MondrianStandard { package };
        let environment = mondrian_core::ProjectColorEnvironment::new(engine.clone());
        let context = root.settings.root_program_color_context(&environment).unwrap();
        let request = PreviewTimelineFrameRequest::new(
            &root,
            &sequences,
            0,
            Resolution { width: 4, height: 2 },
            PreviewResolutionScale::Full,
            context,
        );
        let prepared = prepare_preview_timeline_sources(graph, &request, None, &mut None).unwrap();
        assert_eq!(prepared.closure.len(), 2);
        for node in prepared.closure.nodes() {
            assert_eq!(node.program().color_engine(), &engine);
        }
        Arc::clone(prepared.closure.node(prepared.closure.root()).unwrap().program())
    };
    let legacy = prepare(mondrian_core::MondrianStandardPackageIdentity::V2);
    let current = prepare(mondrian_core::MondrianStandardPackageIdentity::V3);
    assert_ne!(legacy.color_engine(), current.color_engine());
    assert!(!Arc::ptr_eq(&legacy, &current));
    assert_eq!(programs.borrow().diagnostics().scope_rotations, 2);
}

#[test]
fn preview_clean_plate_materializes_each_reference_as_a_source_local_root() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    use mondrian_effects::{EffectNode, EffectNodeExt, EffectProcessorControl, EffectType};
    use mondrian_renderer::clean_plate::{
        CleanPlateCaptureGrant, CleanPlateGrid, CleanPlateReductionBackend,
        CleanPlateReductionRequest,
    };

    let mut sequence = Sequence::new("Independent Preview references");
    let size = Resolution { width: 4, height: 2 };
    sequence.settings.resolution = size;
    let grid = sequence.time_base();
    let start = tt(1, Rational::new(grid.num, grid.den * 4));
    let mut clip = Clip::new_solid_color(
        AssetId::new(),
        Color::from_rgba8(255, 0, 0, 255),
        start,
        tt(3, grid),
    )
    .unwrap();
    clip.add_effect_node(EffectNode::with_defaults(EffectType::Invert));
    let mut clean_plate = EffectNode::with_defaults(EffectType::CleanPlate);
    for (parameter, value) in [("alignment", "frozen"), ("sampling", "average")] {
        clean_plate
            .set_static_value_by_parameter(
                &EffectType::CleanPlate.parameter_id(parameter).unwrap(),
                mondrian_core::PropertyValue::Enum(value.into()),
            )
            .unwrap();
    }
    clip.add_effect_node(clean_plate);
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let programs = RefCell::new(PreparedVisualProgramCache::default());
    let scratch = RefCell::new(TimelineCompositeScratch::default());
    let cancellation = ExecutionCancellationToken::new();
    let graph = PreviewTimelineGraph {
        programs: &programs,
        scratch: &scratch,
        dependency_observer: None,
        generation: 7,
        cancellation: &cancellation,
        author_snapshot: None,
        heterogeneous_graph_budget: EffectGraphExecutionBudget::new(4096, 4096, 4096, 16, 32),
    };
    let request = PreviewTimelineFrameRequest::new(
        &sequence,
        &[],
        1,
        size,
        PreviewResolutionScale::Full,
        color_context(&sequence),
    );
    let prepared = prepare_preview_timeline_sources(graph, &request, None, &mut None).unwrap();
    assert_eq!(prepared.closure.len(), 1);
    let parent = prepared.closure.node(prepared.closure.root()).unwrap();
    let [(_, PreparedAuxiliaryVisualSource::CleanPlate(demand))] =
        parent.auxiliary_visual_sources()
    else {
        panic!("Preview preparation must freeze the actual Clean Plate slot");
    };
    assert_eq!(demand.placement().clip_id, clip_id);
    let mut planned = demand.reference_input_candidates(parent.program(), 0).unwrap();
    let extent = EffectFrameExtent::new(size.width, size.height);
    let mut times = Vec::new();
    let output = demand
        .reduce::<std::fs::File>(
            parent.program(),
            CleanPlateReductionRequest {
                grid: CleanPlateGrid {
                    extent,
                    sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                    working_color_space: request.color_context.working_color_space(),
                },
                source_identity: EffectTemporalSourceIdentity::from_complete_semantic_fingerprint(
                    [1; 32],
                ),
                tracking_settings: Default::default(),
                maximum_tracking_samples: 0,
                track: None,
                grant: CleanPlateCaptureGrant {
                    active_bytes: 4096,
                    backing_bytes: 0,
                    band_input_bytes: 128,
                    band_pixels: 4,
                },
                backend: CleanPlateReductionBackend::Cpu,
            },
            |_| panic!("average does not open backing storage"),
            |input, control| {
                let planned = planned
                    .next()
                    .expect("missing admitted reference")
                    .map_err(|error| error.to_string())?;
                assert_eq!(planned.sample().placement(), input.sample().placement());
                assert_eq!(planned.origin(), input.origin());
                let mut grain = None;
                let mut prepared =
                    prepare_preview_timeline_sources(graph, &request, Some(input), &mut grain)
                        .map_err(|e| format!("{e:?}"))?;
                let demands = auxiliary_projection::prepare_sources(
                    &mut prepared,
                    graph,
                    &request,
                    &mut None,
                    &mut grain,
                )
                .map_err(|e| format!("{e:?}"))?;
                let PreviewPreparationState::Sources(sources) = &mut prepared.state else {
                    unreachable!()
                };
                let mut media = |_| panic!("solid reference has no media decode");
                let mut title = |_| panic!("solid reference has no title raster");
                admit_prepared_preview_source_pixels(sources, &demands, &mut media, &mut title)
                    .map_err(|e| format!("{e:?}"))?;
                let closure = &prepared.closure;
                let bytes = closure
                    .conservative_cpu_materialization_active_bytes()
                    .map_err(|e| e.to_string())?;
                scratch
                    .borrow()
                    .admit_cpu_active_working_set(bytes, TimelineCpuCompositePrecision::Float32)
                    .map_err(|e| e.to_string())?;
                let root = closure.node(closure.root()).unwrap();
                assert_eq!(
                    root.clip_effect_input().unwrap().sample().placement(),
                    input.sample().placement()
                );
                times.push(root.frame());
                let mut adapter = PreviewTimelineExecutionAdapter {
                    closure,
                    sources,
                    media_frame: &mut media,
                    title_frame: &mut title,
                    scratch: &scratch,
                    facts: Vec::new(),
                    control,
                    processor_client: None,
                    blocked: &mut None,
                    temporal_gpu_input_lease: None,
                    plates: None,
                    range: None,
                    reference_titles: &RefCell::new(
                        mondrian_renderer::BasicTitleRasterizer::with_cache_budget(1, 0),
                    ),
                };
                let output = execute_prepared_visual_closure(closure, &mut adapter)
                    .map_err(|e| format!("{e:?}"))?;
                let PreparedPreviewVisualOutput::Nested(frame) = output else {
                    return Err("Preview reference reached Sequence presentation".into());
                };
                Ok(frame.working_frame().map_err(|e| e.to_string())?.frame)
            },
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    assert!(planned.next().is_none());
    assert_eq!(times, [0, 1, 2]);
    assert_eq!(output.rgba_f32().data, vec![[0.0, 1.0, 1.0, 1.0]; 8]);
}

#[test]
fn preview_clean_plate_consumer_receives_the_frozen_window_in_normal_evaluation() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let (_, resolution, plan) = clean_plate_preview_plan();
    let result = composite_resolved_preview_working(
        resolution.width,
        resolution.height,
        &plan.elements,
        &plan.color_context,
        plan.sampling,
        &mut TimelineCompositeScratch::default(),
        &mut mondrian_effects::EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    assert_eq!(
        result.frame.rgba_f32().data.len(),
        (resolution.width * resolution.height) as usize
    );
    assert!(result
        .frame
        .rgba_f32()
        .data
        .iter()
        .all(|pixel| pixel[1] > 0.9 && pixel[0] < 0.001));
}

#[test]
fn preview_clean_plate_routes_the_frozen_plate_to_one_spatial_media_chain() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    use mondrian_effects::{EffectGpuSpatialPass, EffectGpuStage};
    use mondrian_renderer::{ViewerGpuExecutionLayer, ViewerGpuSourceLayer};

    ensure_mondrian_default_ocio_loaded().unwrap();
    let (_, raster, plan) = clean_plate_preview_plan();
    let layers = ordinary_preview_gpu_layers(&plan, raster, "Clean Plate");
    let [ViewerGpuExecutionLayer::Source(source)] = layers.as_slice() else {
        panic!("expected one nested media source");
    };
    let ViewerGpuSourceLayer::Media { effect_plan, spatial_plan: Some(chain), .. } =
        source.as_ref()
    else {
        panic!("the nested source must keep its spatial chain");
    };
    assert!(effect_plan.is_identity());
    let [plate] = chain.auxiliary.as_slice() else {
        panic!("expected exactly one frozen reference");
    };
    assert!(matches!(
        chain.pipeline.stages(),
        [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::SetChannels {
                external_slot: Some(slot),
                require_same_extent: true,
                ..
            },
            ..
        }] if *slot == plate.slot
    ));
}

#[test]
#[ignore = "real GPU Clean Plate Viewer parity; run independently"]
fn preview_clean_plate_matches_gpu_through_production_viewer() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    ensure_mondrian_default_ocio_loaded().unwrap();
    let (sequence, resolution, plan) = clean_plate_preview_plan();
    assert_preview_plan_matches_gpu(plan, sequence, resolution, 1, "Clean Plate");
}

fn clean_plate_preview_plan() -> (SequenceId, Resolution, ResolvedPreviewPlan) {
    preview_plate_plan(false, 0.5)
}

fn tracked_foreground(
    grid: mondrian_core::Rational,
    bounds: [(f32, f32); 3],
) -> mondrian_core::mask_data::MaskComponent {
    use mondrian_core::mask_data::{
        MaskComponent, MaskEvaluation, MaskParticipation, MaskShape, MaskTrackingDirection,
        MaskTrackingModel, MaskTrackingRecipe,
    };
    use mondrian_core::{FramePosition, TimelineTime};
    let shape =
        |(x, width)| MaskShape::Rectangle { x, y: 0., width, height: 1., corner_radius: 0. };
    let mut mask = MaskComponent::new(
        "Tracked".into(),
        MaskEvaluation { shape: shape(bounds[0]), ..Default::default() },
    );
    mask.participation = MaskParticipation::EffectOnly;
    let times =
        [0, 1, 2].map(|i| TimelineTime::from_frame_position(FramePosition::new(i, grid)).unwrap());
    let recipe = MaskTrackingRecipe {
        id: mondrian_core::TrackingId::new(),
        model: MaskTrackingModel::ObjectTranslation,
        direction: MaskTrackingDirection::Forward,
        anchor_time: times[0],
        range_start: times[0],
        range_end: times[2],
        settings: Default::default(),
        source_fingerprint: mondrian_core::MediaFileFingerprint {
            len: Some(1024),
            modified_secs: Some(7),
            modified_nanos: Some(11),
            object_identity: Some(mondrian_core::MediaFileObjectIdentity::Windows {
                volume_serial_number: 13,
                file_id: [17; 16],
            }),
            change_stamp: Some(mondrian_core::MediaFileChangeStamp::WindowsFileTime(19)),
        },
        video_stream_index: 0,
        mean_inlier_ratio: 0.9,
        minimum_observed_inlier_ratio: 0.8,
    };
    mask.apply_tracking_result(recipe, times.into_iter().zip(bounds.map(shape)).collect())
        .unwrap();
    mask
}

#[test]
fn preview_clean_plate_rejects_tracked_foreground_inside_nested_sequence() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    // The rightmost quarter reveals green on both historical references.
    // Full runtime quality still honors the child's own preview scale.
    // A 4-wide child has three red texels and one green texel. In the
    // 8-wide parent, x=5 and 6 land at source indices 2.25 and 2.75.
    for (scale, child_size, green_weights) in [
        (1., (8, 6), [0., 0., 0., 0., 0., 0., 1., 1.]),
        (0.5, (4, 3), [0., 0., 0., 0., 0., 0.25, 0.75, 1.]),
    ] {
        let (_, resolution, plan) = preview_plate_plan(true, scale);
        let [layer] = plan.elements.as_slice() else {
            panic!("expected exactly one nested layer");
        };
        let ResolvedPreviewElement::Media { frame, .. } = layer.without_auxiliary() else {
            panic!("expected exactly one nested media layer");
        };
        assert_eq!((frame.width(), frame.height()), child_size);
        let result = composite_resolved_preview_working(
            resolution.width,
            resolution.height,
            &plan.elements,
            &plan.color_context,
            plan.sampling,
            &mut TimelineCompositeScratch::default(),
            &mut mondrian_effects::EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        let raster = result.frame.rgba_f32();
        assert_eq!((raster.width, raster.height), (8, 6));
        assert_eq!(raster.data.len(), 48);
        let expected: [[f32; 4]; 8] = green_weights.map(|g| [1. - g, g, 0., 1.]);
        for (y, row) in raster.data.chunks_exact(8).enumerate() {
            assert_eq!(row, &expected, "child preview scale {scale}, row {y}");
        }
    }
}

fn preview_plate_plan(
    tracked: bool,
    child_scale: f32,
) -> (SequenceId, Resolution, ResolvedPreviewPlan) {
    use mondrian_effects::{EffectNode, EffectNodeExt, EffectType};

    let mut child = Sequence::new("Preview Clean Plate source");
    let resolution = Resolution { width: 8, height: 6 };
    child.settings.resolution = resolution;
    child.settings.preview.resolution_scale = child_scale;
    let grid = child.time_base();
    for (start, duration, color) in [
        (0, 2, Color::from_rgba8(0, 255, 0, 255)),
        (2, 1, Color::from_rgba8(255, 0, 0, 255)),
    ] {
        child.video_tracks[0]
            .add_clip(
                Clip::new_solid_color(AssetId::new(), color, tt(start, grid), tt(duration, grid))
                    .unwrap(),
            )
            .unwrap();
    }
    let mut parent = Sequence::new("Preview Clean Plate consumer");
    parent.settings.resolution = resolution;
    let mut nested = Clip::new_nested_sequence(child.id, tt(0, grid), tt(3, grid), None).unwrap();
    let kind = if tracked {
        EffectType::ObjectRemoval
    } else {
        EffectType::CleanPlate
    };
    let mut plate = EffectNode::with_defaults(kind.clone());
    if tracked {
        nested.add_mask_component(tracked_foreground(
            grid,
            [(0., 0.75), (0., 0.75), (0.25, 0.75)],
        ));
        plate
            .set_static_value_by_parameter(
                &kind.parameter_id("blend_soften").unwrap(),
                mondrian_core::PropertyValue::Float(0.),
            )
            .unwrap();
        plate
            .set_static_value_by_parameter(
                &kind.parameter_id("sampling").unwrap(),
                mondrian_core::PropertyValue::Enum("average".into()),
            )
            .unwrap();
    }
    plate
        .set_static_value_by_parameter(
            &kind.parameter_id("alignment").unwrap(),
            mondrian_core::PropertyValue::Enum("frozen".into()),
        )
        .unwrap();
    nested.add_effect_node(plate);
    parent.video_tracks[0].add_clip(nested).unwrap();
    let output = resolve_preview_timeline(
        &parent,
        &[child],
        2,
        resolution,
        PreviewResolutionScale::Full,
        color_context(&parent),
        &mut |_| panic!("solid references must not decode media"),
        &mut |_| panic!("solid references must not rasterize a title"),
    );
    let ready = match output {
        PreviewTimelineResolution::Ready(ready) => ready,
        PreviewTimelineResolution::Unavailable { reason } => panic!("{:?}", reason),
        _ => panic!("expected the original Viewer request to resolve"),
    };
    (parent.id, resolution, ready.plan)
}

#[test]
fn preview_clean_plate_dispatches_frozen_media_one_reference_at_a_time() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    use crate::app::preview_access_mode::MediaPreviewKey;
    use mondrian_effects::{EffectNode, EffectNodeExt, EffectProcessorControl, EffectType};

    let mut sequence = Sequence::new("Preview Clean Plate media");
    let size = Resolution { width: 8, height: 6 };
    sequence.settings.resolution = size;
    let grid = sequence.time_base();
    let asset = AssetId::new();
    let mut clip = Clip::new(asset, tt(0, grid), tt(3, grid)).unwrap();
    let mut plate = EffectNode::with_defaults(EffectType::CleanPlate);
    plate
        .set_static_value_by_parameter(
            &EffectType::CleanPlate.parameter_id("alignment").unwrap(),
            mondrian_core::PropertyValue::Enum("frozen".into()),
        )
        .unwrap();
    clip.add_effect_node(plate);
    sequence.video_tracks[0].add_clip(clip).unwrap();

    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), b"exact producer test fixture").unwrap();
    let path = file.path().canonicalize().unwrap();
    let revision = mondrian_media::MediaFileFingerprint::capture(&path);
    let make_key = |request: &PreviewTimelineMediaRequest| {
        assert_eq!(request.asset_id, asset);
        let mut key = MediaPreviewKey::test_cpu(
            path.clone(),
            revision,
            request.source_sample.time(),
            size,
            mondrian_media::PreviewSourceColorContract::automatic(
                ColorSpace::Rec709,
                mondrian_media::DecodedVideoRange::Full,
            ),
        );
        key.asset_id = asset;
        key
    };
    let color = color_context(&sequence);
    let frame_for = |key: &MediaPreviewKey| {
        let time = key.source_sample().time();
        let pixel = if time < tt(2, grid) {
            [0.0, 1.0, 0.0, 1.0]
        } else {
            [1.0, 0.0, 0.0, 1.0]
        };
        let mut identity = PreviewSemanticIdentityBuilder::new(b"preview-test.clean-plate-media");
        time.hash(&mut identity);
        MediaPreviewFrame::from_working(
            CpuColorFrame::working(WorkingRgbaF32Frame {
                width: size.width,
                height: size.height,
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                color_space: color.working_color_space(),
                data: vec![pixel; (size.width * size.height) as usize],
            }),
            size,
            identity.finish_identity(),
            FramePresentationQuality::Ready,
            PreviewDecodeExecutionSummary::default(),
        )
        .with_source_key(key.clone())
    };
    let mut original_reads = 0;
    let mut media = |request: PreviewTimelineMediaRequest| {
        original_reads += 1;
        PreviewTimelineMediaFrame::Ready(frame_for(&make_key(&request)))
    };
    let mut freeze = |request: &PreviewTimelineMediaRequest,
                      validated: Option<&MediaPreviewKey>| {
        assert!(validated.is_none());
        assert!(request.cpu_working_required);
        Ok(make_key(request))
    };
    use crate::app::preview_access_mode::{MediaPreviewRequestIntent, PreviewMediaWorkPolicy};
    use crate::app::preview_processor_feedback::PreviewProcessorFeedbackScope;
    use crate::app::preview_processor_sources::{
        PreviewProcessorSourceClient, PreviewProcessorSourceRequest,
    };
    let epoch = mondrian_playback::PlaybackEngine::default().snapshot().epoch;
    let demand = mondrian_playback::MediaWorkDemandId::for_preview_generation(epoch, 0, 0);
    let policy = PreviewMediaWorkPolicy {
        intent: MediaPreviewRequestIntent::Current(demand),
        access_mode: mondrian_media::PreviewDecodeAccessMode::RandomAccessStillFrame,
        deadline: None,
        demand_identity: None,
        direction: mondrian_media::PreviewPlaybackDirection::Forward,
    };
    let waves = RefCell::new(Vec::new());
    let mut dispatch = |work: Arc<PreparedPreviewTimelineWork>| {
        let sources = work.processor_sources(policy, |request| Ok(make_key(&request))).unwrap();
        let scope = PreviewProcessorFeedbackScope { key: None, generation: 0, epoch };
        let mut publish = |mut request: Box<PreviewProcessorSourceRequest>| {
            let mut count = 0;
            assert!(request.poll(
                |key, policy| {
                    assert_eq!(
                        policy.intent,
                        MediaPreviewRequestIntent::CurrentReference(demand)
                    );
                    count += 1;
                    waves.borrow_mut().push(key.source_sample().time());
                    PreviewTimelineMediaFrame::Ready(frame_for(key))
                },
                |_| panic!("no title"),
                |_| panic!("no title metadata"),
            ));
            assert_eq!(count, 1, "detached roots request a single source wave");
            Ok(())
        };
        let mut client = PreviewProcessorSourceClient::new(scope, &sources, &mut publish);
        PreviewTimelineWorkPoll::Finished(work.execute(
            &RefCell::new(TimelineCompositeScratch::default()),
            &mut EffectProcessorControl::uncancelled(),
            Some(&mut client),
            &mut None,
        ))
    };
    let result = resolve_preview_timeline_with_graph(
        PreviewTimelineFrameRequest::new(
            &sequence,
            &[],
            2,
            size,
            PreviewResolutionScale::Full,
            color.clone(),
        ),
        PreviewTimelineSourceAdapters::new(&mut media, &mut |_| panic!("no title"))
            .with_frozen_media(&mut freeze)
            .with_execution(&mut dispatch),
        PreviewTimelineGraph {
            programs: &RefCell::new(PreparedVisualProgramCache::default()),
            scratch: &RefCell::new(TimelineCompositeScratch::default()),
            dependency_observer: None,
            generation: 0,
            cancellation: &ExecutionCancellationToken::new(),
            author_snapshot: None,
            heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
        },
        None,
    );
    let ready = match result {
        PreviewTimelineResolution::Ready(ready) => ready,
        PreviewTimelineResolution::Unavailable { reason } => panic!("{:?}", reason),
        _ => panic!("expected a finished Viewer source request"),
    };
    assert_eq!(original_reads, 1);
    assert_eq!(
        waves.into_inner(),
        [tt(2, grid), tt(0, grid), tt(1, grid), tt(2, grid)]
    );
    let composed =
        crate::app::preview_cpu_execution::composite_resolved_preview_working_with_inputs(
            size.width,
            size.height,
            &ready.plan.elements,
            &ready.plan.color_context,
            ready.plan.sampling,
            &mut TimelineCompositeScratch::default(),
            &mut EffectProcessorControl::uncancelled(),
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        composed.frame.rgba_f32().data,
        vec![[0.0, 1.0, 0.0, 1.0]; (size.width * size.height) as usize]
    );
}

#[test]
fn preview_clean_plate_streams_more_title_references_than_the_title_cache_can_hold() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    use mondrian_core::PropertyValue;
    use mondrian_effects::{EffectNode, EffectNodeExt, EffectProcessorControl, EffectType};

    const REFERENCES: i64 = 65;
    let size = Resolution { width: 128, height: 72 };
    let mut child = Sequence::new("Historical titles");
    child.settings.resolution = size;
    let grid = child.time_base();
    for frame in 0..REFERENCES {
        let title = Clip::new_basic_title(
            format!("Plate {frame}"),
            mondrian_core::default_basic_title_font_family(),
            tt(frame, grid),
            tt(1, grid),
        )
        .unwrap();
        child.video_tracks[0].add_clip(title).unwrap();
    }
    child.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                Color::from_rgba8(255, 0, 0, 255),
                tt(REFERENCES, grid),
                tt(1, grid),
            )
            .unwrap(),
        )
        .unwrap();
    let mut parent = Sequence::new("Title reference consumer");
    parent.settings.resolution = size;
    let mut nested =
        Clip::new_nested_sequence(child.id, TimelineTime::ZERO, tt(REFERENCES + 1, grid), None)
            .unwrap();
    let mut plate = EffectNode::with_defaults(EffectType::CleanPlate);
    for (parameter, value) in [
        ("alignment", PropertyValue::Enum("frozen".into())),
        ("sampling", PropertyValue::Enum("average".into())),
        ("reference_count", PropertyValue::Int(REFERENCES)),
    ] {
        plate
            .set_static_value_by_parameter(
                &EffectType::CleanPlate.parameter_id(parameter).unwrap(),
                value,
            )
            .unwrap();
    }
    nested.add_effect_node(plate);
    parent.video_tracks[0].add_clip(nested).unwrap();

    let mut dispatch = |work: Arc<PreparedPreviewTimelineWork>| {
        PreviewTimelineWorkPoll::Finished(work.execute(
            &RefCell::new(TimelineCompositeScratch::default()),
            &mut EffectProcessorControl::uncancelled(),
            None,
            &mut None,
        ))
    };
    let result = resolve_preview_timeline_with_graph(
        PreviewTimelineFrameRequest::new(
            &parent,
            &[child],
            REFERENCES,
            size,
            PreviewResolutionScale::Full,
            color_context(&parent),
        ),
        PreviewTimelineSourceAdapters::new(
            &mut |_| panic!("generated references have no media frame"),
            &mut |_| panic!("historical title pixels must be prepared on the execution path"),
        )
        .with_frozen_media(&mut |_, _| panic!("generated references have no media key"))
        .with_execution(&mut dispatch),
        PreviewTimelineGraph {
            programs: &RefCell::new(PreparedVisualProgramCache::default()),
            scratch: &RefCell::new(TimelineCompositeScratch::default()),
            dependency_observer: None,
            generation: 0,
            cancellation: &ExecutionCancellationToken::new(),
            author_snapshot: None,
            heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
        },
        None,
    );
    let ready = match result {
        PreviewTimelineResolution::Ready(ready) => ready,
        PreviewTimelineResolution::Unavailable { reason } => panic!("{reason:?}"),
        _ => panic!("the historical title window must finish without waiting for the title cache"),
    };
    assert!(!ready.plan.cache_reusable);
    let rendered = composite_resolved_preview_working(
        size.width,
        size.height,
        &ready.plan.elements,
        &ready.plan.color_context,
        ready.plan.sampling,
        &mut TimelineCompositeScratch::default(),
        &mut EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    let pixels = &rendered.frame.rgba_f32().data;
    assert!(pixels.iter().any(|pixel| pixel[3] > 0.5 && pixel[1] > 0.5));
    assert!(pixels.iter().any(|pixel| pixel[3] == 0.0));
}

pub(super) fn temporal_blend_effect(offset: TimelineTime) -> mondrian_effects::EffectNode {
    temporal_sample_effect(TimelineTime::ZERO.checked_sub(offset).expect("past offset"))
}

fn temporal_sample_effect(sample_offset: TimelineTime) -> mondrian_effects::EffectNode {
    use mondrian_effects::{
        register_effect_definition, EffectColorDomainContract, EffectDefinition, EffectDeterminism,
        EffectExecutionContract, EffectExecutionModes, EffectGraphTopology, EffectRenderOp,
        EffectResourceLifetime, EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent,
        EffectTemporalSpan, EffectType,
    };

    static NEXT_TEMPORAL_EFFECT: AtomicU64 = AtomicU64::new(1);
    let serial = NEXT_TEMPORAL_EFFECT.fetch_add(1, Ordering::Relaxed);
    let effect_type = EffectType::External(format!("test.preview.temporal-blend.{serial}"));
    let temporal_input = if sample_offset.is_negative() {
        EffectTemporalInputExtent {
            past: EffectTemporalSpan::Finite(
                TimelineTime::ZERO.checked_sub(sample_offset).expect("past duration"),
            ),
            future: EffectTemporalSpan::None,
        }
    } else {
        EffectTemporalInputExtent {
            past: EffectTemporalSpan::None,
            future: if sample_offset.is_zero() {
                EffectTemporalSpan::None
            } else {
                EffectTemporalSpan::Finite(sample_offset)
            },
        }
    };
    register_effect_definition(
        EffectDefinition::new(
            effect_type.key(),
            "Preview temporal blend test",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input,
            roi_propagation: EffectRoiPropagation::PixelLocal,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        })
        .with_graph_builder(Arc::new(move |_, _, graph| {
            graph.append_unary(EffectRenderOp::TemporalFrameBlend { sample_offset, mix: 0.25 });
            Ok(())
        })),
    )
    .expect("register Preview temporal test definition");
    mondrian_effects::EffectNode::new(effect_type)
}

fn preview_gpu_only_point_effect(label: &str) -> mondrian_effects::EffectNode {
    use mondrian_core::WorkingColorSpace;
    use mondrian_effects::{
        register_effect_definition, EffectColorDomainContract, EffectDefinition, EffectDeterminism,
        EffectExecutionContract, EffectExecutionModes, EffectGraphTopology, EffectNode,
        EffectRenderOp, EffectResourceLifetime, EffectRoiPropagation, EffectStateModel,
        EffectTemporalInputExtent, EffectType,
    };

    let effect_type =
        EffectType::External(format!("test.preview.gpu-only.{label}.{}", AssetId::new()));
    register_effect_definition(
        EffectDefinition::new(
            effect_type.key(),
            "Preview GPU-only point Effect",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::GPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: EffectRoiPropagation::PixelLocal,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        })
        .with_graph_builder(Arc::new(|_, _, graph| {
            graph.append_unary(EffectRenderOp::ColorAdjust {
                exposure: 0.25,
                contrast: 1.0,
                saturation: 1.0,
                working_color_space: WorkingColorSpace::LinearRec709,
            });
            Ok(())
        })),
    )
    .expect("register Preview GPU-only point Effect");
    EffectNode::new(effect_type)
}

fn temporal_media_sequence() -> (Sequence, AssetId, mondrian_core::ClipId) {
    let mut sequence = Sequence::new("Preview temporal media");
    sequence.settings.frame_rate = Rational::new(30, 1);
    sequence.settings.resolution = Resolution { width: 2, height: 1 };
    let time_base = sequence.time_base();
    let asset_id = AssetId::new();
    let mut clip =
        Clip::new(asset_id, TimelineTime::ZERO, tt(60, time_base)).expect("temporal media Clip");
    clip.add_effect_node(temporal_blend_effect(
        TimelineTime::new(1, 30).expect("one-frame history"),
    ));
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).expect("insert temporal media Clip");
    (sequence, asset_id, clip_id)
}

fn ready_temporal_media_frame(
    request: &PreviewTimelineMediaRequest,
    red: f32,
    identity_salt: u64,
) -> PreviewTimelineMediaFrame {
    let mut identity =
        PreviewSemanticIdentityBuilder::new(b"mondrian.preview.test-temporal-media.v1");
    std::hash::Hash::hash(&request.asset_id, &mut identity);
    std::hash::Hash::hash(&request.source_sample, &mut identity);
    std::hash::Hasher::write_u64(&mut identity, identity_salt);
    PreviewTimelineMediaFrame::Ready(MediaPreviewFrame::from_working(
        CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            width: request.target_resolution.width,
            height: request.target_resolution.height,
            data: vec![
                [red, 0.0, 0.0, 1.0];
                request.target_resolution.width as usize
                    * request.target_resolution.height as usize
            ],
            color_space: request.input_color.working_color_space,
        }),
        request.target_resolution,
        identity.finish_identity(),
        FramePresentationQuality::Ready,
        PreviewDecodeExecutionSummary {
            media_layers: 1,
            software_cpu_layers: 1,
            ..PreviewDecodeExecutionSummary::default()
        },
    ))
}

#[test]
fn deferred_root_cpu_materialization_does_not_block_uhd_semantics() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut sequence = solid_sequence("deferred UHD root", Color::from_rgba8(20, 40, 80, 255));
    sequence.settings.resolution = Resolution { width: 3840, height: 2160 };
    let programs = RefCell::new(PreparedVisualProgramCache::default());
    let scratch = RefCell::new(TimelineCompositeScratch::default());
    scratch.borrow_mut().reconfigure_cpu_working_set(
        mondrian_renderer::TimelineCpuWorkingSetGrant {
            max_active_bytes: 0,
            max_retained_scratch_bytes: 0,
        },
    );
    let cancellation = ExecutionCancellationToken::new();
    let graph = PreviewTimelineGraph {
        programs: &programs,
        scratch: &scratch,
        dependency_observer: None,
        generation: 1,
        cancellation: &cancellation,
        author_snapshot: None,
        heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
    };
    let result = resolve_preview_timeline_with_graph(
        PreviewTimelineFrameRequest::new(
            &sequence,
            &[],
            0,
            sequence.settings.resolution,
            PreviewResolutionScale::Full,
            color_context(&sequence),
        ),
        PreviewTimelineSourceAdapters::new(&mut |_| panic!("no media"), &mut |_| {
            panic!("no title")
        }),
        graph,
        None,
    );
    let PreviewTimelineResolution::Ready(resolved) = result else {
        panic!("unrendered GPU root must not reserve CPU canvases");
    };
    assert!(
        resolved.facts.is_empty(),
        "semantic resolution must not allocate a CPU working frame"
    );
    assert_eq!(resolved.plan.cpu_materialization_active_bytes, 663_552_000);
    assert_eq!(
        scratch.borrow().cpu_working_set_diagnostics().retained_scratch_bytes,
        0
    );
    assert!(
        scratch
            .borrow()
            .admit_cpu_active_working_set(
                resolved.plan.cpu_materialization_active_bytes,
                TimelineCpuCompositePrecision::Float32
            )
            .is_err(),
        "later CPU execution still requires its full grant"
    );
}

#[test]
fn solid_plan_is_ui_independent_and_has_mandatory_cache_identity() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    ensure_mondrian_default_ocio_loaded().expect("default OCIO");
    let sequence = solid_sequence("root", Color::from_rgba8(20, 40, 80, 255));
    let target = Resolution { width: 64, height: 36 };
    let mut unexpected_media = |_| panic!("solid plan must not request media");

    let first = resolve_preview_timeline(
        &sequence,
        &[],
        3,
        target,
        PreviewResolutionScale::Full,
        color_context(&sequence),
        &mut unexpected_media,
        &mut |_| panic!("solid plan must not request titles"),
    );
    let PreviewTimelineResolution::Ready(first) = first else {
        panic!("solid Timeline should resolve");
    };
    assert_eq!(first.plan.elements.len(), 1);
    assert!(first.facts.is_empty());

    let mut unexpected_media = |_| panic!("solid plan must not request media");
    let second = resolve_preview_timeline(
        &sequence,
        &[],
        3,
        target,
        PreviewResolutionScale::Full,
        color_context(&sequence),
        &mut unexpected_media,
        &mut |_| panic!("solid plan must not request titles"),
    );
    let PreviewTimelineResolution::Ready(second) = second else {
        panic!("solid Timeline should resolve twice");
    };
    assert_eq!(first.plan.cache_key, second.plan.cache_key);
    assert_eq!(
        first.plan.render_cache_identity,
        second.plan.render_cache_identity
    );
    assert!(first.plan.render_cache_identity.is_some());

    let mut cache_disabled = sequence.clone();
    cache_disabled.settings.preview.cache_enabled = false;
    let disabled = resolve_preview_timeline(
        &cache_disabled,
        &[],
        3,
        target,
        PreviewResolutionScale::Full,
        color_context(&cache_disabled),
        &mut |_| panic!("solid plan must not request media"),
        &mut |_| panic!("solid plan must not request titles"),
    );
    let PreviewTimelineResolution::Ready(disabled) = disabled else {
        panic!("cache-disabled Timeline should resolve");
    };
    assert!(disabled.plan.render_cache_identity.is_none());
}

#[test]
fn program_output_only_change_reuses_pre_output_working_cache_identity() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    ensure_mondrian_default_ocio_loaded().expect("default OCIO");
    let sequence = solid_sequence("program-output-cache", Color::from_rgba8(30, 60, 90, 255));
    let target = Resolution { width: 64, height: 36 };
    let resolve = |sequence: &Sequence| {
        let mut unexpected_media = |_| panic!("solid plan must not request media");
        let result = resolve_preview_timeline(
            sequence,
            &[],
            3,
            target,
            PreviewResolutionScale::Full,
            color_context(sequence),
            &mut unexpected_media,
            &mut |_| panic!("solid plan must not request titles"),
        );
        let PreviewTimelineResolution::Ready(result) = result else {
            panic!("solid Timeline should resolve");
        };
        result
    };

    let rec709 = resolve(&sequence);
    let mut display_p3 = sequence.clone();
    display_p3.settings.color.program_output.color_space = ColorSpace::DisplayP3;
    let display_p3 = resolve(&display_p3);

    assert_ne!(rec709.plan.cache_key, display_p3.plan.cache_key);
    assert_eq!(
        rec709.plan.render_cache_identity, display_p3.plan.render_cache_identity,
        "encoded Program Output must remain downstream of cached working pixels"
    );
}

#[test]
fn preview_execution_admission_fails_before_media_demand_or_decode() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    use mondrian_effects::{
        register_effect_definition, EffectColorDomainContract, EffectDefinition, EffectDeterminism,
        EffectExecutionContract, EffectExecutionModes, EffectGraphTopology, EffectNode,
        EffectResourceLifetime, EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent,
        EffectType,
    };
    use std::sync::Arc;

    let effect_type = EffectType::External(format!(
        "test.preview.predecode.unavailable.{}",
        AssetId::new()
    ));
    register_effect_definition(
        EffectDefinition::new(
            effect_type.key(),
            "Unavailable identity",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::NONE,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: EffectRoiPropagation::PixelLocal,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        })
        .with_graph_builder(Arc::new(|_, _, _| Ok(()))),
    )
    .expect("register GPU-only identity definition");

    let mut sequence = Sequence::new("predecode admission");
    let time_base = sequence.time_base();
    let mut clip =
        Clip::new(AssetId::new(), tt(0, time_base), tt(24, time_base)).expect("media Clip");
    clip.add_effect_node(EffectNode::new(effect_type));
    sequence.video_tracks[0].add_clip(clip).expect("insert media Clip");

    assert!(
        collect_preview_timeline_media_demands(
            &sequence,
            &[],
            0,
            Resolution { width: 64, height: 36 },
            PreviewResolutionScale::Full,
            color_context(&sequence),
        )
        .is_err(),
        "unsupported execution must reject before publishing a media demand"
    );

    let mut media_called = false;
    let mut media = |_| {
        media_called = true;
        pending_media_frame()
    };
    let result = resolve_preview_timeline(
        &sequence,
        &[],
        0,
        Resolution { width: 64, height: 36 },
        PreviewResolutionScale::Full,
        color_context(&sequence),
        &mut media,
        &mut |_| panic!("media plan must not request title rasterization"),
    );
    let PreviewTimelineResolution::Unavailable { reason } = result else {
        panic!("unsupported execution must be terminally unavailable");
    };
    assert_eq!(
        reason.stage(),
        crate::app::preview_unavailability::PreviewOutputStage::TimelineEvaluation
    );
    assert!(
        !media_called,
        "media callback is the decode-adapter Seam and must remain untouched"
    );
}

#[test]
fn media_demand_requests_cpu_working_pixels_only_when_exact_gpu_lowering_is_unavailable() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    use mondrian_effects::{EffectNode, EffectNodeExt, EffectType};

    let target = Resolution { width: 64, height: 36 };
    let plain_asset = AssetId::new();
    let mut plain = Sequence::new("full GPU media demand");
    let plain_time_base = plain.time_base();
    plain.video_tracks[0]
        .add_clip(
            Clip::new(plain_asset, TimelineTime::ZERO, tt(24, plain_time_base))
                .expect("plain media Clip"),
        )
        .expect("insert plain media Clip");
    let plain_demands = collect_preview_timeline_media_demands(
        &plain,
        &[],
        0,
        target,
        PreviewResolutionScale::Full,
        color_context(&plain),
    )
    .expect("plain media demand");
    assert_eq!(plain_demands.len(), 1);
    assert!(
        !plain_demands[0].cpu_working_required,
        "an exact full-GPU identity graph must preserve source/native residency"
    );

    let heterogeneous_asset = AssetId::new();
    let mut heterogeneous = Sequence::new("heterogeneous media demand");
    let heterogeneous_time_base = heterogeneous.time_base();
    let mut clip = Clip::new(
        heterogeneous_asset,
        TimelineTime::ZERO,
        tt(24, heterogeneous_time_base),
    )
    .expect("heterogeneous media Clip");
    clip.add_effect_node(EffectNode::with_defaults(EffectType::GaussianBlur));
    heterogeneous.video_tracks[0]
        .add_clip(clip)
        .expect("insert heterogeneous media Clip");
    let heterogeneous_demands = collect_preview_timeline_media_demands(
        &heterogeneous,
        &[],
        0,
        target,
        PreviewResolutionScale::Full,
        color_context(&heterogeneous),
    )
    .expect("heterogeneous media demand");
    assert_eq!(heterogeneous_demands.len(), 1);
    assert!(
        heterogeneous_demands[0].cpu_working_required,
        "renderer rejection of the exact full-GPU graph must request a CPU working payload"
    );
}

#[test]
fn production_preview_routes_authored_fill_matte_to_gpu() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    use mondrian_core::automation::{PropertyHost, PropertyMutation, PropertyValue};
    use mondrian_effects::{
        EffectType, MaskComponent, MaskEvaluation, MaskShape, PreparedHeterogeneousGpuDispatch,
        PreparedHeterogeneousGpuStep,
    };

    let mut sequence = Sequence::new("Fill matte route");
    let target = Resolution { width: 64, height: 36 };
    sequence.settings.resolution = target;
    sequence.settings.validate().expect("valid authored Sequence canvas");
    let time_base = sequence.time_base();
    let mut clip = Clip::new(AssetId::new(), tt(0, time_base), tt(24, time_base)).unwrap();
    let mut fill = mondrian_effects::instantiate_effect_node(EffectType::Fill).unwrap();
    fill.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::Fill.property_path("fill_mask"),
        value: PropertyValue::Float(1.0),
    })
    .unwrap();
    clip.add_effect_node(fill);
    clip.masks.push(MaskComponent::new(
        "Left half".to_owned(),
        MaskEvaluation {
            shape: MaskShape::Rectangle {
                x: 0.0,
                y: 0.0,
                width: 0.5,
                height: 1.0,
                corner_radius: 0.0,
            },
            ..MaskEvaluation::default()
        },
    ));
    sequence.video_tracks[0].add_clip(clip).unwrap();

    let resolution = resolve_preview_timeline(
        &sequence,
        &[],
        0,
        target,
        PreviewResolutionScale::Full,
        color_context(&sequence),
        &mut |request| {
            assert!(request.cpu_working_required);
            ready_temporal_media_frame(&request, 0.25, 91)
        },
        &mut |_| panic!("media only"),
    );
    let PreviewTimelineResolution::Ready(resolved) = resolution else {
        panic!("authored Fill matte must reach media materialization: {resolution:?}");
    };
    let [ResolvedPreviewElement::Media { prepared_effect_route: Some(route), .. }] =
        resolved.plan.elements.as_slice()
    else {
        panic!("authored Fill matte must retain a prepared route");
    };
    let work = route
        .heterogeneous()
        .expect("authored Fill matte needs GPU continuation")
        .prepared_work();
    assert!(work.gpu_suffix().steps().iter().any(|step| matches!(
        step,
        PreparedHeterogeneousGpuStep::Dispatch(PreparedHeterogeneousGpuDispatch::FillMatte { .. })
    )));
}

#[test]
fn production_timeline_prepares_heterogeneous_route_before_media_materialization() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    use mondrian_core::WorkingColorSpace;
    use mondrian_effects::{
        register_effect_definition, EffectColorDomainContract, EffectDefinition, EffectDeterminism,
        EffectExecutionContract, EffectExecutionModes, EffectGraphTopology, EffectNode,
        EffectNodeExt, EffectRenderOp, EffectResourceLifetime, EffectRoiPropagation,
        EffectStateModel, EffectTemporalInputExtent, EffectType,
    };

    let target = Resolution { width: 64, height: 36 };
    let asset_id = AssetId::new();
    let mut sequence = Sequence::new("prepared heterogeneous Preview route");
    let time_base = sequence.time_base();
    let mut clip = Clip::new(asset_id, TimelineTime::ZERO, tt(24, time_base)).expect("media Clip");
    let blur = EffectNode::with_defaults(EffectType::GaussianBlur);
    let gpu_only_type = EffectType::External(format!("test.preview.gpu-only.{}", AssetId::new()));
    register_effect_definition(
        EffectDefinition::new(
            gpu_only_type.key(),
            "Preview GPU-only route test",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::GPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: EffectRoiPropagation::PixelLocal,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        })
        .with_graph_builder(Arc::new(|_, _, graph| {
            graph.append_unary(EffectRenderOp::ColorAdjust {
                exposure: 0.25,
                contrast: 1.0,
                saturation: 1.0,
                working_color_space: WorkingColorSpace::LinearRec709,
            });
            Ok(())
        })),
    )
    .expect("register GPU-only test Effect");
    clip.add_effect_node(blur);
    clip.add_effect_node(EffectNode::new(gpu_only_type));
    sequence.video_tracks[0].add_clip(clip).expect("insert media Clip");

    let mut media_called = false;
    let resolution = resolve_preview_timeline(
        &sequence,
        &[],
        0,
        target,
        PreviewResolutionScale::Full,
        color_context(&sequence),
        &mut |request: PreviewTimelineMediaRequest| {
            media_called = true;
            assert!(request.cpu_working_required);
            ready_temporal_media_frame(&request, 0.25, 91)
        },
        &mut |_| panic!("media-only plan must not request title rasterization"),
    );
    let resolved = match resolution {
        PreviewTimelineResolution::Ready(resolved) => resolved,
        PreviewTimelineResolution::Unavailable { reason } => panic!(
            "prepared heterogeneous Timeline must reach source materialization: {}",
            reason.detail()
        ),
        PreviewTimelineResolution::Empty | PreviewTimelineResolution::Pending { .. } => {
            panic!("prepared heterogeneous Timeline returned no ready plan")
        }
    };
    assert!(
        media_called,
        "route admission must precede, not suppress, decode adaptation"
    );
    assert!(matches!(
        resolved.plan.elements.as_slice(),
        [ResolvedPreviewElement::Media { prepared_effect_route: Some(_), .. }]
    ));
}

#[test]
fn production_timeline_prepares_procedural_solid_heterogeneous_route_without_media() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    use mondrian_effects::{EffectNodeExt, EffectType};

    let target = Resolution { width: 64, height: 36 };
    let mut sequence = solid_sequence(
        "prepared heterogeneous Solid Color",
        Color::from_rgba8(40, 90, 180, 192),
    );
    sequence.settings.resolution = target;
    let clip = sequence.video_tracks[0].clips.first_mut().expect("Solid Color Clip");
    clip.add_effect_node(mondrian_effects::EffectNode::with_defaults(
        EffectType::GaussianBlur,
    ));
    clip.add_effect_node(preview_gpu_only_point_effect("solid-source"));

    let resolution = resolve_preview_timeline(
        &sequence,
        &[],
        0,
        target,
        PreviewResolutionScale::Full,
        color_context(&sequence),
        &mut |_| panic!("procedural Solid Color must not invoke the media Adapter"),
        &mut |_| panic!("procedural Solid Color must not invoke title rasterization"),
    );
    let resolved = match resolution {
        PreviewTimelineResolution::Ready(resolved) => resolved,
        PreviewTimelineResolution::Unavailable { reason } => panic!(
            "procedural Solid Color must reach the prepared heterogeneous route: {}",
            reason.detail()
        ),
        PreviewTimelineResolution::Empty | PreviewTimelineResolution::Pending { .. } => {
            panic!("procedural heterogeneous Timeline returned no ready plan")
        }
    };
    let [ResolvedPreviewElement::HeterogeneousSolidColor { prepared_route, .. }] =
        resolved.plan.elements.as_slice()
    else {
        panic!("Solid Color must retain its typed procedural source and frozen route")
    };
    assert_eq!(
        prepared_route.frame_extent(),
        EffectFrameExtent::new(64, 36)
    );
}

#[test]
fn production_timeline_binds_nested_cpu_materialization_to_parent_heterogeneous_route() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    use mondrian_effects::{EffectNodeExt, EffectType};

    ensure_mondrian_default_ocio_loaded().expect("default OCIO");
    let target = Resolution { width: 64, height: 36 };
    let mut child = solid_sequence(
        "nested heterogeneous child",
        Color::from_rgba8(40, 90, 180, 255),
    );
    child.settings.resolution = target;
    let child_id = child.id;

    let mut parent = Sequence::new("nested heterogeneous parent");
    parent.settings.resolution = target;
    let time_base = parent.time_base();
    let mut nested = Clip::new_nested_sequence(
        child_id,
        TimelineTime::ZERO,
        tt(24, time_base),
        Some("nested heterogeneous child".to_owned()),
    )
    .expect("nested Clip");
    nested.add_effect_node(mondrian_effects::EffectNode::with_defaults(
        EffectType::GaussianBlur,
    ));
    nested.add_effect_node(preview_gpu_only_point_effect("nested-parent"));
    parent.video_tracks[0].add_clip(nested).expect("insert nested Clip");

    let resolution = resolve_preview_timeline(
        &parent,
        &[child],
        0,
        target,
        PreviewResolutionScale::Full,
        color_context(&parent),
        &mut |_| panic!("solid nested child must not request media"),
        &mut |_| panic!("solid nested child must not request title rasterization"),
    );
    let resolved = match resolution {
        PreviewTimelineResolution::Ready(resolved) => resolved,
        PreviewTimelineResolution::Unavailable { reason } => panic!(
            "nested CPU materialization must reach the parent heterogeneous route: {}",
            reason.detail()
        ),
        PreviewTimelineResolution::Empty | PreviewTimelineResolution::Pending { .. } => {
            panic!("nested heterogeneous Timeline returned no ready plan")
        }
    };
    let [ResolvedPreviewElement::Media { frame, prepared_effect_route: Some(route), .. }] =
        resolved.plan.elements.as_slice()
    else {
        panic!("nested placement must bind its materialized frame to the frozen parent route")
    };
    assert_eq!(
        route.heterogeneous().expect("frozen heterogeneous route").frame_extent(),
        EffectFrameExtent::new(frame.width(), frame.height()),
        "the parent route must bind the exact child materialization raster"
    );
}

#[test]
fn nested_child_still_requires_a_complete_cpu_materialization_route() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    use mondrian_effects::{EffectNodeExt, EffectType};

    let target = Resolution { width: 64, height: 36 };
    let mut child = Sequence::new("nested heterogeneous child blocker");
    child.settings.resolution = target;
    let child_time_base = child.time_base();
    let mut child_media = Clip::new(AssetId::new(), TimelineTime::ZERO, tt(24, child_time_base))
        .expect("child media Clip");
    child_media.add_effect_node(mondrian_effects::EffectNode::with_defaults(
        EffectType::GaussianBlur,
    ));
    child_media.add_effect_node(preview_gpu_only_point_effect("nested-child-blocker"));
    child.video_tracks[0].add_clip(child_media).expect("insert child media Clip");
    let child_id = child.id;

    let mut parent = Sequence::new("nested heterogeneous child blocker parent");
    parent.settings.resolution = target;
    let parent_time_base = parent.time_base();
    parent.video_tracks[0]
        .add_clip(
            Clip::new_nested_sequence(
                child_id,
                TimelineTime::ZERO,
                tt(24, parent_time_base),
                Some("nested heterogeneous child blocker".to_owned()),
            )
            .expect("nested Clip"),
        )
        .expect("insert nested Clip");

    let mut media_called = false;
    let resolution = resolve_preview_timeline(
        &parent,
        &[child],
        0,
        target,
        PreviewResolutionScale::Full,
        color_context(&parent),
        &mut |_| {
            media_called = true;
            pending_media_frame()
        },
        &mut |_| panic!("media-only nested child must not request title rasterization"),
    );
    let PreviewTimelineResolution::Unavailable { reason } = resolution else {
        panic!("a heterogeneous child cannot masquerade as a CPU materialization route")
    };
    assert_eq!(
        reason.stage(),
        crate::app::preview_unavailability::PreviewOutputStage::TimelineEvaluation
    );
    assert!(reason.detail().contains("cannot materialize through the CPU Adapter"));
    assert!(
        !media_called,
        "nested route admission must fail before the child media Adapter"
    );
}

#[test]
fn ordinary_current_layers_are_admitted_together_before_pending_is_returned() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    ensure_mondrian_default_ocio_loaded().expect("default OCIO");
    let mut sequence = Sequence::new("video and static Current batch");
    sequence.settings.resolution = Resolution { width: 2, height: 1 };
    let video = AssetId::new();
    let still = AssetId::new();
    let duration = tt(60, sequence.time_base());
    sequence.video_tracks[0]
        .add_clip(Clip::new(video, TimelineTime::ZERO, duration).expect("video"))
        .expect("insert video");
    sequence.video_tracks[1]
        .add_clip(Clip::new_still_image(still, TimelineTime::ZERO, duration).expect("still"))
        .expect("insert still");
    for all_ready in [false, true] {
        let mut requests = Vec::new();
        let result = resolve_preview_timeline(
            &sequence,
            &[],
            5,
            sequence.settings.resolution,
            PreviewResolutionScale::Full,
            color_context(&sequence),
            &mut |request: PreviewTimelineMediaRequest| {
                requests.push(request.clone());
                if all_ready || request.asset_id == still {
                    ready_temporal_media_frame(&request, 0.25, 87)
                } else {
                    pending_media_frame()
                }
            },
            &mut |_| panic!("no title"),
        );
        assert_eq!(
            requests.len(),
            2,
            "each exact layer is admitted once per evaluation"
        );
        assert!(requests.iter().any(|request| request.asset_id == video));
        assert!(requests.iter().any(|request| request.asset_id == still
            && request.source_sample.time() == TimelineTime::ZERO));
        if all_ready {
            assert!(matches!(result, PreviewTimelineResolution::Ready(_)));
        } else {
            assert!(matches!(result, PreviewTimelineResolution::Pending { .. }));
        }
    }
}

#[test]
fn source_readiness_media_never_replays_nested_dsp() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    assert_source_readiness_precedes_nested_dsp(ReadinessSource::Media);
}

#[test]
fn source_readiness_temporal_media_never_replays_nested_dsp() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    assert_source_readiness_precedes_nested_dsp(ReadinessSource::TemporalMedia);
}

#[test]
fn source_readiness_title_never_replays_nested_dsp() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    assert_source_readiness_precedes_nested_dsp(ReadinessSource::Title);
}

#[test]
fn preparation_keeps_ready_media_after_producer_cache_eviction() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    ensure_mondrian_default_ocio_loaded().unwrap();
    for retain_attempt in [false, true] {
        let mut root = Sequence::new("two-source preparation");
        root.settings.resolution = Resolution { width: 2, height: 1 };
        let a = AssetId::new();
        let b = AssetId::new();
        let duration = tt(24, root.time_base());
        root.video_tracks[0]
            .add_clip(Clip::new(a, TimelineTime::ZERO, duration).unwrap())
            .unwrap();
        root.video_tracks[1]
            .add_clip(Clip::new(b, TimelineTime::ZERO, duration).unwrap())
            .unwrap();
        let programs = RefCell::new(PreparedVisualProgramCache::default());
        let scratch = RefCell::new(TimelineCompositeScratch::default());
        let cancellation = ExecutionCancellationToken::new();
        let graph = PreviewTimelineGraph {
            programs: &programs,
            scratch: &scratch,
            dependency_observer: None,
            generation: 77,
            cancellation: &cancellation,
            author_snapshot: None,
            heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
        };
        let mut saved = None;
        let mut queried = Vec::new();
        for (step, available) in [a, b].into_iter().enumerate() {
            // The producer can retain only one frame. A has been evicted when
            // B arrives; only the original attempt can still own both inputs.
            let result = resolve_preview_timeline_with_graph(
                PreviewTimelineFrameRequest::new(
                    &root,
                    &[],
                    0,
                    root.settings.resolution,
                    PreviewResolutionScale::Full,
                    color_context(&root),
                ),
                PreviewTimelineSourceAdapters::new(
                    &mut |request: PreviewTimelineMediaRequest| {
                        queried.push(request.asset_id);
                        if request.asset_id == available {
                            ready_temporal_media_frame(
                                &request,
                                if available == a { 0.25 } else { 0.75 },
                                93,
                            )
                        } else {
                            pending_media_frame()
                        }
                    },
                    &mut |_| panic!("media-only preparation"),
                ),
                graph,
                saved.take(),
            );
            if step == 0 {
                let PreviewTimelineResolution::Pending { preparation: Some(preparation), .. } =
                    result
                else {
                    panic!("B has not arrived")
                };
                assert_eq!(preparation.request().generation(), 77);
                assert_eq!(
                    preparation.request().evaluation().position,
                    FramePosition::new(0, root.time_base())
                );
                if retain_attempt {
                    saved = Some(preparation);
                }
            } else if retain_attempt {
                let PreviewTimelineResolution::Ready(ready) = result else {
                    panic!("retained A and newly arrived B must complete the original attempt")
                };
                let mut pixels = ready
                    .plan
                    .elements
                    .iter()
                    .map(|element| match element {
                        ResolvedPreviewElement::Media { frame, .. } => {
                            frame.working_frame().unwrap().frame.rgba_f32().data[0][0]
                        }
                        _ => panic!("media sources"),
                    })
                    .collect::<Vec<_>>();
                pixels.sort_by(f32::total_cmp);
                assert_eq!(pixels, [0.25, 0.75]);
            } else {
                assert!(
                    matches!(result, PreviewTimelineResolution::Pending { .. }),
                    "discarding the attempt reproduces the old stateless retry starvation"
                );
            }
        }
        assert_eq!(
            queried.iter().filter(|id| **id == a).count(),
            if retain_attempt { 1 } else { 2 }
        );
        assert_eq!(queried.iter().filter(|id| **id == b).count(), 2);
    }
}

#[test]
fn preparation_keeps_title_pixels_after_producer_cache_eviction() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    assert_title_preparation_survives_eviction(false);
}

#[test]
fn temporal_title_preparation_keeps_exact_history_after_cache_eviction() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    assert_title_preparation_survives_eviction(true);
}

fn assert_title_preparation_survives_eviction(temporal: bool) {
    ensure_mondrian_default_ocio_loaded().unwrap();
    let mut root = Sequence::new("two title inputs");
    root.settings.resolution = Resolution { width: 512, height: 128 };
    root.settings.frame_rate = Rational::new(4, 1);
    let duration = tt(24, root.time_base());
    for (index, text) in ["A", "B"].into_iter().enumerate() {
        if temporal && index > 0 {
            break;
        }
        let mut clip = Clip::new_basic_title(
            text,
            mondrian_core::default_basic_title_font_family(),
            TimelineTime::ZERO,
            duration,
        )
        .unwrap();
        if temporal {
            use mondrian_core::automation::PropertyHost;
            use mondrian_core::{BasicTitle, Keyframe, PropertyMutation, PropertyValue};
            clip.apply_property_mutation(PropertyMutation::SetStaticValue {
                path: BasicTitle::FILL_PATH.into(),
                value: PropertyValue::Color(Color { r: 1., g: 0.25, b: 0.5, a: 0.75 }),
            })
            .unwrap();
            for (time, size) in [
                (TimelineTime::ZERO, 20.),
                (TimelineTime::new(2, 1).unwrap(), 44.),
            ] {
                clip.apply_property_mutation(PropertyMutation::SetKeyframe {
                    path: BasicTitle::FONT_SIZE_PATH.into(),
                    keyframe: Keyframe::linear(time, PropertyValue::Float(size)),
                })
                .unwrap();
            }
            clip.add_effect_node(temporal_blend_effect(TimelineTime::new(3, 8).unwrap()));
        }
        root.video_tracks[index].add_clip(clip).unwrap();
    }
    let programs = RefCell::new(PreparedVisualProgramCache::default());
    let scratch = RefCell::new(TimelineCompositeScratch::default());
    let cancellation = ExecutionCancellationToken::new();
    let graph = PreviewTimelineGraph {
        programs: &programs,
        scratch: &scratch,
        dependency_observer: None,
        generation: 78,
        cancellation: &cancellation,
        // This attempt owns one immutable author snapshot, as production does.
        author_snapshot: Some(PreparedVisualAuthorSnapshotIdentity::new(78)),
        heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
    };
    let mut rasterizer = mondrian_renderer::BasicTitleRasterizer::with_cache_budget(1, 0);
    let mut requested = Vec::<PreviewTimelineTitleRequest>::new();
    let mut published = None::<(BasicTitleRasterRequestIdentity, BasicTitleRasterFrame)>;
    let mut saved = None;
    let mut calls = Vec::new();
    for step in 0..3 {
        if step == 2 {
            // A concurrent registration must not replace the in-flight closure
            // or discard title pixels retained from its original producers.
            let _ = temporal_sample_effect(TimelineTime::ZERO);
        }
        if step > 0 {
            let request = &requested[step - 1];
            let frame = rasterizer
                .rasterize(
                    &request.title,
                    request.author_resolution,
                    request.title_safe_margin,
                    request.target_resolution,
                    request.working_color_space,
                    request.sample_aspect_ratio,
                )
                .unwrap();
            published = Some((request.identity(), frame));
        }
        let result = resolve_preview_timeline_with_graph(
            PreviewTimelineFrameRequest::new(
                &root,
                &[],
                if temporal { 4 } else { 0 },
                root.settings.resolution,
                PreviewResolutionScale::Full,
                color_context(&root),
            ),
            PreviewTimelineSourceAdapters::new(
                &mut |_| panic!("titles only"),
                &mut |request: PreviewTimelineTitleRequest| {
                    let identity = request.identity();
                    calls.push(identity);
                    if !requested.iter().any(|r| r.identity() == identity) {
                        requested.push(request);
                    }
                    match &published {
                        Some((key, frame)) if *key == identity => {
                            PreviewTimelineTitleFrame::Ready(frame.clone())
                        }
                        _ => PreviewTimelineTitleFrame::Pending,
                    }
                },
            ),
            graph,
            saved.take(),
        );
        if step < 2 {
            let PreviewTimelineResolution::Pending { preparation: Some(preparation), .. } = result
            else {
                panic!("one title remains pending")
            };
            if step == 1 {
                assert!(preparation.retained_title_bytes().unwrap() > 0);
            }
            saved = Some(preparation);
        } else {
            let PreviewTimelineResolution::Ready(ready) = result else {
                panic!("both retained title inputs must be ready")
            };
            assert_eq!(ready.plan.elements.len(), if temporal { 1 } else { 2 });
            for element in ready.plan.elements {
                let ResolvedPreviewElement::Media { frame, .. } = element else {
                    panic!("title source")
                };
                assert!(frame
                    .working_frame()
                    .unwrap()
                    .frame
                    .rgba_f32()
                    .data
                    .iter()
                    .any(|pixel| pixel[3] > 0.0));
            }
        }
    }
    assert_eq!(
        calls.iter().filter(|key| **key == requested[0].identity()).count(),
        2
    );
    assert_eq!(
        calls.iter().filter(|key| **key == requested[1].identity()).count(),
        3
    );
}

#[test]
fn preparation_cannot_renew_cancellation_or_absolute_deadline() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    ensure_mondrian_default_ocio_loaded().unwrap();
    for renew_deadline in [false, true] {
        let mut root = Sequence::new("canceled preparation");
        root.settings.resolution = Resolution { width: 2, height: 1 };
        let duration = tt(24, root.time_base());
        root.video_tracks[0]
            .add_clip(Clip::new(AssetId::new(), TimelineTime::ZERO, duration).unwrap())
            .unwrap();
        let programs = RefCell::new(PreparedVisualProgramCache::default());
        let scratch = RefCell::new(TimelineCompositeScratch::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let cancellation = ExecutionCancellationToken::new().with_deadline(deadline);
        let graph = PreviewTimelineGraph {
            programs: &programs,
            scratch: &scratch,
            dependency_observer: None,
            generation: 79,
            cancellation: &cancellation,
            author_snapshot: None,
            heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
        };
        let request = || {
            PreviewTimelineFrameRequest::new(
                &root,
                &[],
                0,
                root.settings.resolution,
                PreviewResolutionScale::Full,
                color_context(&root),
            )
        };
        let result = resolve_preview_timeline_with_graph(
            request(),
            PreviewTimelineSourceAdapters::new(&mut |_| pending_media_frame(), &mut |_| {
                panic!("no title")
            }),
            graph,
            None,
        );
        let PreviewTimelineResolution::Pending { preparation: Some(preparation), .. } = result
        else {
            panic!("pending source")
        };
        if !renew_deadline {
            preparation.request().cancellation().cancel();
        }
        let replacement = ExecutionCancellationToken::new().with_deadline(if renew_deadline {
            deadline + std::time::Duration::from_secs(60)
        } else {
            deadline
        });
        let result = resolve_preview_timeline_with_graph(
            request(),
            PreviewTimelineSourceAdapters::new(
                &mut |_| panic!("a canceled attempt cannot re-admit media"),
                &mut |_| panic!("no title"),
            ),
            PreviewTimelineGraph { cancellation: &replacement, ..graph },
            Some(preparation),
        );
        let PreviewTimelineResolution::Unavailable { reason } = result else {
            panic!("canceled owner must stop")
        };
        assert_eq!(
            reason.disposition(),
            crate::app::preview_unavailability::PreviewUnavailabilityDisposition::Stopped
        );
        assert!(!replacement.is_canceled());
    }
}

#[test]
fn preparation_queries_shared_pending_sources_once_per_retry() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    ensure_mondrian_default_ocio_loaded().unwrap();
    let mut root = Sequence::new("shared pending input");
    let asset = AssetId::new();
    let duration = tt(24, root.time_base());
    for index in 0..2 {
        root.video_tracks[index]
            .add_clip(Clip::new(asset, TimelineTime::ZERO, duration).unwrap())
            .unwrap();
    }
    let programs = RefCell::new(PreparedVisualProgramCache::default());
    let scratch = RefCell::new(TimelineCompositeScratch::default());
    let cancellation = ExecutionCancellationToken::new();
    let graph = PreviewTimelineGraph {
        programs: &programs,
        scratch: &scratch,
        dependency_observer: None,
        generation: 80,
        cancellation: &cancellation,
        author_snapshot: None,
        heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
    };
    let mut prepared = None;
    let mut calls = 0;
    for pass in 1..=2 {
        let result = resolve_preview_timeline_with_graph(
            PreviewTimelineFrameRequest::new(
                &root,
                &[],
                0,
                root.settings.resolution,
                PreviewResolutionScale::Full,
                color_context(&root),
            ),
            PreviewTimelineSourceAdapters::new(
                &mut |_| {
                    calls += 1;
                    pending_media_frame()
                },
                &mut |_| panic!("no title"),
            ),
            graph,
            prepared.take(),
        );
        let PreviewTimelineResolution::Pending { preparation: Some(preparation), .. } = result
        else {
            panic!("pending")
        };
        prepared = Some(preparation);
        assert_eq!(
            calls, pass,
            "same source referenced twice must be queried only once per pass"
        );
    }
}

#[test]
fn source_readiness_admits_the_mixed_batch_and_preserves_retry_or_error() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    ensure_mondrian_default_ocio_loaded().unwrap();
    let mut root = Sequence::new("mixed readiness batch");
    root.settings.resolution = Resolution { width: 64, height: 32 };
    let duration = tt(24, root.time_base());
    let producer = AssetId::new();
    let retry = AssetId::new();
    root.video_tracks[0]
        .add_clip(Clip::new(producer, TimelineTime::ZERO, duration).unwrap())
        .unwrap();
    root.video_tracks[1]
        .add_clip(
            Clip::new_basic_title(
                "Batch title",
                mondrian_core::default_basic_title_font_family(),
                TimelineTime::ZERO,
                duration,
            )
            .unwrap(),
        )
        .unwrap();
    root.video_tracks[2]
        .add_clip(Clip::new(retry, TimelineTime::ZERO, duration).unwrap())
        .unwrap();
    for terminal_error in [false, true] {
        let mut media_calls = Vec::new();
        let mut title_calls = 0;
        let result = resolve_preview_timeline(
            &root,
            &[],
            5,
            root.settings.resolution,
            PreviewResolutionScale::Full,
            color_context(&root),
            &mut |request: PreviewTimelineMediaRequest| {
                media_calls.push(request.asset_id);
                if request.asset_id == retry {
                    PreviewTimelineMediaFrame::Pending {
                        wait: PreviewTimelineMediaWait::RetryAdmission,
                    }
                } else if terminal_error {
                    PreviewTimelineMediaFrame::Unavailable {
                        reason: PreviewUnavailability::failed(
                            PreviewOutputStage::InputAdaptation,
                            "terminal source error",
                        ),
                    }
                } else {
                    pending_media_frame()
                }
            },
            &mut |_| {
                title_calls += 1;
                PreviewTimelineTitleFrame::Pending
            },
        );
        assert_eq!(media_calls.len(), 2);
        assert!(media_calls.contains(&producer) && media_calls.contains(&retry));
        assert_eq!(
            title_calls, 1,
            "a media wait must not defer title admission"
        );
        if terminal_error {
            assert!(matches!(
                result,
                PreviewTimelineResolution::Unavailable { .. }
            ));
        } else {
            assert!(matches!(result, PreviewTimelineResolution::Pending {
                dependency: PreviewTimelinePendingDependency::Media {
                    asset_id, wait: PreviewTimelineMediaWait::RetryAdmission,
                }
            , .. } if asset_id == retry));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadinessSource {
    Media,
    TemporalMedia,
    Title,
}

fn assert_source_readiness_precedes_nested_dsp(source_kind: ReadinessSource) {
    use mondrian_effects::{
        register_effect_definition, EffectColorDomainContract, EffectDefinition,
        EffectExecutionContract, EffectExecutionModes, EffectNode, EffectType,
    };
    ensure_mondrian_default_ocio_loaded().unwrap();
    let renders = Arc::new(AtomicU64::new(0));
    let calls = renders.clone();
    let kind = EffectType::External(format!("test.preview.readiness.{}", AssetId::new()));
    register_effect_definition(
        EffectDefinition::new(
            kind.key(),
            "Invocation readiness probe",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: mondrian_effects::EffectDeterminism::Nondeterministic,
            roi_propagation: mondrian_effects::EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_custom_float_render_backend(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            mondrian_effects::EffectCachePolicy::Uncacheable,
            Arc::new(move |frame, _, _| {
                let value = (calls.fetch_add(1, Ordering::SeqCst) + 1) as f32 * 0.25;
                for pixel in frame.pixels_mut() {
                    pixel[0] = value;
                }
                Ok(())
            }),
        ),
    )
    .unwrap();
    let target = Resolution { width: 64, height: 32 };
    let mut child = solid_sequence("ready child", Color::from_rgba8(20, 40, 80, 255));
    child.settings.resolution = target;
    child.video_tracks[0].clips[0].add_effect_node(EffectNode::new(kind));
    let mut root = Sequence::new("source readiness owner");
    root.settings.resolution = target;
    let duration = tt(24, root.time_base());
    root.video_tracks[0]
        .add_clip(Clip::new_nested_sequence(child.id, TimelineTime::ZERO, duration, None).unwrap())
        .unwrap();
    let asset = AssetId::new();
    let mut waiting = if source_kind == ReadinessSource::Title {
        Clip::new_basic_title(
            "Pending title",
            mondrian_core::default_basic_title_font_family(),
            TimelineTime::ZERO,
            duration,
        )
        .unwrap()
    } else {
        Clip::new(asset, TimelineTime::ZERO, duration).unwrap()
    };
    if source_kind == ReadinessSource::TemporalMedia {
        waiting.add_effect_node(temporal_blend_effect(TimelineTime::new(1, 30).unwrap()));
    }
    let waiting_clip_id = waiting.id;
    root.video_tracks[1].add_clip(waiting).unwrap();
    let programs = RefCell::new(PreparedVisualProgramCache::default());
    let scratch = RefCell::new(TimelineCompositeScratch::default());
    let mut rasterizer = mondrian_renderer::BasicTitleRasterizer::new();
    // Retry the same owner while media/raster preparation waits or fails. No
    // upstream DSP may run until the entire frozen source closure is ready.
    for disposition in 0..4 {
        let mut media_calls = 0;
        let mut title_calls = 0;
        let result = resolve_preview_timeline_with_programs(
            &root,
            std::slice::from_ref(&child),
            5,
            target,
            PreviewResolutionScale::Full,
            color_context(&root),
            &mut |request: PreviewTimelineMediaRequest| {
                assert_eq!(request.asset_id, asset);
                media_calls += 1;
                match disposition {
                    0 => pending_media_frame(),
                    1 => PreviewTimelineMediaFrame::Pending {
                        wait: PreviewTimelineMediaWait::RetryAdmission,
                    },
                    2 => PreviewTimelineMediaFrame::Unavailable {
                        reason: PreviewUnavailability::failed(
                            PreviewOutputStage::InputAdaptation,
                            "source preparation failed",
                        ),
                    },
                    _ => ready_temporal_media_frame(&request, 0.0, 92),
                }
            },
            &mut |request: PreviewTimelineTitleRequest| {
                title_calls += 1;
                match disposition {
                    0 | 1 => PreviewTimelineTitleFrame::Pending,
                    2 => PreviewTimelineTitleFrame::Unavailable {
                        reason: PreviewUnavailability::failed(
                            PreviewOutputStage::GeneratedSource,
                            "title preparation failed",
                        ),
                    },
                    _ => PreviewTimelineTitleFrame::Ready(
                        rasterizer
                            .rasterize(
                                &request.title,
                                request.author_resolution,
                                request.title_safe_margin,
                                request.target_resolution,
                                request.working_color_space,
                                request.sample_aspect_ratio,
                            )
                            .unwrap(),
                    ),
                }
            },
            &programs,
            &scratch,
        );
        if disposition != 2
            && let PreviewTimelineResolution::Unavailable { reason } = &result
        {
            panic!("source-readiness probe must pass owner admission: {reason}");
        }
        assert_eq!(
            media_calls,
            match source_kind {
                ReadinessSource::Media => 1,
                ReadinessSource::TemporalMedia => 2,
                ReadinessSource::Title => 0,
            }
        );
        assert_eq!(
            title_calls,
            usize::from(source_kind == ReadinessSource::Title)
        );
        if disposition < 2 {
            assert!(matches!(result, PreviewTimelineResolution::Pending { .. }));
            assert_eq!(
                renders.load(Ordering::SeqCst),
                0,
                "pending source must precede nested DSP"
            );
            if disposition == 1 && source_kind != ReadinessSource::Title {
                assert!(
                    matches!(
                        result,
                        PreviewTimelineResolution::Pending {
                            dependency: PreviewTimelinePendingDependency::Media {
                                wait: PreviewTimelineMediaWait::RetryAdmission,
                                ..
                            },
                            ..
                        }
                    ),
                    "unadmitted temporal media must retain retry authority"
                );
            }
        } else if disposition == 2 {
            let PreviewTimelineResolution::Unavailable { reason } = result else {
                panic!("source failure must remain terminal")
            };
            if source_kind == ReadinessSource::TemporalMedia {
                assert_eq!(reason, PreviewUnavailability::failed(
                    PreviewOutputStage::InputAdaptation,
                    format!(
                        "temporal media source for Clip {waiting_clip_id} at {}: source preparation failed",
                        tt(5, root.time_base()),
                    ),
                ));
            }
            assert_eq!(renders.load(Ordering::SeqCst), 0);
        } else {
            let PreviewTimelineResolution::Ready(ready) = result else {
                panic!("ready sources must execute")
            };
            assert_eq!(renders.load(Ordering::SeqCst), 1);
            assert!(
                ready.plan.elements.iter().any(|element| match element {
                    ResolvedPreviewElement::Media { frame, .. } =>
                        frame.working_frame().is_ok_and(|working| working
                            .frame
                            .rgba_f32()
                            .data
                            .iter()
                            .all(|p| p[0] == 0.25)),
                    _ => false,
                }),
                "nested processor must publish its first invocation, not a replayed state"
            );
        }
    }
}

#[test]
fn temporal_preview_schedules_the_complete_cross_zero_set_before_publishing() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let (sequence, asset_id, clip_id) = temporal_media_sequence();
    let target = sequence.settings.resolution;
    let mut scheduled = Vec::new();
    let pending = resolve_preview_timeline(
        &sequence,
        &[],
        0,
        target,
        PreviewResolutionScale::Full,
        color_context(&sequence),
        &mut |request: PreviewTimelineMediaRequest| {
            scheduled.push(request);
            pending_media_frame()
        },
        &mut |_| panic!("temporal media must not request titles"),
    );
    assert!(matches!(
        pending,
        PreviewTimelineResolution::Pending {
            dependency: PreviewTimelinePendingDependency::Temporal {
                clip_id: pending_clip,
                pending_sources: 2,
            },
            ..
        } if pending_clip == clip_id
    ));
    assert_eq!(scheduled.len(), 2);
    assert!(scheduled
        .iter()
        .all(|request| request.asset_id == asset_id && request.cpu_working_required));
    assert_eq!(scheduled[0].source_sample.time(), TimelineTime::ZERO);
    assert_eq!(
        scheduled[1].source_sample.time(),
        TimelineTime::new(-1, 30).expect("signed source request"),
        "the generic temporal planner must not clamp history at Timeline zero"
    );

    let ready = resolve_preview_timeline(
        &sequence,
        &[],
        0,
        target,
        PreviewResolutionScale::Full,
        color_context(&sequence),
        &mut |request: PreviewTimelineMediaRequest| {
            let red = if request.source_sample.time() < TimelineTime::ZERO {
                0.0
            } else {
                1.0
            };
            ready_temporal_media_frame(&request, red, 1)
        },
        &mut |_| panic!("temporal media must not request titles"),
    );
    let PreviewTimelineResolution::Ready(ready) = ready else {
        panic!("a complete frozen temporal source set must publish");
    };
    let [ResolvedPreviewElement::Media { frame, .. }] = ready.plan.elements.as_slice() else {
        panic!("temporal media must lower through the ordinary media compositor seam");
    };
    let pixel = frame.working_frame().expect("working temporal output").frame.rgba_f32().data[0];
    assert!(
        (pixel[0] - 0.75).abs() < 1.0e-6,
        "unexpected temporal blend: {pixel:?}"
    );
}

#[test]
fn temporal_preview_schedules_and_publishes_finite_lookahead() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut sequence = Sequence::new("Preview future temporal media");
    sequence.settings.frame_rate = Rational::new(30, 1);
    sequence.settings.resolution = Resolution { width: 2, height: 1 };
    let time_base = sequence.time_base();
    let asset_id = AssetId::new();
    let mut clip =
        Clip::new(asset_id, TimelineTime::ZERO, tt(60, time_base)).expect("temporal media Clip");
    clip.add_effect_node(temporal_sample_effect(
        TimelineTime::new(1, 30).expect("one-frame lookahead"),
    ));
    sequence.video_tracks[0].add_clip(clip).expect("insert temporal media Clip");
    let target = sequence.settings.resolution;
    let mut scheduled = Vec::new();

    let pending = resolve_preview_timeline(
        &sequence,
        &[],
        0,
        target,
        PreviewResolutionScale::Full,
        color_context(&sequence),
        &mut |request: PreviewTimelineMediaRequest| {
            scheduled.push(request);
            pending_media_frame()
        },
        &mut |_| panic!("temporal media must not request titles"),
    );
    assert!(matches!(
        pending,
        PreviewTimelineResolution::Pending {
            dependency: PreviewTimelinePendingDependency::Temporal { pending_sources: 2, .. },
            ..
        }
    ));
    assert_eq!(
        scheduled.iter().map(|request| request.source_sample.time()).collect::<Vec<_>>(),
        vec![
            TimelineTime::ZERO,
            TimelineTime::new(1, 30).expect("future time")
        ]
    );

    let ready = resolve_preview_timeline(
        &sequence,
        &[],
        0,
        target,
        PreviewResolutionScale::Full,
        color_context(&sequence),
        &mut |request: PreviewTimelineMediaRequest| {
            let red = if request.source_sample.time().is_zero() {
                0.0
            } else {
                1.0
            };
            ready_temporal_media_frame(&request, red, 2)
        },
        &mut |_| panic!("temporal media must not request titles"),
    );
    let PreviewTimelineResolution::Ready(ready) = ready else {
        panic!("complete finite lookahead must publish");
    };
    let [ResolvedPreviewElement::Media { frame, .. }] = ready.plan.elements.as_slice() else {
        panic!("future temporal media must use the ordinary compositor seam");
    };
    let pixel = frame.working_frame().expect("working temporal output").frame.rgba_f32().data[0];
    assert!(
        (pixel[0] - 0.25).abs() < 1.0e-6,
        "unexpected lookahead blend: {pixel:?}"
    );
}

#[test]
fn temporal_preview_cache_identity_is_generation_and_source_complete() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let (sequence, _, _) = temporal_media_sequence();
    let target = sequence.settings.resolution;
    let programs = RefCell::new(PreparedVisualProgramCache::default());
    let scratch = RefCell::new(TimelineCompositeScratch::default());

    let resolve = |generation: u64,
                   cancellation: ExecutionCancellationToken,
                   identity_salt: u64|
     -> PreviewTimelineResolution {
        let graph = PreviewTimelineGraph {
            programs: &programs,
            scratch: &scratch,
            dependency_observer: None,
            generation,
            cancellation: &cancellation,
            author_snapshot: None,
            heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
        };
        let mut media = |request: PreviewTimelineMediaRequest| {
            let red = if request.source_sample.time() < TimelineTime::ZERO {
                0.0
            } else {
                1.0
            };
            ready_temporal_media_frame(&request, red, identity_salt)
        };
        let mut title = |_| panic!("temporal media must not request titles");
        resolve_preview_timeline_with_graph(
            PreviewTimelineFrameRequest::new(
                &sequence,
                &[],
                0,
                target,
                PreviewResolutionScale::Full,
                color_context(&sequence),
            ),
            PreviewTimelineSourceAdapters::new(&mut media, &mut title),
            graph,
            None,
        )
    };
    let key = |resolution: PreviewTimelineResolution| {
        let PreviewTimelineResolution::Ready(ready) = resolution else {
            panic!("temporal Preview should resolve");
        };
        ready.plan.cache_key
    };

    let first = key(resolve(71, ExecutionCancellationToken::new(), 10));
    let same = key(resolve(71, ExecutionCancellationToken::new(), 10));
    assert_eq!(
        first, same,
        "same generation and complete source identity must be stable"
    );
    let changed_source = key(resolve(71, ExecutionCancellationToken::new(), 11));
    assert_ne!(
        first, changed_source,
        "provider revision evidence must participate in final Preview identity"
    );
    let changed_generation = key(resolve(72, ExecutionCancellationToken::new(), 10));
    assert_ne!(
        first, changed_generation,
        "a seek-generation rotation must not reuse the previous temporal output"
    );

    let canceled = ExecutionCancellationToken::new();
    canceled.cancel();
    let mut media_calls = 0usize;
    let graph = PreviewTimelineGraph {
        programs: &programs,
        scratch: &scratch,
        dependency_observer: None,
        generation: 73,
        cancellation: &canceled,
        author_snapshot: None,
        heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
    };
    let mut media = |_: PreviewTimelineMediaRequest| {
        media_calls += 1;
        pending_media_frame()
    };
    let mut title = |_| panic!("temporal media must not request titles");
    let canceled_result = resolve_preview_timeline_with_graph(
        PreviewTimelineFrameRequest::new(
            &sequence,
            &[],
            0,
            target,
            PreviewResolutionScale::Full,
            color_context(&sequence),
        ),
        PreviewTimelineSourceAdapters::new(&mut media, &mut title),
        graph,
        None,
    );
    assert!(matches!(
        canceled_result,
        PreviewTimelineResolution::Unavailable { .. }
    ));
    assert_eq!(
        media_calls, 0,
        "cancellation must stop before any scheduler/Frame Store source request"
    );
}

#[test]
fn preview_clip_masks_keep_effect_only_inert_and_limit_local_grade() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    use mondrian_core::automation::PropertyValue;
    use mondrian_core::mask_data::{MaskComponent, MaskEvaluation, MaskParticipation, MaskShape};
    use mondrian_effects::{EffectNode, EffectNodeExt, EffectType};

    ensure_mondrian_default_ocio_loaded().unwrap();
    let target = Resolution { width: 7, height: 5 };
    let mut sequence = solid_sequence("Geometry only", Color::from_rgba8(64, 128, 255, 255));
    sequence.settings.resolution = target;
    let render = |sequence: &Sequence| {
        let PreviewTimelineResolution::Ready(resolved) = resolve_preview_timeline(
            sequence,
            &[],
            0,
            target,
            PreviewResolutionScale::Full,
            color_context(sequence),
            &mut |_| panic!("solid must not request media"),
            &mut |_| panic!("solid must not request titles"),
        ) else {
            panic!("solid must resolve");
        };
        // The plain solid can bypass rasterization; an active local grade cannot.
        assert_eq!(resolved.plan.elements.len(), 1);
        composite_resolved_preview_working(
            target.width,
            target.height,
            &resolved.plan.elements,
            &resolved.plan.color_context,
            resolved.plan.sampling,
            &mut TimelineCompositeScratch::default(),
            &mut mondrian_effects::EffectProcessorControl::uncancelled(),
        )
        .unwrap()
        .frame
    };
    let baseline = render(&sequence);
    let mut mask = MaskComponent::new("Geometry".into(), MaskEvaluation::default());
    mask.participation = MaskParticipation::EffectOnly;
    sequence.video_tracks[0].clips[0].add_mask_component(mask);
    let candidate = render(&sequence);
    assert_eq!(candidate.descriptor(), baseline.descriptor());
    assert_eq!(candidate.rgba_f32().sampling, baseline.rgba_f32().sampling);
    assert_eq!(candidate.rgba_f32().data, baseline.rgba_f32().data);
    assert!(candidate.rgba_f32().data.iter().all(|pixel| pixel[2] > 0.0 && pixel[3] == 1.0));

    let kind = EffectType::BasicCorrection;
    let mut grade = EffectNode::with_defaults(kind.clone());
    grade
        .set_static_value_by_parameter(
            &kind.parameter_id("master_exposure").unwrap(),
            PropertyValue::Float(1.0),
        )
        .unwrap();
    sequence.video_tracks[0].clips[0].add_effect_node(grade);
    let unmasked = render(&sequence);
    sequence.video_tracks[0].clips[0].add_mask_component(MaskComponent::new(
        "Left half".into(),
        MaskEvaluation {
            shape: MaskShape::Rectangle {
                x: 0.0,
                y: 0.0,
                width: 0.5,
                height: 1.0,
                corner_radius: 0.0,
            },
            ..MaskEvaluation::default()
        },
    ));
    let local = render(&sequence);
    let outside = (target.width - 1) as usize;
    assert!(unmasked.rgba_f32().data[0][0] > baseline.rgba_f32().data[0][0] + 0.05);
    assert_eq!(local.rgba_f32().data[0], unmasked.rgba_f32().data[0]);
    assert_eq!(
        local.rgba_f32().data[outside],
        baseline.rgba_f32().data[outside]
    );
    assert!(local.rgba_f32().data.iter().all(|pixel| pixel[3] == 1.0));
}

#[test]
fn preview_executes_cross_dissolve_through_shared_working_compositor() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    ensure_mondrian_default_ocio_loaded().expect("default OCIO");
    let mut sequence = Sequence::new("preview Cross Dissolve");
    let time_base = sequence.time_base();
    let left = Clip::new_solid_color(
        AssetId::new(),
        Color::from_rgba8(255, 0, 0, 255),
        tt(0, time_base),
        tt(2, time_base),
    )
    .expect("left solid");
    let right = Clip::new_solid_color(
        AssetId::new(),
        Color::from_rgba8(0, 0, 255, 255),
        tt(2, time_base),
        tt(2, time_base),
    )
    .expect("right solid");
    let (left_id, right_id) = (left.id, right.id);
    sequence.video_tracks[0].add_clip(left).expect("left placement");
    sequence.video_tracks[0].add_clip(right).expect("right placement");
    sequence
        .video_transitions
        .push(mondrian_timeline::VideoTransition::cross_dissolve(
            left_id,
            right_id,
            mondrian_core::TimelineTimeRange::new(tt(1, time_base), tt(2, time_base))
                .expect("transition range"),
        ));
    sequence.validate_author_identities().expect("valid author graph");
    let target = Resolution { width: 1, height: 1 };
    let context = color_context(&sequence);
    let mut unexpected_media = |_| panic!("solid Transition must not request media");
    let PreviewTimelineResolution::Ready(resolved) = resolve_preview_timeline(
        &sequence,
        &[],
        2,
        target,
        PreviewResolutionScale::Full,
        context.clone(),
        &mut unexpected_media,
        &mut |_| panic!("solid Transition must not request titles"),
    ) else {
        panic!("Cross Dissolve must resolve");
    };
    assert!(matches!(
        resolved.plan.elements.as_slice(),
        [ResolvedPreviewElement::CrossDissolve { progress, .. }] if *progress == 0.5
    ));
    let mut scratch = TimelineCompositeScratch::default();
    let output = composite_resolved_preview_working(
        1,
        1,
        &resolved.plan.elements,
        &resolved.plan.color_context,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        &mut scratch,
        &mut mondrian_effects::EffectProcessorControl::uncancelled(),
    )
    .expect("Preview Cross Dissolve composite");
    let pixel = output.frame.rgba_f32().data[0];
    assert!((pixel[0] - 0.5).abs() < 1.0e-6, "unexpected red: {pixel:?}");
    assert_eq!(pixel[1], 0.0);
    assert!(
        (pixel[2] - 0.5).abs() < 1.0e-6,
        "unexpected blue: {pixel:?}"
    );
    assert_eq!(pixel[3], 1.0);
    assert_eq!(output.composite_diagnostics.float_linear_composites, 1);
}

#[test]
fn temporal_transition_keeps_both_exact_endpoint_values() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut sequence = Sequence::new("temporal Cross Dissolve");
    sequence.settings.frame_rate = Rational::new(30, 1);
    sequence.settings.resolution = Resolution { width: 2, height: 1 };
    let time_base = sequence.time_base();
    let mut left = Clip::new_solid_color(
        AssetId::new(),
        Color::from_rgba8(255, 0, 0, 255),
        tt(0, time_base),
        tt(30, time_base),
    )
    .expect("left solid");
    left.add_effect_node(temporal_blend_effect(
        TimelineTime::new(1, 30).expect("one-frame history"),
    ));
    let mut right = Clip::new_solid_color(
        AssetId::new(),
        Color::from_rgba8(0, 0, 255, 255),
        tt(30, time_base),
        tt(30, time_base),
    )
    .expect("right solid");
    right.add_effect_node(temporal_blend_effect(
        TimelineTime::new(1, 30).expect("one-frame history"),
    ));
    let (left_id, right_id) = (left.id, right.id);
    sequence.video_tracks[0].add_clip(left).expect("left placement");
    sequence.video_tracks[0].add_clip(right).expect("right placement");
    sequence
        .video_transitions
        .push(mondrian_timeline::VideoTransition::cross_dissolve(
            left_id,
            right_id,
            mondrian_core::TimelineTimeRange::new(
                TimelineTime::new(29, 30).expect("transition start"),
                TimelineTime::new(2, 30).expect("transition duration"),
            )
            .expect("transition range"),
        ));
    sequence.validate_author_identities().expect("valid author graph");

    let mut unexpected_media = |_| panic!("temporal Solid Color must not request media");
    let PreviewTimelineResolution::Ready(resolved) = resolve_preview_timeline(
        &sequence,
        &[],
        30,
        sequence.settings.resolution,
        PreviewResolutionScale::Full,
        color_context(&sequence),
        &mut unexpected_media,
        &mut |_| panic!("temporal Solid Color must not request titles"),
    ) else {
        panic!("temporal Transition should resolve");
    };
    let [ResolvedPreviewElement::CrossDissolve { left, right, progress }] =
        resolved.plan.elements.as_slice()
    else {
        panic!("both temporal endpoints must lower as their prepared pixel values");
    };
    assert!(matches!(left, ResolvedPreviewTransitionInput::Media { .. }));
    assert!(matches!(
        right,
        ResolvedPreviewTransitionInput::Media { .. }
    ));
    assert_eq!(*progress, 0.5);
}

#[test]
fn temporal_nested_history_fails_closed_before_zero_and_recurses_when_valid() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    ensure_mondrian_default_ocio_loaded().expect("default OCIO");
    let mut child = solid_sequence("temporal child", Color::from_rgba8(32, 96, 224, 255));
    child.settings.frame_rate = Rational::new(30, 1);
    child.settings.resolution = Resolution { width: 2, height: 1 };
    child.settings.preview.resolution_scale = 1.0;
    let mut parent = Sequence::new("temporal parent");
    parent.settings.frame_rate = Rational::new(30, 1);
    parent.settings.resolution = Resolution { width: 2, height: 1 };
    let time_base = parent.time_base();
    let mut nested = Clip::new_nested_sequence(
        child.id,
        TimelineTime::ZERO,
        tt(30, time_base),
        Some("temporal child".to_owned()),
    )
    .expect("nested Clip");
    nested.add_effect_node(temporal_blend_effect(
        TimelineTime::new(1, 30).expect("one-frame history"),
    ));
    parent.video_tracks[0].add_clip(nested).expect("nested placement");

    let before_handle = resolve_preview_timeline(
        &parent,
        std::slice::from_ref(&child),
        0,
        parent.settings.resolution,
        PreviewResolutionScale::Full,
        color_context(&parent),
        &mut |_| panic!("nested Solid Color must not request media"),
        &mut |_| panic!("nested Solid Color must not request titles"),
    );
    assert!(
        matches!(
            before_handle,
            PreviewTimelineResolution::Unavailable { ref reason }
                if reason.detail().contains("insufficient source handle")
        ),
        "negative nested history must not clamp to the child's current frame"
    );

    let valid = resolve_preview_timeline(
        &parent,
        std::slice::from_ref(&child),
        1,
        parent.settings.resolution,
        PreviewResolutionScale::Full,
        color_context(&parent),
        &mut |_| panic!("nested Solid Color must not request media"),
        &mut |_| panic!("nested Solid Color must not request titles"),
    );
    let PreviewTimelineResolution::Ready(valid) = valid else {
        panic!("nested history with complete child handles should resolve");
    };
    assert!(matches!(
        valid.plan.elements.as_slice(),
        [ResolvedPreviewElement::Media { .. }]
    ));
}

#[test]
fn nested_frame_cells_preserve_preview_export_pixels_for_mixed_reverse_and_hold_maps() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    use mondrian_timeline::ClipSourceTimeMap;
    ensure_mondrian_default_ocio_loaded().expect("default OCIO");
    let resolution = Resolution { width: 2, height: 1 };
    let mut child = Sequence::new("child cell witnesses");
    child.settings.frame_rate = Rational::new(3, 1);
    child.settings.resolution = resolution;
    child.settings.preview.resolution_scale = 1.0;
    // Off-grid cuts distinguish real child frames from the old accidental
    // half-frame evaluations: base frames are red/green/blue; the last half
    // frame is yellow. These are explicit fixture times, not project defaults.
    for (start, duration, color) in [
        (
            TimelineTime::ZERO,
            TimelineTime::new(1, 6).expect("first cut"),
            Color { r: 1., g: 0., b: 0., a: 1. },
        ),
        (
            TimelineTime::new(1, 6).expect("second start"),
            TimelineTime::ONE_THIRD,
            Color { r: 0., g: 1., b: 0., a: 1. },
        ),
        (
            TimelineTime::new(1, 2).expect("third start"),
            TimelineTime::ONE_THIRD,
            Color { r: 0., g: 0., b: 1., a: 1. },
        ),
        (
            TimelineTime::new(5, 6).expect("last start"),
            TimelineTime::new(1, 6).expect("last duration"),
            Color { r: 1., g: 1., b: 0., a: 1. },
        ),
    ] {
        child.video_tracks[0]
            .add_clip(
                Clip::new_solid_color(AssetId::new(), color, start, duration)
                    .expect("child witness"),
            )
            .expect("child placement");
    }
    let before_end = mondrian_core::SourceSampleTarget::strict_predecessor(TimelineTime::ONE);
    for (parent_rate, frame, source_map, temporal, expected, child_frame) in [
        (
            Rational::new(4, 1),
            1,
            ClipSourceTimeMap::identity(TimelineTime::ZERO),
            false,
            [1., 0., 0., 1.],
            0,
        ),
        (
            Rational::new(6, 1),
            1,
            ClipSourceTimeMap::identity(TimelineTime::ZERO),
            false,
            [1., 0., 0., 1.],
            0,
        ),
        (
            Rational::new(4, 1),
            0,
            ClipSourceTimeMap::constant(
                TimelineTime::ONE,
                mondrian_core::TimeScale::new(-1, 1).expect("reverse"),
            ),
            false,
            [0., 0., 1., 1.],
            2,
        ),
        (
            Rational::new(4, 1),
            0,
            ClipSourceTimeMap::hold(before_end),
            false,
            [0., 0., 1., 1.],
            2,
        ),
        // The owned temporal fixture mixes .25 history(red) into current(green).
        (
            Rational::new(4, 1),
            2,
            ClipSourceTimeMap::identity(TimelineTime::ZERO),
            true,
            [0.25, 0.75, 0., 1.],
            1,
        ),
    ] {
        let mut parent = Sequence::new("nested cell pixel parity");
        parent.settings.frame_rate = parent_rate;
        parent.settings.resolution = resolution;
        parent.settings.preview.resolution_scale = 1.0;
        let mut nested =
            Clip::new_nested_sequence(child.id, TimelineTime::ZERO, TimelineTime::ONE, None)
                .expect("nested Clip");
        nested.replace_source_time_map(source_map).expect("source map");
        if temporal {
            nested.add_effect_node(temporal_blend_effect(
                TimelineTime::new(1, 4).expect("history"),
            ));
        }
        parent.video_tracks[0].add_clip(nested).expect("parent placement");
        let preview = resolve_preview_timeline(
            &parent,
            std::slice::from_ref(&child),
            frame,
            resolution,
            PreviewResolutionScale::Full,
            color_context(&parent),
            &mut |_| panic!("procedural child must not decode media"),
            &mut |_| panic!("procedural child must not rasterize titles"),
        );
        let PreviewTimelineResolution::Ready(preview) = preview else {
            panic!("valid nested cell must resolve: {preview:?}");
        };
        let preview_working = composite_resolved_preview_working(
            resolution.width,
            resolution.height,
            &preview.plan.elements,
            &preview.plan.color_context,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &mut TimelineCompositeScratch::default(),
            &mut mondrian_effects::EffectProcessorControl::uncancelled(),
        )
        .expect("Preview working pixels");
        let range = mondrian_export::preset::TimelineExportRange::WorkArea {
            start_frame: frame,
            end_frame_exclusive: frame + 1,
        };
        let prepared = mondrian_export::prepare_timeline_export_dependencies(
            &parent,
            std::slice::from_ref(&child),
            range,
            false,
        )
        .expect("original Export Programs");
        let snapshot = mondrian_export::preset::TimelineExportSnapshot::captured(
            mondrian_core::ProjectColorEnvironment::default(),
            parent,
            vec![child.clone()],
            std::collections::HashMap::new(),
            range,
            prepared.execution_snapshot().clone(),
        );
        let export =
            mondrian_export::queue::export_visual_frame_validation(&snapshot, frame, resolution)
                .expect("Export working pixels");
        assert_eq!(preview.semantic_trace, export.semantic_trace);
        assert_eq!(preview.semantic_trace.nodes[1].frame, child_frame);
        assert_eq!(preview_working.frame, export.working_frame);
        for pixel in &preview_working.frame.rgba_f32().data {
            for (actual, expected_component) in pixel.iter().zip(expected) {
                assert!(
                    (actual - expected_component).abs() < 1e-6,
                    "pixel {pixel:?}, expected {expected:?}"
                );
            }
        }
    }
}

#[test]
fn nested_temporal_preview_and_export_share_prepared_semantics_and_pixels() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    ensure_mondrian_default_ocio_loaded().expect("default OCIO");
    let resolution = Resolution { width: 2, height: 1 };
    let frame_rate = Rational::new(30, 1);
    let one_frame = TimelineTime::new(1, 30).expect("one frame");

    let mut child = Sequence::new("temporal parity child");
    child.settings.frame_rate = frame_rate;
    child.settings.resolution = resolution;
    child.settings.preview.resolution_scale = 1.0;
    child.video_tracks.clear();
    let mut child_track = mondrian_timeline::Track::new_video("V1");
    child_track
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 },
                TimelineTime::ZERO,
                one_frame,
            )
            .expect("red child frame"),
        )
        .expect("insert red child frame");
    child_track
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 },
                one_frame,
                TimelineTime::new(2, 30).expect("two frames"),
            )
            .expect("blue child frames"),
        )
        .expect("insert blue child frames");
    child.video_tracks.push(child_track);

    let mut parent = Sequence::new("temporal parity parent");
    parent.settings.frame_rate = frame_rate;
    parent.settings.resolution = resolution;
    parent.settings.preview.resolution_scale = 1.0;
    let mut nested = Clip::new_nested_sequence(
        child.id,
        TimelineTime::ZERO,
        TimelineTime::new(3, 30).expect("three frames"),
        Some("temporal parity child".to_owned()),
    )
    .expect("nested Clip");
    nested.add_effect_node(temporal_blend_effect(one_frame));
    let nested_clip_id = nested.id;
    parent.video_tracks[0].add_clip(nested).expect("insert nested Clip");

    let preview = resolve_preview_timeline(
        &parent,
        std::slice::from_ref(&child),
        1,
        resolution,
        PreviewResolutionScale::Full,
        color_context(&parent),
        &mut |_| panic!("nested Solid Color must not request media"),
        &mut |_| panic!("nested Solid Color must not request titles"),
    );
    let PreviewTimelineResolution::Ready(preview) = preview else {
        panic!("Preview temporal parity frame must resolve");
    };
    let mut preview_scratch = TimelineCompositeScratch::default();
    let preview_working = composite_resolved_preview_working(
        resolution.width,
        resolution.height,
        &preview.plan.elements,
        &preview.plan.color_context,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        &mut preview_scratch,
        &mut mondrian_effects::EffectProcessorControl::uncancelled(),
    )
    .expect("Preview working composite");

    let range = mondrian_export::preset::TimelineExportRange::WorkArea {
        start_frame: 1,
        end_frame_exclusive: 2,
    };
    let prepared = mondrian_export::prepare_timeline_export_dependencies(
        &parent,
        std::slice::from_ref(&child),
        range,
        false,
    )
    .expect("prepare immutable Export Programs");
    let export_snapshot = mondrian_export::preset::TimelineExportSnapshot::captured(
        mondrian_core::ProjectColorEnvironment::default(),
        parent.clone(),
        vec![child.clone()],
        std::collections::HashMap::new(),
        range,
        prepared.execution_snapshot().clone(),
    );
    let export =
        mondrian_export::queue::export_visual_frame_validation(&export_snapshot, 1, resolution)
            .expect("Export working composite");

    assert_eq!(
        preview.semantic_trace, export.semantic_trace,
        "Preview and Export must consume the same prepared Program, nested projection, temporal sample set, instance paths, ROI, and compiled graph identity"
    );
    assert_eq!(
        preview_working.frame, export.working_frame,
        "the same prepared semantics must produce identical working-linear pixels"
    );

    let root = &preview.semantic_trace.nodes[0];
    assert_eq!(root.sequence_id, parent.id);
    assert_eq!(root.frame, 1);
    assert_eq!(root.temporal_batches.len(), 1);
    let batch = &root.temporal_batches[0];
    assert_eq!(batch.placement.clip_id, nested_clip_id);
    assert_eq!(batch.output_time, one_frame);
    assert_eq!(batch.frame_extent, EffectFrameExtent::new(2, 1));
    assert_eq!(
        batch.output_roi,
        EffectFrameExtent::new(2, 1).full_frame_roi()
    );
    assert_ne!(
        batch.effect_graph_fingerprint,
        mondrian_effects::identity_compiled_effect_graph()
            .expect("identity graph")
            .semantic_fingerprint(),
        "the parity gate must exercise the real temporal graph"
    );
    assert_eq!(batch.source_samples.len(), 2);
    assert_eq!(
        batch
            .source_samples
            .iter()
            .map(|sample| sample.effect_request.time)
            .collect::<Vec<_>>(),
        vec![one_frame, TimelineTime::ZERO]
    );
    for (sample, expected_time) in batch.source_samples.iter().zip([one_frame, TimelineTime::ZERO])
    {
        let mondrian_renderer::PreparedVisualExecutionTemporalSourceKindTrace::NestedSequence {
            sequence_id,
            source_sample,
            child_node_index,
            ..
        } = &sample.source
        else {
            panic!("the parity gate must retain nested temporal source semantics");
        };
        assert_eq!(*sequence_id, child.id);
        assert_eq!(source_sample.time(), expected_time);
        let child_node = &preview.semantic_trace.nodes[*child_node_index];
        assert_eq!(child_node.sequence_id, child.id);
        assert_eq!(child_node.time, expected_time);
        assert_eq!(child_node.instance_path.len(), 1);
        assert_eq!(
            child_node.instance_path[0],
            mondrian_renderer::PreparedVisualExecutionInstanceStepTrace::Nested {
                placement: sample.placement,
                sample: mondrian_renderer::PreparedVisualExecutionSampleTrace::Temporal(
                    sample.effect_request,
                ),
            }
        );
    }
    assert_eq!(root.nested_bindings.len(), 2);
    assert!(root.nested_bindings.iter().all(|binding| {
        matches!(
            binding.sample,
            mondrian_renderer::PreparedVisualExecutionSampleTrace::Temporal(_)
        )
    }));
    assert_eq!(
        root.nested_bindings
            .iter()
            .map(|binding| binding.source_sample.time())
            .collect::<Vec<_>>(),
        vec![one_frame, TimelineTime::ZERO]
    );
    assert_eq!(preview.semantic_trace.nodes.len(), 3);
    assert!(preview.semantic_trace.nodes[1..].iter().all(|node| {
        node.sequence_id == child.id
            && node.instance_path.len() == 1
            && matches!(
                node.instance_path[0],
                mondrian_renderer::PreparedVisualExecutionInstanceStepTrace::Nested {
                    sample: mondrian_renderer::PreparedVisualExecutionSampleTrace::Temporal(_),
                    ..
                }
            )
    }));
    let pixel = preview_working.frame.rgba_f32().data[0];
    assert!(
        (pixel[0] - 0.25).abs() < 1.0e-6
            && pixel[1].abs() < 1.0e-6
            && (pixel[2] - 0.75).abs() < 1.0e-6
            && (pixel[3] - 1.0).abs() < 1.0e-6,
        "past temporal blend must combine child frame 1 blue with child frame 0 red: {pixel:?}"
    );
}

#[test]
fn nested_sequence_uses_shared_recursion_and_emits_execution_facts() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    ensure_mondrian_default_ocio_loaded().expect("default OCIO");
    let child = solid_sequence("child", Color::from_rgba8(48, 120, 220, 255));
    let child_id = child.id;
    let mut parent = Sequence::new("parent");
    let time_base = parent.time_base();
    parent.video_tracks[0]
        .add_clip(
            Clip::new_nested_sequence(
                child_id,
                tt(0, time_base),
                tt(24, time_base),
                Some("child".to_owned()),
            )
            .expect("valid nested clip"),
        )
        .expect("insert nested clip");
    let mut unexpected_media = |_| panic!("nested solid plan must not request media");

    let resolution = resolve_preview_timeline(
        &parent,
        std::slice::from_ref(&child),
        3,
        Resolution { width: 64, height: 36 },
        PreviewResolutionScale::Full,
        color_context(&parent),
        &mut unexpected_media,
        &mut |_| panic!("nested solid plan must not request titles"),
    );
    let PreviewTimelineResolution::Ready(resolved) = resolution else {
        panic!("nested Timeline should resolve");
    };
    assert_eq!(resolved.plan.elements.len(), 1);
    assert!(resolved
        .facts
        .iter()
        .any(|fact| matches!(fact, PreviewTimelineExecutionFact::Composite(_))));
    assert!(resolved
        .facts
        .iter()
        .any(|fact| matches!(fact, PreviewTimelineExecutionFact::CpuExecution(_))));
}

#[test]
fn nested_sequence_keeps_its_own_canvas_under_shared_runtime_quality() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut child = Sequence::new("child media");
    child.settings.resolution = Resolution { width: 1280, height: 720 };
    child.settings.preview.resolution_scale = 0.5;
    child.settings.color.input.auto_tone_map_media = false;
    let asset_id = AssetId::new();
    let child_time_base = child.time_base();
    child.video_tracks[0]
        .add_clip(
            Clip::new(asset_id, tt(0, child_time_base), tt(24, child_time_base))
                .expect("media clip"),
        )
        .expect("insert child media");

    let mut parent = Sequence::new("parent");
    let parent_time_base = parent.time_base();
    parent.video_tracks[0]
        .add_clip(
            Clip::new_nested_sequence(
                child.id,
                tt(0, parent_time_base),
                tt(24, parent_time_base),
                Some("child media".to_owned()),
            )
            .expect("nested clip"),
        )
        .expect("insert nested clip");

    let demands = collect_preview_timeline_media_demands(
        &parent,
        std::slice::from_ref(&child),
        0,
        Resolution { width: 64, height: 36 },
        PreviewResolutionScale::Quarter,
        color_context(&parent),
    )
    .expect("nested media demands");
    assert_eq!(demands.len(), 1);
    assert_eq!(demands[0].asset_id, asset_id);
    assert!(
        !demands[0].input_color.input_tone_map,
        "nested media input policy must come from the child Sequence, not parent Program Output"
    );
    assert_eq!(
        demands[0].target_resolution,
        Resolution { width: 160, height: 90 }
    );

    let mut observed_resolution = None;
    let mut media = |request: PreviewTimelineMediaRequest| {
        observed_resolution = Some(request.target_resolution);
        pending_media_frame()
    };
    let result = resolve_preview_timeline(
        &parent,
        std::slice::from_ref(&child),
        0,
        Resolution { width: 64, height: 36 },
        PreviewResolutionScale::Quarter,
        color_context(&parent),
        &mut media,
        &mut |_| panic!("nested media plan must not request titles"),
    );

    assert!(matches!(
        result,
        PreviewTimelineResolution::Pending {
            dependency: PreviewTimelinePendingDependency::Media { asset_id: pending_id, .. },
            ..
        } if pending_id == asset_id
    ));
    assert_eq!(
        observed_resolution,
        Some(Resolution { width: 160, height: 90 })
    );
}

#[test]
fn nested_sequence_projects_exact_time_onto_the_child_evaluation_grid() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut child = Sequence::new("30 fps child");
    child.settings.frame_rate = Rational::new(30, 1);
    let asset_id = AssetId::new();
    let child_time_base = child.time_base();
    child.video_tracks[0]
        .add_clip(
            Clip::new(asset_id, tt(0, child_time_base), tt(30, child_time_base))
                .expect("child media clip"),
        )
        .expect("insert child media");

    let mut parent = Sequence::new("24 fps parent");
    parent.settings.frame_rate = Rational::new(24, 1);
    let parent_time_base = parent.time_base();
    parent.video_tracks[0]
        .add_clip(
            Clip::new_nested_sequence(
                child.id,
                tt(0, parent_time_base),
                tt(24, parent_time_base),
                Some("30 fps child".to_owned()),
            )
            .expect("nested clip"),
        )
        .expect("insert nested clip");

    let demands = collect_preview_timeline_media_demands(
        &parent,
        std::slice::from_ref(&child),
        12,
        Resolution { width: 64, height: 36 },
        PreviewResolutionScale::Full,
        color_context(&parent),
    )
    .expect("mixed-rate nested media demands");

    assert_eq!(demands.len(), 1);
    assert_eq!(demands[0].asset_id, asset_id);
    assert_eq!(
        demands[0].source_sample.time(),
        mondrian_core::TimelineTime::new(1, 2).expect("exact half second")
    );
}

#[test]
fn nested_cpu_composition_requests_working_media_without_changing_root_gpu_candidate() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut child = Sequence::new("CPU materialized child");
    child.settings.frame_rate = Rational::FPS_30;
    child.settings.resolution = Resolution { width: 224, height: 144 };
    let asset = AssetId::new();
    child.video_tracks[0]
        .add_clip(Clip::new(asset, TimelineTime::ZERO, TimelineTime::new(1, 1).unwrap()).unwrap())
        .unwrap();
    let mut parent = Sequence::new("Viewer root");
    parent.settings.frame_rate = Rational::FPS_50;
    parent.settings.resolution = Resolution { width: 192, height: 128 };
    parent.video_tracks[0]
        .add_clip(
            Clip::new_nested_sequence(
                child.id,
                TimelineTime::ZERO,
                TimelineTime::new(1, 1).unwrap(),
                None,
            )
            .unwrap(),
        )
        .unwrap();
    let nested = collect_preview_timeline_media_demands(
        &parent,
        std::slice::from_ref(&child),
        0,
        parent.settings.resolution,
        PreviewResolutionScale::Full,
        color_context(&parent),
    )
    .unwrap();
    let [nested] = nested.as_slice() else {
        panic!("one original child media demand");
    };
    assert_eq!(nested.asset_id, asset);
    assert!(
        nested.cpu_working_required,
        "the actual nested CPU consumer cannot consume a compact YUV/native surface"
    );

    // Opening that same child as the Viewer root has a different consumer.
    // Its complete GPU graph must retain the ordinary native/source candidate.
    let root = collect_preview_timeline_media_demands(
        &child,
        &[],
        0,
        nested.target_resolution,
        PreviewResolutionScale::Full,
        color_context(&child),
    )
    .unwrap();
    let [root] = root.as_slice() else {
        panic!("one original root media demand");
    };
    assert_eq!(root.asset_id, nested.asset_id);
    assert_eq!(root.source_sample, nested.source_sample);
    assert_eq!(root.target_resolution, nested.target_resolution);
    assert!(
        !root.cpu_working_required,
        "nested requirements cannot become a global CPU policy"
    );
}

#[test]
fn media_pending_and_unavailable_are_distinct_terminal_shapes() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut sequence = Sequence::new("media");
    let asset_id = AssetId::new();
    let time_base = sequence.time_base();
    sequence.video_tracks[0]
        .add_clip(Clip::new(asset_id, tt(0, time_base), tt(24, time_base)).expect("media clip"))
        .expect("insert media clip");
    let target = Resolution { width: 64, height: 36 };

    let mut pending = |_| pending_media_frame();
    assert!(matches!(
        resolve_preview_timeline(
            &sequence,
            &[],
            0,
            target,
            PreviewResolutionScale::Full,
            color_context(&sequence),
            &mut pending,
            &mut |_| panic!("media plan must not request titles"),
        ),
        PreviewTimelineResolution::Pending {
            dependency: PreviewTimelinePendingDependency::Media { asset_id: pending_id, .. },
            ..
        } if pending_id == asset_id
    ));

    let mut unavailable = |_| PreviewTimelineMediaFrame::Unavailable {
        reason: PreviewUnavailability::blocked(PreviewOutputStage::MediaResolution, "offline"),
    };
    assert!(matches!(
        resolve_preview_timeline(
            &sequence,
            &[],
            0,
            target,
            PreviewResolutionScale::Full,
            color_context(&sequence),
            &mut unavailable,
            &mut |_| panic!("media plan must not request titles"),
        ),
        PreviewTimelineResolution::Unavailable { reason } if reason.detail().contains("offline")
    ));
}

#[test]
fn missing_nested_sequence_is_explicitly_unavailable() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut parent = Sequence::new("parent");
    let time_base = parent.time_base();
    let missing_id = SequenceId::new();
    parent.video_tracks[0]
        .add_clip(
            Clip::new_nested_sequence(missing_id, tt(0, time_base), tt(24, time_base), None)
                .expect("nested clip"),
        )
        .expect("insert nested clip");
    let mut unexpected_media = |_| panic!("missing nested plan must not request media");

    let demand_error = collect_preview_timeline_media_demands(
        &parent,
        &[],
        0,
        Resolution { width: 64, height: 36 },
        PreviewResolutionScale::Full,
        color_context(&parent),
    )
    .expect_err("missing nested demand must fail");
    assert!(demand_error.detail().contains(&missing_id.to_string()));

    assert!(matches!(
        resolve_preview_timeline(
            &parent,
            &[],
            0,
            Resolution { width: 64, height: 36 },
            PreviewResolutionScale::Full,
            color_context(&parent),
            &mut unexpected_media,
            &mut |_| panic!("missing nested plan must not request titles"),
        ),
        PreviewTimelineResolution::Unavailable { reason } if reason.detail().contains(&missing_id.to_string())
    ));
}

#[test]
fn empty_nested_sequence_is_transparent_instead_of_blocking_parent_output() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let child = Sequence::new("empty-child");
    let mut parent = Sequence::new("parent");
    let time_base = parent.time_base();
    parent.video_tracks[0]
        .add_clip(
            Clip::new_nested_sequence(child.id, tt(0, time_base), tt(24, time_base), None)
                .expect("nested clip"),
        )
        .expect("insert nested clip");
    let mut unexpected_media = |_| panic!("empty nested Sequence must not request media");

    let PreviewTimelineResolution::Ready(resolved) = resolve_preview_timeline(
        &parent,
        &[child],
        0,
        Resolution { width: 64, height: 36 },
        PreviewResolutionScale::Full,
        color_context(&parent),
        &mut unexpected_media,
        &mut |_| panic!("empty nested plan must not request titles"),
    ) else {
        panic!("empty nested Sequence must resolve as a transparent layer");
    };
    assert_eq!(resolved.plan.elements.len(), 1);
    let ResolvedPreviewElement::Media { frame, .. } = &resolved.plan.elements[0] else {
        panic!("nested Sequence must lower to a media layer");
    };
    let working = frame.working_frame().expect("transparent working frame");
    assert!(working.frame.rgba_f32().data.iter().all(|pixel| *pixel == [0.0; 4]));
}

#[test]
fn temporal_title_preview_and_export_share_exact_glyph_pixels() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    use mondrian_core::automation::PropertyHost;
    use mondrian_core::{BasicTitle, Keyframe, PropertyMutation, PropertyValue};
    ensure_mondrian_default_ocio_loaded().unwrap();
    let resolution = Resolution { width: 317, height: 179 };
    for nested in [false, true] {
        let mut title_sequence = Sequence::new("Animated original title");
        title_sequence.settings.frame_rate = Rational::new(4, 1);
        title_sequence.settings.resolution = resolution;
        title_sequence.settings.preview.resolution_scale = 1.0;
        // Keep the selected OCIO package and its pinned working space coherent.
        title_sequence.settings.color.input.auto_tone_map_media = false;
        let mut title = Clip::new_basic_title(
            "Off-canvas history ".repeat(3),
            mondrian_core::default_basic_title_font_family(),
            TimelineTime::ZERO,
            TimelineTime::new(3, 1).unwrap(),
        )
        .unwrap();
        title
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: BasicTitle::FILL_PATH.into(),
                value: PropertyValue::Color(Color { r: 2., g: -0.25, b: 1.5, a: 0.6 }),
            })
            .unwrap();
        for (time, size) in [
            (TimelineTime::ZERO, 20.),
            (TimelineTime::new(2, 1).unwrap(), 44.),
        ] {
            title
                .apply_property_mutation(PropertyMutation::SetKeyframe {
                    path: BasicTitle::FONT_SIZE_PATH.into(),
                    keyframe: Keyframe::linear(time, PropertyValue::Float(size)),
                })
                .unwrap();
        }
        title.add_effect_node(temporal_blend_effect(TimelineTime::new(3, 8).unwrap()));
        title_sequence.video_tracks[0].add_clip(title).unwrap();
        let (root, children) = if nested {
            let mut root = Sequence::new("Title history parent");
            root.settings = title_sequence.settings.clone();
            root.video_tracks[0]
                .add_clip(
                    Clip::new_nested_sequence(
                        title_sequence.id,
                        TimelineTime::ZERO,
                        TimelineTime::new(3, 1).unwrap(),
                        None,
                    )
                    .unwrap(),
                )
                .unwrap();
            (root, vec![title_sequence])
        } else {
            (title_sequence, vec![])
        };
        let mut rasterizer = mondrian_renderer::BasicTitleRasterizer::new();
        let mut sizes = Vec::new();
        let result = resolve_preview_timeline(
            &root,
            &children,
            4,
            resolution,
            PreviewResolutionScale::Full,
            color_context(&root),
            &mut |_| panic!("procedural title must not decode media"),
            &mut |request: PreviewTimelineTitleRequest| {
                sizes.push(request.title.font_size);
                PreviewTimelineTitleFrame::Ready(
                    rasterizer
                        .rasterize(
                            &request.title,
                            request.author_resolution,
                            request.title_safe_margin,
                            request.target_resolution,
                            request.working_color_space,
                            request.sample_aspect_ratio,
                        )
                        .unwrap(),
                )
            },
        );
        let PreviewTimelineResolution::Ready(preview) = result else {
            panic!("finite temporal title must resolve through original producers");
        };
        sizes.sort_by(f32::total_cmp);
        assert_eq!(
            sizes,
            [27.5, 32.],
            "exact Clip instants, including off-grid history"
        );
        let working = composite_resolved_preview_working(
            resolution.width,
            resolution.height,
            &preview.plan.elements,
            &preview.plan.color_context,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &mut TimelineCompositeScratch::default(),
            &mut mondrian_effects::EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert!(working.frame.rgba_f32().data.iter().any(|p| p[3] > 0.));
        let range = mondrian_export::preset::TimelineExportRange::WorkArea {
            start_frame: 4,
            end_frame_exclusive: 5,
        };
        let prepared =
            mondrian_export::prepare_timeline_export_dependencies(&root, &children, range, false)
                .unwrap();
        let snapshot = mondrian_export::preset::TimelineExportSnapshot::captured(
            mondrian_core::ProjectColorEnvironment::default(),
            root,
            children,
            std::collections::HashMap::new(),
            range,
            prepared.execution_snapshot().clone(),
        );
        let export =
            mondrian_export::queue::export_visual_frame_validation(&snapshot, 4, resolution)
                .unwrap();
        assert_eq!(preview.semantic_trace, export.semantic_trace);
        assert_eq!(working.frame, export.working_frame);
    }
}

#[test]
fn basic_title_enters_the_shared_working_linear_preview_path() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    ensure_mondrian_default_ocio_loaded().expect("default OCIO");
    let mut sequence = Sequence::new("Basic Title");
    sequence.settings.resolution = Resolution { width: 640, height: 360 };
    let time_base = sequence.time_base();
    sequence.video_tracks[0]
        .add_clip(
            Clip::new_basic_title(
                "Mondrian",
                mondrian_core::default_basic_title_font_family(),
                tt(0, time_base),
                tt(24, time_base),
            )
            .expect("title"),
        )
        .expect("title placement");
    let mut rasterizer = mondrian_renderer::BasicTitleRasterizer::new();
    let mut title_frame = |request: PreviewTimelineTitleRequest| {
        PreviewTimelineTitleFrame::Ready(
            rasterizer
                .rasterize(
                    &request.title,
                    request.author_resolution,
                    request.title_safe_margin,
                    request.target_resolution,
                    request.working_color_space,
                    mondrian_core::SampleAspectRatio::SQUARE,
                )
                .expect("title raster"),
        )
    };
    let mut unexpected_media = |_| panic!("Basic Title must not request media decode");

    let PreviewTimelineResolution::Ready(resolved) = resolve_preview_timeline(
        &sequence,
        &[],
        0,
        Resolution { width: 320, height: 180 },
        PreviewResolutionScale::Full,
        color_context(&sequence),
        &mut unexpected_media,
        &mut title_frame,
    ) else {
        panic!("Basic Title must resolve");
    };
    let [ResolvedPreviewElement::Media { frame, .. }] = resolved.plan.elements.as_slice() else {
        panic!("Basic Title must lower to the shared source path");
    };
    let working = frame.working_frame().expect("working title");
    assert_eq!(
        working.frame.descriptor().alpha,
        mondrian_renderer::ColorFrameAlpha::StraightCoverage
    );
    assert!(working.frame.rgba_f32().data.iter().any(|pixel| pixel[3] > 0.0));
    assert_eq!(frame.decode_execution().media_layers, 0);
}

#[test]
#[ignore = "real GPU Preview decorated Basic Title parity; run independently"]
fn decorated_basic_title_matches_cpu_through_production_preview() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    assert_title_matches_cpu_through_production_preview(BasicTitleContentKind::Text);
}

#[test]
#[ignore = "real GPU Preview Timecode Title parity; run independently"]
fn timecode_title_matches_cpu_through_production_preview() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    assert_title_matches_cpu_through_production_preview(BasicTitleContentKind::Timecode);
}

#[test]
#[ignore = "real GPU Preview Numbers Title parity; run independently"]
fn numbers_title_matches_cpu_through_production_preview() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    assert_title_matches_cpu_through_production_preview(BasicTitleContentKind::Numbers);
}

#[test]
#[ignore = "real GPU Preview Clip Info Title parity; run independently"]
fn clip_info_title_matches_cpu_through_production_preview() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    assert_title_matches_cpu_through_production_preview(BasicTitleContentKind::ClipInfo);
}

#[test]
#[ignore = "real GPU Preview metadata burn-in parity; run independently"]
fn metadata_burn_in_matches_cpu_through_production_preview() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    assert_title_matches_cpu_through_production_preview(BasicTitleContentKind::MetadataBurnIn);
}

fn assert_title_matches_cpu_through_production_preview(title_kind: BasicTitleContentKind) {
    use mondrian_core::automation::{PropertyHost, PropertyMutation, PropertyValue};
    use mondrian_core::timeline_data::EditorialSourceIdentity;
    use mondrian_core::{
        AudioSourceComponentId, AudioSourceTimecode, BasicTitle, SmpteCountingMode,
        SmpteTimecodeReference, TitleAssetNames, TitleTimecode, TitleTimecodeSource,
        VisualSourceReference,
    };
    use mondrian_timeline::clip::Transform2D;

    ensure_mondrian_default_ocio_loaded().unwrap();
    let timecode = title_kind == BasicTitleContentKind::Timecode;
    let raster = Resolution { width: 192, height: 108 };
    let mut sequence = solid_sequence("Decorated title Preview", Color::BLACK);
    sequence.settings.resolution = raster;
    if timecode {
        sequence.settings.frame_rate = mondrian_core::Rational::FPS_2997;
    }
    let kind = mondrian_effects::EffectType::Ramp;
    let mut ramp = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
    for (key, point) in [("start", [0.0_f32, 0.0]), ("end", [192.0, 0.0])] {
        ramp.set_static_value_by_parameter(
            &kind.parameter_id(key).unwrap(),
            PropertyValue::Vec2(point.into()),
        )
        .unwrap();
    }
    sequence.video_tracks[0].clips[0].add_effect_node(ramp);
    let font = mondrian_core::default_basic_title_font_family();
    let duration = tt(24, sequence.time_base());
    if title_kind == BasicTitleContentKind::ClipInfo {
        let cut = tt(1, sequence.time_base());
        let track = &mut sequence.video_tracks[0];
        let left = &mut track.clips[0];
        let mut right = left.clone();
        right.fork_visual_placement_identities();
        right.position = cut;
        right.duration = duration.checked_sub(cut).unwrap();
        right.label = Some("B".to_owned());
        left.duration = cut;
        left.label = Some("A".to_owned());
        track.add_clip(right).unwrap();
    }
    let mut title = if timecode {
        let mut media = Clip::new(AssetId::new(), TimelineTime::ZERO, duration).unwrap();
        let media_id = media.id;
        let reference = SmpteTimecodeReference::new(
            sequence.settings.frame_rate,
            SmpteCountingMode::DropFrame,
            1800,
        )
        .unwrap();
        media.media_interpretation_mut().unwrap().editorial_source =
            Some(EditorialSourceIdentity::new(None, Some(reference), None).unwrap());
        sequence.add_video_track();
        sequence.video_tracks.last_mut().unwrap().add_clip(media).unwrap();
        Clip::new_timecode_title(
            TitleTimecode {
                source: TitleTimecodeSource::Media {
                    reference: VisualSourceReference::Clip {
                        clip_id: media_id,
                        retime: Default::default(),
                    },
                },
                position: [20.25, 29.5],
                ..TitleTimecode::default()
            },
            font,
            TimelineTime::ZERO,
            duration,
        )
    } else if title_kind == BasicTitleContentKind::Numbers {
        Clip::new_numbers_title(font, TimelineTime::ZERO, duration)
    } else if title_kind == BasicTitleContentKind::ClipInfo {
        Clip::new_clip_info_title(font, TimelineTime::ZERO, duration)
    } else if title_kind == BasicTitleContentKind::MetadataBurnIn {
        Clip::new_metadata_burn_in_title(font, TimelineTime::ZERO, duration)
    } else {
        Clip::new_basic_title("Mondrian\nTitle", font, TimelineTime::ZERO, duration)
    }
    .unwrap();
    let mut title_assets = mondrian_core::TitleAssetMetadata::new();
    if title_kind == BasicTitleContentKind::MetadataBurnIn {
        let [first, second, ..] = mondrian_core::TITLE_METADATA_LINE_PATHS;
        let asset_id = AssetId::new();
        let track = sequence.audio_tracks[0].id;
        let component = AudioSourceComponentId::primary();
        sequence
            .add_media_audio_clip(
                track,
                Clip::new(asset_id, TimelineTime::ZERO, duration).unwrap(),
                component,
            )
            .unwrap();
        let mut names = TitleAssetNames::from_source(None, std::path::Path::new("recording.wav"));
        names.sound_timecodes.insert(
            component,
            AudioSourceTimecode::from_sample_count(
                172_801_440,
                48_000,
                Some((Rational::FPS_2997, SmpteCountingMode::DropFrame)),
            )
            .unwrap(),
        );
        title_assets.insert(asset_id, names);
        for (path, value) in [
            (first.position, PropertyValue::Vec2([0.42, 0.20].into())),
            (second.enabled, PropertyValue::Bool(true)),
            (second.field, PropertyValue::Enum("sound_timecode".into())),
            (second.track, PropertyValue::Text(track.to_string())),
            (second.position, PropertyValue::Vec2([0.52, 0.35].into())),
        ] {
            title
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: path.to_owned(),
                    value,
                })
                .unwrap();
        }
    }
    if title_kind == BasicTitleContentKind::ClipInfo {
        title
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: BasicTitle::CLIP_INFO_POSITION_PATH.to_owned(),
                value: PropertyValue::Vec2([0.5, 0.35].into()),
            })
            .unwrap();
    }
    if timecode {
        title
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: BasicTitle::TIMECODE_COMPOSITE_ORIGINAL_PATH.to_owned(),
                value: PropertyValue::Bool(false),
            })
            .unwrap();
    }
    for (path, value) in [
        (BasicTitle::FONT_SIZE_PATH, PropertyValue::Float(30.0)),
        (BasicTitle::STROKE_WIDTH_PATH, PropertyValue::Float(3.0)),
        (
            BasicTitle::STROKE_COLOR_PATH,
            PropertyValue::Color(Color::from_rgba8(240, 15, 50, 160)),
        ),
        (BasicTitle::SHADOW_DISTANCE_PATH, PropertyValue::Float(10.0)),
        (BasicTitle::SHADOW_ANGLE_PATH, PropertyValue::Float(211.0)),
        (BasicTitle::SHADOW_SOFTNESS_PATH, PropertyValue::Float(5.0)),
        (
            BasicTitle::SHADOW_COLOR_PATH,
            PropertyValue::Color(Color::from_rgba8(15, 40, 200, 180)),
        ),
        (
            BasicTitle::BACKGROUND_COLOR_PATH,
            PropertyValue::Color(Color::from_rgba8(20, 150, 80, 170)),
        ),
        (
            BasicTitle::BACKGROUND_OPACITY_PATH,
            PropertyValue::Float(0.45),
        ),
        (BasicTitle::OPACITY_PATH, PropertyValue::Float(0.73)),
        (Transform2D::OPACITY_PATH, PropertyValue::Float(0.82)),
    ] {
        title
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: path.to_owned(),
                value,
            })
            .unwrap();
    }
    title.transform.set_position([3.5, -2.25].into());
    title.transform.set_scale([0.91, 0.88].into());
    let kind = mondrian_effects::EffectType::BasicCorrection;
    let mut correction = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
    correction
        .set_static_value_by_parameter(
            &kind.parameter_id("master_exposure").unwrap(),
            PropertyValue::Float(0.2),
        )
        .unwrap();
    title.add_effect_node(correction);
    sequence.video_tracks[1].add_clip(title).unwrap();

    let mut rasterizer = mondrian_renderer::BasicTitleRasterizer::new();
    let PreviewTimelineResolution::Ready(resolved) = resolve_preview_timeline_with_graph(
        PreviewTimelineFrameRequest::new(
            &sequence,
            &[],
            i64::from(title_kind != BasicTitleContentKind::Text),
            raster,
            PreviewResolutionScale::Full,
            color_context(&sequence),
        )
        .with_title_assets(Some(Arc::new(title_assets))),
        PreviewTimelineSourceAdapters::new(
            &mut |_| panic!("generated sources need no media decode"),
            &mut |request: PreviewTimelineTitleRequest| {
                assert_eq!(request.title.appearance.shadow_angle, 211.0);
                match title_kind {
                    BasicTitleContentKind::Text => {}
                    BasicTitleContentKind::Timecode => {
                        assert_eq!(request.title.text, "00:01:00;03")
                    }
                    BasicTitleContentKind::Numbers => assert_eq!(request.title.text, "1"),
                    BasicTitleContentKind::ClipInfo => assert_eq!(request.title.text, "B"),
                    BasicTitleContentKind::MetadataBurnIn => {
                        let lines = &request.title.positioned_lines;
                        assert_eq!(lines.len(), 2);
                        assert_eq!(lines[0].text, "00:00:00:01");
                        assert_eq!(lines[1].text, "01:00:00;02");
                    }
                }
                PreviewTimelineTitleFrame::Ready(
                    rasterizer
                        .rasterize(
                            &request.title,
                            request.author_resolution,
                            request.title_safe_margin,
                            request.target_resolution,
                            request.working_color_space,
                            request.sample_aspect_ratio,
                        )
                        .unwrap(),
                )
            },
        ),
        PreviewTimelineGraph {
            programs: &RefCell::new(PreparedVisualProgramCache::default()),
            scratch: &RefCell::new(TimelineCompositeScratch::default()),
            dependency_observer: None,
            generation: 0,
            cancellation: &ExecutionCancellationToken::new(),
            author_snapshot: None,
            heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
        },
        None,
    ) else {
        panic!("decorated title did not enter the Preview plan");
    };
    assert_preview_plan_matches_gpu(
        resolved.plan,
        sequence.id,
        raster,
        2,
        &format!("{title_kind:?} title"),
    );
}

fn ordinary_preview_gpu_layers(
    plan: &ResolvedPreviewPlan,
    raster: Resolution,
    label: &str,
) -> Vec<mondrian_renderer::ViewerGpuExecutionLayer> {
    use crate::app::preview_viewer_plan::{
        prepare_gpu_composite_layers_with_heterogeneous_effects, PreparedPreviewViewerGpuLayers,
    };
    use mondrian_renderer::HeterogeneousCpuPrefixBatchGrant;
    let working = plan.color_context.working_color_space();
    let mut bindings = Vec::new();
    for element in &plan.elements {
        collect_auxiliary_bindings(element, &mut bindings);
    }
    let mut scratch = TimelineCompositeScratch::default();
    scratch.set_spatial_chain_preference(mondrian_renderer::SpatialChainPreference::ForceGpu);
    let registered = crate::app::preview_auxiliary::prepare_auxiliary_rasters(
        &bindings,
        &mut scratch,
        &mut mondrian_effects::EffectProcessorControl::uncancelled(),
        &mut Vec::new(),
        &mut RenderColorStageDiagnostics::default(),
    )
    .unwrap();
    let PreparedPreviewViewerGpuLayers::Ordinary { layers } =
        prepare_gpu_composite_layers_with_heterogeneous_effects(
            &plan.elements,
            working,
            plan.sampling,
            &mut scratch,
            HeterogeneousCpuPrefixBatchGrant::new(
                Default::default(),
                EffectGraphExecutionBudget::new(0, 0, 0, 0, 0),
                0,
                0,
            ),
            &registered,
            EffectFrameExtent::new(raster.width, raster.height),
        )
        .unwrap()
    else {
        panic!("{label} must use ordinary GPU layers");
    };
    layers
}

fn assert_preview_plan_matches_gpu(
    plan: ResolvedPreviewPlan,
    sequence_id: SequenceId,
    raster: Resolution,
    expected_layers: usize,
    label: &str,
) {
    use crate::app::preview_cpu_execution::output_boundary_from_color_context;
    use mondrian_renderer::{
        color::ProgramOutputModule, GpuColorFrameReadback, GpuColorFrameReadbackPlan, GpuContext,
        RenderCpuColorExecutionSession, RenderMonitorAdaptation, ViewerGpuExecutionRequest,
        ViewerGpuExecutionRuntime, ViewerGpuOutputPrecision, ViewerSourceRect,
    };
    let cpu = composite_resolved_preview_working(
        raster.width,
        raster.height,
        &plan.elements,
        &plan.color_context,
        plan.sampling,
        &mut TimelineCompositeScratch::default(),
        &mut mondrian_effects::EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    let boundary = output_boundary_from_color_context(&plan.color_context).unwrap();
    let expected = ProgramOutputModule::execute_cpu_rgba8(
        &cpu.frame,
        &boundary,
        &mut RenderCpuColorExecutionSession::new(0),
    )
    .unwrap()
    .rgba;
    assert!(expected.chunks_exact(4).any(|pixel| pixel[0].abs_diff(pixel[1]) > 8));
    let working = plan.color_context.working_color_space();
    let layers = ordinary_preview_gpu_layers(&plan, raster, label);
    assert_eq!(layers.len(), expected_layers);
    let adaptation = RenderMonitorAdaptation::new(
        boundary.output_color_space(),
        boundary.output_color_space(),
        plan.color_context.engine().clone(),
    )
    .unwrap();
    let gpu = pollster::block_on(GpuContext::new()).expect("real Preview GPU adapter");
    eprintln!("{label} Preview adapter: {:?}", gpu.adapter.get_info());
    let mut runtime =
        ViewerGpuExecutionRuntime::new(&gpu.adapter, &gpu.device, &gpu.queue).unwrap();
    let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let mut record = runtime
        .record(
            &gpu.device,
            &gpu.queue,
            &mut encoder,
            ViewerGpuExecutionRequest {
                sequence_id,
                timeline_frame: 0,
                width: raster.width,
                height: raster.height,
                working_color_space: working,
                layers: &layers,
                heterogeneous_inputs: Vec::new(),
                program_output_boundary: &boundary,
                monitor_adaptation: &adaptation,
                source_rect: ViewerSourceRect::FULL,
                output_width: raster.width,
                output_height: raster.height,
                output_precision: ViewerGpuOutputPrecision::Encoded8,
                display_calibration: None,
                presentation_backdrop: None,
                program_scopes: None,
                signal_monitoring: None,
            },
        )
        .unwrap();
    assert_eq!(record.compositing_diagnostics.gpu_with_upload_composites, 1);
    assert_eq!(record.compositing_diagnostics.cpu_fallback_composites, 0);
    assert!(record.fallback_reasons.is_empty());
    assert_eq!(record.output.id(), record.program_output.id());
    let readback_plan = GpuColorFrameReadbackPlan::encoded_rgba8(record.output.clone()).unwrap();
    let presentation = runtime.take_presentation_output(&mut record).unwrap();
    let readback = GpuColorFrameReadback::record_presentation_copy(
        &gpu.device,
        &mut encoder,
        &readback_plan,
        &presentation,
    )
    .unwrap();
    let submission = gpu.queue.submit([encoder.finish()]);
    let _submitted = record.assert_adapter_submission(submission.clone());
    let (send, receive) = std::sync::mpsc::channel();
    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, move |result| {
        send.send(result).unwrap()
    });
    gpu.device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(std::time::Duration::from_secs(15)),
        })
        .unwrap();
    receive.recv_timeout(std::time::Duration::from_secs(15)).unwrap().unwrap();
    let mapped = slice.get_mapped_range().unwrap();
    let actual = readback_plan.unpack_mapped_rgba8(&mapped).unwrap();
    assert_eq!(expected.len(), actual.rgba().len());
    let max_error = expected
        .iter()
        .zip(actual.rgba())
        .map(|(cpu, gpu)| cpu.abs_diff(*gpu))
        .max()
        .unwrap();
    eprintln!("{label} Preview maximum error: {max_error} RGBA8 steps");
    assert!(max_error <= 1);
}

#[test]
fn nested_sequence_propagates_non_reusable_inner_execution_semantics() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    ensure_mondrian_default_ocio_loaded().expect("default OCIO");
    let target = Resolution { width: 1, height: 1 };
    let asset_id = AssetId::new();
    let mut child = Sequence::new("nested-cache-policy-child");
    child.settings.resolution = target;
    let child_time_base = child.time_base();
    child.video_tracks[0]
        .add_clip(
            Clip::new(asset_id, TimelineTime::ZERO, tt(24, child_time_base)).expect("child media"),
        )
        .expect("insert child media");

    let mut root = Sequence::new("nested-cache-policy-root");
    root.settings.resolution = target;
    let root_time_base = root.time_base();
    root.video_tracks[0]
        .add_clip(
            Clip::new_nested_sequence(child.id, TimelineTime::ZERO, tt(24, root_time_base), None)
                .expect("nested placement"),
        )
        .expect("insert nested placement");

    let mut media_frame = |request: PreviewTimelineMediaRequest| {
        assert_eq!(request.asset_id, asset_id);
        let mut identity =
            PreviewSemanticIdentityBuilder::new(b"mondrian.preview.test-nested-source.v1");
        std::hash::Hash::hash(&request.asset_id, &mut identity);
        std::hash::Hash::hash(&request.source_sample, &mut identity);
        PreviewTimelineMediaFrame::Ready(
            MediaPreviewFrame::from_working(
                CpuColorFrame::working(mondrian_core::WorkingRgbaF32Frame {
                    sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                    alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                    width: request.target_resolution.width,
                    height: request.target_resolution.height,
                    data: vec![[0.25, 0.5, 0.75, 1.0]],
                    color_space: request.input_color.working_color_space,
                }),
                request.target_resolution,
                identity.finish_identity(),
                mondrian_playback::FramePresentationQuality::Ready,
                super::super::preview_execution::PreviewDecodeExecutionSummary::default(),
            )
            .with_cross_call_reuse(false),
        )
    };
    let PreviewTimelineResolution::Ready(resolved) = resolve_preview_timeline(
        &root,
        std::slice::from_ref(&child),
        0,
        target,
        PreviewResolutionScale::Full,
        color_context(&root),
        &mut media_frame,
        &mut |_| panic!("media-only nesting must not request titles"),
    ) else {
        panic!("nested Preview must resolve");
    };
    let [ResolvedPreviewElement::Media { frame, .. }] = resolved.plan.elements.as_slice() else {
        panic!("nested Sequence must lower to one resolved media layer");
    };

    assert!(
        !frame.permits_cross_call_reuse() && !resolved.plan.cache_reusable,
        "a nested stateful/uncacheable dependency must prevent outer Viewer reuse"
    );
    assert!(resolved.plan.render_cache_identity.is_none());
}

#[test]
fn nested_child_source_change_rotates_root_render_cache_identity() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    ensure_mondrian_default_ocio_loaded().expect("default OCIO");
    let target = Resolution { width: 1, height: 1 };
    let asset_id = AssetId::new();
    let mut child = Sequence::new("nested-identity-child");
    child.settings.resolution = target;
    let child_time_base = child.time_base();
    child.video_tracks[0]
        .add_clip(
            Clip::new(asset_id, TimelineTime::ZERO, tt(24, child_time_base)).expect("child media"),
        )
        .expect("insert child media");

    let mut root = Sequence::new("nested-identity-root");
    root.settings.resolution = target;
    let root_time_base = root.time_base();
    root.video_tracks[0]
        .add_clip(
            Clip::new_nested_sequence(child.id, TimelineTime::ZERO, tt(24, root_time_base), None)
                .expect("nested placement"),
        )
        .expect("insert nested placement");

    let resolve = |salt: u64| {
        let mut media_frame = |request: PreviewTimelineMediaRequest| {
            let mut identity =
                PreviewSemanticIdentityBuilder::new(b"mondrian.preview.test-nested-identity.v1");
            std::hash::Hash::hash(&request.asset_id, &mut identity);
            std::hash::Hasher::write_u64(&mut identity, salt);
            PreviewTimelineMediaFrame::Ready(MediaPreviewFrame::from_working(
                CpuColorFrame::working(mondrian_core::WorkingRgbaF32Frame {
                    sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                    alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                    width: 1,
                    height: 1,
                    data: vec![[0.25, 0.5, 0.75, 1.0]],
                    color_space: request.input_color.working_color_space,
                }),
                target,
                identity.finish_identity(),
                FramePresentationQuality::Ready,
                PreviewDecodeExecutionSummary::default(),
            ))
        };
        let result = resolve_preview_timeline(
            &root,
            std::slice::from_ref(&child),
            0,
            target,
            PreviewResolutionScale::Full,
            color_context(&root),
            &mut media_frame,
            &mut |_| panic!("media-only nesting must not request titles"),
        );
        let PreviewTimelineResolution::Ready(result) = result else {
            panic!("nested Preview must resolve");
        };
        result.plan.render_cache_identity.expect("reusable identity")
    };

    assert_ne!(resolve(1), resolve(2));
}

#[test]
fn preview_materializer_has_no_raw_sequence_relookup_seam() {
    let source = include_str!("../preview_timeline_execution.rs");
    let context = source
        .split("struct PreviewTimelineExecutionAdapter")
        .nth(1)
        .and_then(|suffix| suffix.split("fn prepared_visual_node").next())
        .expect("Preview materialization context source");

    assert!(!context.contains("Sequence"));
    assert!(!context.contains("root_sequence"));
    assert!(!context.contains("sequences:"));
    assert!(!source.contains("fn sequence_by_id"));
    assert!(!source.contains(".settings.resolution"));
    assert!(!source.contains(".settings.preview.resolution_scale"));
    assert!(!source.contains(".settings.title_safe_margin"));
}

pub(crate) fn unit_scale_test_effect() -> mondrian_effects::EffectNode {
    use mondrian_effects::*;
    #[derive(Debug)]
    struct UnitFactory;
    #[derive(Debug)]
    struct UnitInstance;
    impl EffectFloatProcessorFactory for UnitFactory {
        fn image_scale_requirement(&self) -> EffectImageScaleRequirement {
            EffectImageScaleRequirement::Unit
        }
        fn alpha_contract(&self) -> EffectAlphaContract {
            EffectAlphaContract::STRAIGHT_COVERAGE
        }
        fn feedback_budget_bytes(&self) -> usize {
            0
        }
        fn storage(
            &self,
            _: EffectFloatProcessorSizing,
        ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
            EffectFloatProcessorStorage::new(0, 0)
        }
        fn prepare(
            &self,
            _: EffectFloatProcessorPreparation,
            _: &mut EffectProcessorControl<'_>,
        ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
            Ok(Box::new(UnitInstance))
        }
    }
    impl EffectFloatProcessorInstance for UnitInstance {
        fn process(
            &mut self,
            frame: &mut EffectFloatFrame,
            _: &serde_json::Value,
            _: i64,
            _: &mut EffectProcessorControl<'_>,
            _resources: &mut mondrian_effects::EffectProcessorResources<'_>,
        ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
            assert!(
                frame.sampling().is_unit_scale(),
                "a Unit provider must receive the complete source density"
            );
            for pixel in frame.pixels_mut() {
                pixel[0] *= 2.0;
            }
            Ok(None)
        }
    }
    let key = format!("test.preview.unit-media.{}", AssetId::new());
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Unit source grid",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_custom_float_processor_factory(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            EffectCachePolicy::Deterministic,
            Arc::new(UnitFactory),
        ),
    )
    .unwrap();
    instantiate_effect_node(EffectType::External(key)).unwrap()
}

#[test]
fn original_unit_temporal_graph_preserves_native_domain_and_refuses_reduced_sampling() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut sequence = Sequence::new("Unit temporal source domain");
    let tb = sequence.time_base();
    let mut clip = Clip::new(AssetId::new(), tt(0, tb), tt(24, tb)).unwrap();
    clip.add_effect_node(unit_scale_test_effect());
    clip.add_effect_node(temporal_blend_effect(TimelineTime::new(1, 24).unwrap()));
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let demands = collect_preview_timeline_media_demands(
        &sequence,
        &[],
        4,
        Resolution { width: 3, height: 2 },
        PreviewResolutionScale::Quarter,
        color_context(&sequence),
    );
    let demands =
        demands.expect("Unit Media requests its original source instead of the output grid");
    assert_eq!(demands.len(), 2);
    assert!(demands.iter().all(|request| request.cpu_working_required
        && request.image_scale_requirement == mondrian_effects::EffectImageScaleRequirement::Unit));
    for reduced in [false, true] {
        let mut calls = 0;
        let outcome = resolve_preview_timeline(
            &sequence,
            &[],
            4,
            Resolution { width: 3, height: 2 },
            PreviewResolutionScale::Quarter,
            color_context(&sequence),
            &mut |request: PreviewTimelineMediaRequest| {
                calls += 1;
                assert!(request.cpu_working_required);
                assert_eq!(
                    request.image_scale_requirement,
                    mondrian_effects::EffectImageScaleRequirement::Unit
                );
                let extent = if reduced {
                    Resolution { width: 1, height: 2 }
                } else {
                    Resolution { width: 3, height: 5 }
                };
                let sampling = mondrian_core::ImageSampling::new(
                    mondrian_core::SampleAspectRatio::SQUARE,
                    [
                        Rational::new(extent.width as i64, 3),
                        Rational::new(extent.height as i64, 5),
                    ],
                )
                .unwrap();
                let mut identity =
                    PreviewSemanticIdentityBuilder::new(b"test.unit.temporal-source-domain.v1");
                std::hash::Hash::hash(&request.asset_id, &mut identity);
                std::hash::Hash::hash(&request.source_sample, &mut identity);
                std::hash::Hash::hash(&reduced, &mut identity);
                PreviewTimelineMediaFrame::Ready(MediaPreviewFrame::from_working(
                    CpuColorFrame::working(WorkingRgbaF32Frame {
                        sampling,
                        alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                        width: extent.width,
                        height: extent.height,
                        data: vec![[0.25, 0.0, 0.0, 1.0]; (extent.width * extent.height) as usize],
                        color_space: request.input_color.working_color_space,
                    }),
                    Resolution { width: 3, height: 5 },
                    identity.finish_identity(),
                    FramePresentationQuality::Ready,
                    PreviewDecodeExecutionSummary::default(),
                ))
            },
            &mut |_| panic!("no title"),
        );
        assert_eq!(
            calls, 2,
            "complete source discovery precedes image-domain admission"
        );
        if reduced {
            let PreviewTimelineResolution::Unavailable { reason } = outcome else {
                panic!("Unit requirement must reject a reduced source before DSP")
            };
            assert!(
                reason.detail().contains("requires unit-scale source sampling"),
                "{reason}"
            );
        } else {
            let PreviewTimelineResolution::Ready(ready) = outcome else {
                panic!("actual original-source domain must render independently of the viewport")
            };
            let [ResolvedPreviewElement::Media { frame, .. }] = ready.plan.elements.as_slice()
            else {
                panic!("temporal Media")
            };
            let working = frame.working_frame().unwrap().frame;
            let pixels = working.rgba_f32();
            assert_eq!((pixels.width, pixels.height), (3, 5));
            assert!(pixels.sampling.is_unit_scale());
            assert_eq!(pixels.data, vec![[0.5, 0.0, 0.0, 1.0]; 15]);
        }
    }
}

#[test]
fn unit_and_any_clip_demands_keep_independent_source_requirements() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut sequence = Sequence::new("independent Clip grids");
    let tb = sequence.time_base();
    let mut unit = Clip::new(AssetId::new(), tt(0, tb), tt(24, tb)).unwrap();
    unit.add_effect_node(unit_scale_test_effect());
    let any = Clip::new(AssetId::new(), tt(24, tb), tt(24, tb)).unwrap();
    sequence.video_tracks[0].add_clip(unit).unwrap();
    sequence.video_tracks[0].add_clip(any).unwrap();
    let target = Resolution { width: 3, height: 2 };
    for frame in [0, 1, 24, 25] {
        let requests = collect_preview_timeline_media_demands(
            &sequence,
            &[],
            frame,
            target,
            PreviewResolutionScale::Quarter,
            color_context(&sequence),
        )
        .unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].target_resolution, target,
            "source requirement must not resize canvas"
        );
        assert_eq!(
            requests[0].image_scale_requirement,
            if frame < 24 {
                mondrian_effects::EffectImageScaleRequirement::Unit
            } else {
                mondrian_effects::EffectImageScaleRequirement::Any
            }
        );
        if frame < 24 {
            assert!(requests[0].cpu_working_required);
        }
    }
}

#[test]
fn full_odd_media_effect_and_mask_execute_before_small_canvas_spatial_join() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    use mondrian_effects::{MaskComponent, MaskEvaluation, MaskShape};
    use mondrian_media::{
        DecodedVideoRangeContract, PreviewDecodeAccessMode, PreviewDecodeOutcome,
        PreviewDecodeRequest, PreviewDecodeSessionContext, PreviewSourceColorContract,
    };
    ensure_mondrian_default_ocio_loaded().unwrap();
    let engine = mondrian_core::ColorEngine::Aces {
        preset: mondrian_core::AcesConfigPreset::StudioV4Aces2Ocio25,
    };
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("odd-full.ppm");
    let mut ppm = b"P6\n7 5\n255\n".to_vec();
    for _y in 0..5 {
        for x in 0..7 {
            ppm.extend_from_slice(if x == 3 { &[255, 0, 0] } else { &[0, 0, 0] });
        }
    }
    std::fs::write(&path, ppm).unwrap();
    let mut decoder = PreviewDecodeSessionContext::new();
    let decoded = decoder
        .decode_cancellable(
            PreviewDecodeRequest::new(
                &path,
                mondrian_core::SourceSampleTarget::covering(TimelineTime::ZERO),
                PreviewDecodeAccessMode::RandomAccessStillFrame,
                PreviewSourceColorContract::new(
                    ColorSpace::Rec709,
                    DecodedVideoRangeContract::OverrideFull,
                ),
            )
            .with_max_size(Some(7), Some(5)),
            || false,
        )
        .unwrap();
    let PreviewDecodeOutcome::Frame(decoded) = decoded else {
        panic!("PPM Full decode must retain CPU RGBA samples")
    };
    assert_eq!(
        (decoded.width, decoded.height),
        (7, 5),
        "Full must preserve odd source raster"
    );
    let geometry =
        mondrian_core::ResolvedPictureGeometry::square(Resolution { width: 7, height: 5 }).unwrap();
    let sampling = geometry
        .image_sampling(Resolution { width: decoded.width, height: decoded.height })
        .unwrap();
    assert!(sampling.is_unit_scale());
    let prepared = mondrian_renderer::prepare_decoded_cpu_source_frame(
        decoded,
        AlphaInterpretation::Straight,
        mondrian_renderer::RenderInputTransform::to_working(
            mondrian_core::WorkingColorSpace::LinearRec709,
            false,
            engine.clone(),
        ),
        sampling,
    )
    .unwrap();
    let mut colors = mondrian_renderer::RenderCpuColorExecutionSession::default();
    let working = prepared.execute_cpu_with_session(&mut colors).unwrap().frame;
    assert_eq!(working.rgba_f32().sampling, sampling);
    let media = MediaPreviewFrame::from_working(
        working,
        Resolution { width: 7, height: 5 },
        PreviewSemanticIdentity::from_complete_fingerprint([71; 32]),
        FramePresentationQuality::Ready,
        PreviewDecodeExecutionSummary::default(),
    )
    .with_picture_geometry(geometry);
    let mut sequence = Sequence::new("Full effects before downscale");
    sequence.settings.resolution = Resolution { width: 7, height: 5 };
    sequence.settings.color.working_color_space = mondrian_core::WorkingColorSpace::LinearRec709;
    let tb = sequence.time_base();
    let mut clip = Clip::new(AssetId::new(), tt(0, tb), tt(24, tb)).unwrap();
    clip.add_effect_node(unit_scale_test_effect());
    clip.masks.push(MaskComponent::new(
        "half coverage".to_owned(),
        MaskEvaluation {
            shape: MaskShape::Rectangle {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
                corner_radius: 0.0,
            },
            opacity: 0.5,
            ..Default::default()
        },
    ));
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let target = Resolution { width: 3, height: 2 };
    let result = resolve_preview_timeline(
        &sequence,
        &[],
        0,
        target,
        PreviewResolutionScale::Quarter,
        sequence
            .settings
            .root_program_color_context(&mondrian_core::ProjectColorEnvironment::new(engine))
            .unwrap(),
        &mut |request| {
            assert_eq!(
                request.image_scale_requirement,
                mondrian_effects::EffectImageScaleRequirement::Unit
            );
            PreviewTimelineMediaFrame::Ready(media.clone())
        },
        &mut |_| panic!("media only"),
    );
    let PreviewTimelineResolution::Ready(result) = result else {
        panic!("full source must fit existing small-canvas CPU route")
    };
    let output = composite_resolved_preview_working(
        3,
        2,
        &result.plan.elements,
        &result.plan.color_context,
        result.plan.sampling,
        &mut TimelineCompositeScratch::default(),
        &mut mondrian_effects::EffectProcessorControl::uncancelled(),
    )
    .unwrap();
    // Clip Masks are Power Windows: half coverage mixes the doubled grade
    // with original RGB, while preserving opaque source alpha.
    let expected = [
        [0., 0., 0., 1.],
        [1.5, 0., 0., 1.],
        [0., 0., 0., 1.],
        [0., 0., 0., 1.],
        [1.5, 0., 0., 1.],
        [0., 0., 0., 1.],
    ];
    assert_eq!(output.frame.rgba_f32().sampling, result.plan.sampling);
    assert_eq!(output.frame.rgba_f32().data.len(), 6);
    assert!(matches!(
        result.plan.elements.as_slice(),
        [ResolvedPreviewElement::Media { prepared_effect_route: None, .. }]
    ));
    for (actual, expected) in output.frame.rgba_f32().data.iter().zip(expected) {
        for (actual, expected) in actual.iter().zip(expected) {
            assert!(
                (*actual - expected).abs() < 2.0e-5,
                "literal source→effect→mask→spatial pixel: {actual} vs {expected}"
            );
        }
    }
    decoder.clear();
}

#[test]
fn disabled_unit_provider_keeps_any_media_demand() {
    let _registry = mondrian_effects::effect::isolated_effect_registry();
    let mut sequence = Sequence::new("disabled Unit");
    let tb = sequence.time_base();
    let mut clip = Clip::new(AssetId::new(), tt(0, tb), tt(24, tb)).unwrap();
    let mut disabled = unit_scale_test_effect();
    disabled.is_enabled = false;
    clip.add_effect_node(disabled);
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let requests = collect_preview_timeline_media_demands(
        &sequence,
        &[],
        0,
        Resolution { width: 3, height: 2 },
        PreviewResolutionScale::Quarter,
        color_context(&sequence),
    )
    .unwrap();
    assert_eq!(
        requests[0].image_scale_requirement,
        mondrian_effects::EffectImageScaleRequirement::Any
    );
}
