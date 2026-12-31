use super::*;
use crate::{CpuColorFrame, TimelineCompositeScratch, TimelineEffectColorRuntime};
use mondrian_core::timeline_data::TimelineClipEndpointContext;
use mondrian_core::{
    AssetId, ColorEngine, ColorFrameAlpha, FramePosition, ImageSampling, SourceSampleTarget,
    TimeScale, TimelineTime, WorkingColorSpace, WorkingRgbaF32Frame,
};
use mondrian_effects::clean_plate::{CleanPlateSampling, CLEAN_PLATE_MAX_REFERENCES};
use mondrian_effects::{
    EffectFrameExtent, EffectNode, EffectNodeExt, EffectProcessorControl, EffectType,
    IDENTITY_AFFINE,
};
use mondrian_timeline::{Clip, Sequence};

mod occlusion;

const WORKING: WorkingColorSpace = WorkingColorSpace::LinearRec709;
static ENGINE: ColorEngine = ColorEngine::mondrian_standard();

fn time(frame: i64, grid: Rational) -> TimelineTime {
    TimelineTime::from_frame_position(FramePosition::new(frame, grid)).unwrap()
}

fn prepared_reverse_clip() -> (PreparedVisualProgram, TimelineClipExecutionRef, AssetId) {
    prepared_reverse_clip_at(100)
}

fn prepared_reverse_clip_at(
    source_frame: i64,
) -> (PreparedVisualProgram, TimelineClipExecutionRef, AssetId) {
    prepared_reverse_clip_with_length(source_frame, 3)
}

fn prepared_reverse_clip_with_length(
    source_frame: i64,
    duration: i64,
) -> (PreparedVisualProgram, TimelineClipExecutionRef, AssetId) {
    let (sequence, placement, asset) = reverse_clip_snapshot(source_frame, duration, 40);
    (
        PreparedVisualProgram::prepare(&sequence).unwrap(),
        placement,
        asset,
    )
}

fn reverse_clip_snapshot(
    source_frame: i64,
    duration: i64,
    position_quarters: i64,
) -> (Sequence, TimelineClipExecutionRef, AssetId) {
    let mut sequence = Sequence::new("Clean Plate capture");
    let grid = sequence.time_base();
    let quarter = Rational::new(grid.num, grid.den * 4);
    let asset = AssetId::new();
    let mut clip = Clip::new(
        asset,
        time(position_quarters, quarter),
        time(duration, grid),
    )
    .unwrap();
    clip.clip_time_in = time(13, quarter);
    clip.set_constant_source_time_map(time(source_frame, grid), TimeScale::new(-3, 2).unwrap())
        .unwrap();
    clip.add_effect_node(EffectNode::with_defaults(EffectType::Invert));
    let mut plate = EffectNode::with_defaults(EffectType::CleanPlate);
    plate
        .set_static_value_by_parameter(
            &EffectType::CleanPlate.parameter_id("alignment").unwrap(),
            mondrian_core::PropertyValue::Enum("frozen".into()),
        )
        .unwrap();
    clip.add_effect_node(plate);
    clip.add_effect_node(EffectNode::with_defaults(EffectType::Invert));
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let placement = TimelineClipExecutionRef {
        sequence_id: sequence.id,
        sequence_revision: sequence.revision,
        clip_id,
        clip_time: time(19, quarter),
        endpoint: TimelineClipEndpointContext::Ordinary,
    };
    (sequence, placement, asset)
}

#[test]
fn clean_plate_freezes_fractional_trim_and_reverse_media_source_times() {
    let (program, placement, asset) = prepared_reverse_clip();
    let grid = program.evaluation_time_base();
    let current = program.evaluate_clip_effects(placement.clip_id, placement.clip_time).unwrap();
    let stage = &current.stage_bindings()[1];
    let inputs = PreparedCleanPlateInputs::prepare(
        &program,
        placement,
        stage,
        grid,
        CLEAN_PLATE_MAX_REFERENCES,
        CleanPlateAlignment::Frozen,
    )
    .unwrap();
    let demand = PreparedCleanPlateDemand {
        program: program.key(),
        placement,
        stage: stage.clone(),
        execution_grid: grid,
        owner_range: program.schedule().clip_effect_input_author_range(placement).unwrap(),
        grade: CleanPlateGrade::new(
            CLEAN_PLATE_MAX_REFERENCES,
            CleanPlateSampling::Median,
            CleanPlateAlignmentMode::Frozen,
            0.0,
        )
        .unwrap(),
    };
    let planned = demand.reference_input_candidates(&program, 0).unwrap();
    let quarter = Rational::new(grid.num, grid.den * 4);
    let half = Rational::new(grid.num, grid.den * 2);
    assert_eq!(inputs.references().len(), 3);
    let planned = planned.collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(planned.len(), inputs.references().len());
    for (index, ((reference, input), planned)) in inputs.references().zip(planned).enumerate() {
        let index = index as i64;
        let expected_source = SourceSampleTarget::strict_predecessor(time(200 - 3 * index, half));
        assert_eq!(reference.time, time(13 + 4 * index, quarter));
        assert_eq!(reference.source_offset, [0.0; 2]);
        assert_eq!(input.sample().placement().clip_time, reference.time);
        assert_eq!(input.frame_seed(), 10 + index);
        assert_eq!(planned.origin(), input.origin());
        assert_eq!(planned.frame_seed(), input.frame_seed());
        assert_eq!(planned.sample().placement(), input.sample().placement());
        assert_eq!(
            planned.sample().source().unwrap().source_sample,
            input.sample().source().unwrap().source_sample,
        );
        assert_eq!(
            input.sample().source().unwrap().source_sample,
            expected_source
        );
        assert_eq!(
            program.sample_clip_source(placement, reference.time).unwrap(),
            expected_source
        );
        assert_eq!(input.graph().stage_bindings().len(), 1);
        assert!(
            matches!(program.schedule().clip_content(placement).unwrap(),
            mondrian_core::timeline_data::ClipContent::Media { asset_id, .. } if *asset_id == asset)
        );
    }
}

#[test]
fn clean_plate_track_is_bound_to_the_exact_entering_prefix_and_actual_grid() {
    let (program, placement, _) = prepared_reverse_clip();
    let execution_grid = program.evaluation_time_base();
    let current = program.evaluate_clip_effects(placement.clip_id, placement.clip_time).unwrap();
    let stages = current.stage_bindings();
    let grid = CleanPlateGrid {
        extent: EffectFrameExtent::new(160, 96),
        sampling: ImageSampling::UNIT_SQUARE,
        working_color_space: WORKING,
    };
    let source_identity = EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([1; 32]);
    let request = CleanPlateTrackingRequest {
        grid,
        execution_grid,
        source_identity,
        settings: mondrian_core::mask_data::MaskTrackingSettings {
            analysis_max_dimension: 160,
            max_features: 96,
            search_radius: 9,
            ..Default::default()
        },
        maximum_samples: 3,
    };
    let mut control = EffectProcessorControl::uncancelled();
    let demand = PreparedCleanPlateDemand {
        program: program.key(),
        placement,
        stage: stages[1].clone(),
        execution_grid,
        owner_range: program.schedule().clip_effect_input_author_range(placement).unwrap(),
        grade: CleanPlateGrade::new(
            2,
            CleanPlateSampling::Median,
            CleanPlateAlignmentMode::Stable,
            0.0,
        )
        .unwrap(),
    };
    assert!(matches!(
        demand.reference_input_candidates(&program, 2),
        Err(CleanPlateCaptureError::TrackingBudget { required: 3, granted: 2 }),
    ));
    assert!(matches!(
        PreparedCleanPlateTrack::analyze(
            &program,
            placement,
            &stages[1],
            CleanPlateTrackingRequest { maximum_samples: 2, ..request },
            |_, _| panic!("sample budget must be enforced before decoding"),
            &mut control,
        ),
        Err(CleanPlateCaptureError::TrackingBudget { required: 3, granted: 2 }),
    ));

    let mut visited = Vec::new();
    let track = PreparedCleanPlateTrack::analyze(
        &program,
        placement,
        &stages[1],
        request,
        |input, _| {
            assert_eq!(input.graph().stage_bindings().len(), 1);
            let shift = visited.len() as i32 * 3;
            visited.push(input.sample().placement().clip_time);
            let pixels = (0..96)
                .flat_map(|y| {
                    (0..160).map(move |x| {
                        let x = ((x - shift).rem_euclid(160) as u32).wrapping_mul(0x9e37_79b9);
                        let y = (y as u32).wrapping_mul(0x85eb_ca6b);
                        let bits = (x ^ y).wrapping_mul(0x7feb_352d);
                        let luma = f32::from((bits ^ (bits >> 15)) as u16) / 65_535.0;
                        [luma, luma, luma, 1.0]
                    })
                })
                .collect();
            Ok(capture::working_output(grid, pixels))
        },
        &mut control,
    )
    .unwrap();
    let quarter = Rational::new(execution_grid.num, execution_grid.den * 4);
    assert_eq!(
        visited,
        [time(13, quarter), time(17, quarter), time(21, quarter)]
    );
    let planned = demand
        .reference_input_candidates(&program, 3)
        .unwrap()
        .map(|input| Ok(input?.sample().placement().clip_time))
        .collect::<Result<Vec<_>, CleanPlateCaptureError>>()
        .unwrap();
    assert_eq!(planned, visited);

    let prepare = |stage, source_identity, policy| {
        PreparedCleanPlateInputs::prepare(
            &program,
            placement,
            stage,
            execution_grid,
            3,
            CleanPlateAlignment::Tracked { track: &track, source_identity, policy },
        )
    };
    assert!(matches!(
        prepare(
            &stages[1],
            EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([2; 32]),
            CleanPlateTracking::Stable,
        ),
        Err(CleanPlateCaptureError::StaleTrack),
    ));
    assert!(matches!(
        prepare(&stages[0], source_identity, CleanPlateTracking::Stable),
        Err(CleanPlateCaptureError::StaleTrack),
    ));
    let stable = prepare(&stages[1], source_identity, CleanPlateTracking::Stable).unwrap();
    let following = prepare(&stages[1], source_identity, CleanPlateTracking::Following).unwrap();
    let offset = |inputs: &PreparedCleanPlateInputs| {
        inputs.references().next().unwrap().0.source_offset[0] * 160.0
    };
    assert_eq!(stable.references().len(), 3);
    assert!(offset(&stable).abs() < 1e-12);
    assert!((offset(&following) + 4.5).abs() < 0.35);
    assert!(matches!(
        following.projections(
            CleanPlateGrid { extent: EffectFrameExtent::new(161, 96), ..grid },
            0.0
        ),
        Err(CleanPlateCaptureError::TrackingGrid),
    ));
}

#[test]
fn clean_plate_captures_each_prefix_once_and_replays_median_bands_from_disk() {
    let (program, placement, _) = prepared_reverse_clip();
    let sequence_grid = program.evaluation_time_base();
    let current = program.evaluate_clip_effects(placement.clip_id, placement.clip_time).unwrap();
    let inputs = PreparedCleanPlateInputs::prepare(
        &program,
        placement,
        &current.stage_bindings()[1],
        sequence_grid,
        3,
        CleanPlateAlignment::Frozen,
    )
    .unwrap();
    let grid = CleanPlateGrid {
        extent: EffectFrameExtent::new(2, 3),
        sampling: ImageSampling::UNIT_SQUARE,
        working_color_space: WORKING,
    };
    let grant = CleanPlateCaptureGrant {
        active_bytes: 288,
        backing_bytes: 288,
        band_input_bytes: 96,
        band_pixels: 2,
    };
    for (sampling, expected) in [
        (CleanPlateSampling::Median, [-0.5, 0.75, 1.25, 1.0]),
        (CleanPlateSampling::Average, [-1.0, 0.5, 1.0, 1.0]),
        (CleanPlateSampling::Maximum, [-0.5, 0.75, 1.25, 1.0]),
    ] {
        let mut visits = Vec::new();
        let mut opened = false;
        let mut scratch = TimelineCompositeScratch::default();
        let output = inputs
            .capture_cpu(
                grid,
                sampling,
                0.0,
                grant,
                |bytes| {
                    assert_eq!(bytes, 288);
                    opened = true;
                    tempfile::tempfile()
                },
                |input, control| {
                    visits.push(input.sample().source().unwrap().source_sample);
                    let pixel = if input.frame_seed() == 11 {
                        [3.0, 1.0, 0.5, 1.0]
                    } else {
                        [1.5, 0.25, -0.25, 1.0]
                    };
                    let source = CpuColorFrame::working(WorkingRgbaF32Frame {
                        sampling: grid.sampling,
                        alpha: ColorFrameAlpha::Opaque,
                        width: 2,
                        height: 3,
                        data: vec![pixel; 6],
                        color_space: WORKING,
                    });
                    scratch
                        .execute_clip_effect_input(
                            &source,
                            input.graph(),
                            input.frame_seed(),
                            IDENTITY_AFFINE,
                            TimelineEffectColorRuntime::new(&ENGINE, WORKING, grid.sampling),
                            control,
                        )
                        .map_err(|error| error.to_string())
                },
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(visits.len(), 3);
        assert_eq!(opened, sampling == CleanPlateSampling::Median);
        let half = Rational::new(sequence_grid.num, sequence_grid.den * 2);
        assert_eq!(
            visits,
            [200, 197, 194].map(|frame| SourceSampleTarget::strict_predecessor(time(frame, half)))
        );
        assert_eq!(output.rgba_f32().sampling, grid.sampling);
        assert_eq!(output.rgba_f32().data.len(), 6);
        for pixel in &output.rgba_f32().data {
            for (actual, expected) in pixel.iter().zip(expected) {
                assert!(
                    (actual - expected).abs() <= 1.0e-6,
                    "{sampling:?}: {pixel:?}"
                );
            }
        }
    }
}

#[test]
fn clean_plate_refuses_the_backing_budget_before_open_or_resolve() {
    let (program, placement, _) = prepared_reverse_clip();
    let grid = program.evaluation_time_base();
    let current = program.evaluate_clip_effects(placement.clip_id, placement.clip_time).unwrap();
    let inputs = PreparedCleanPlateInputs::prepare(
        &program,
        placement,
        &current.stage_bindings()[1],
        grid,
        3,
        CleanPlateAlignment::Frozen,
    )
    .unwrap();
    let result = inputs.capture_cpu::<std::fs::File>(
        CleanPlateGrid {
            extent: EffectFrameExtent::new(2, 3),
            sampling: ImageSampling::UNIT_SQUARE,
            working_color_space: WORKING,
        },
        CleanPlateSampling::Median,
        0.0,
        CleanPlateCaptureGrant {
            active_bytes: 288,
            backing_bytes: 287,
            band_input_bytes: 96,
            band_pixels: 2,
        },
        |_| panic!("opened an unadmitted backing"),
        |_, _| panic!("resolved an unadmitted source"),
        &mut EffectProcessorControl::uncancelled(),
    );
    assert!(matches!(
        result,
        Err(CleanPlateCaptureError::BackingBudget { required: 288, granted: 287 })
    ));
}

struct ReferenceAdapter<F>(F);

impl<F> crate::PreparedVisualExecutionAdapter<()> for ReferenceAdapter<F>
where
    F: FnMut(&crate::TimelineRenderPlan) -> Result<CpuColorFrame, String>,
{
    type Output = CpuColorFrame;
    type Error = String;

    fn materialize_node(
        &mut self,
        inputs: crate::PreparedVisualExecutionNodeInputs<'_, (), Self::Output>,
    ) -> Result<Self::Output, Self::Error> {
        assert!(inputs.is_root() && inputs.node().clip_effect_input().is_some());
        (self.0)(inputs.node().evaluation().plan())
    }
}

#[test]
fn clean_plate_resolves_real_reverse_media_through_a_source_local_root_closure() {
    use crate::source_frame_preparation::{
        prepare_decoded_cpu_source_frame, DecodedCpuSourceFrame,
    };
    use crate::{
        execute_prepared_visual_closure, prepare_bound_clip_effect_input_closure,
        prepare_bound_visual_frame_closure_for_targets, PreparedAuxiliaryVisualSource,
        PreparedVisualAuxiliaryAddress, PreparedVisualChildCanvasPolicy,
        PreparedVisualFrameClosureError, PreparedVisualFrameClosureRequest,
        PreparedVisualFrameEvaluation, PreparedVisualFrameTarget, PreparedVisualProgramBinding,
        RenderCpuColorExecutionSession, RenderInputTransform, TimelineEvaluationRequest,
        TimelineFrameExecutionRequest, TimelineRenderPlanElement,
    };
    use mondrian_core::{
        ColorSpace, ExecutionCancellationToken, ProjectColorEnvironment, Resolution,
    };
    use mondrian_effects::EffectExecutionContinuity;
    use mondrian_media::preview::{
        PreviewDecodeAccessMode, PreviewDecodeOutcome, PreviewDecodeRequest,
        PreviewDecodeSessionContext, PreviewSourceColorContract,
    };
    use mondrian_media::{DecodedVideoMatrix, DecodedVideoRange};
    use sha2::{Digest, Sha256};
    use std::sync::Arc;

    mondrian_core::ensure_mondrian_default_ocio_loaded().unwrap();
    let (sequence, placement, asset) = reverse_clip_snapshot(4, 3, 41);
    let program = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
    let sequence_grid = program.evaluation_time_base();
    let current = program.evaluate_clip_effects(placement.clip_id, placement.clip_time).unwrap();
    let [spec] = current.auxiliary_inputs() else {
        panic!("the authored Clean Plate should have exactly one auxiliary slot");
    };
    let slot = spec.slot();
    let color_context = sequence
        .settings
        .root_program_color_context(&ProjectColorEnvironment::default())
        .unwrap();
    let root_request = |time_base| PreparedVisualFrameClosureRequest {
        root_sequence: &sequence,
        sequences: &[],
        root_position: FramePosition::new(90, time_base),
        root_resolution: Resolution { width: 4, height: 2 },
        root_color_context: color_context.clone(),
        child_canvas_policy: PreparedVisualChildCanvasPolicy::Authored,
    };
    let bind_program = |sequence: &Sequence| {
        PreparedVisualProgramBinding::checked(sequence, Arc::clone(&program))
            .map_err(|error| error.to_string())
    };
    let mut request = root_request(sequence_grid);
    request.root_position = FramePosition::new(11, sequence_grid);
    let mut scratch = TimelineCompositeScratch::default();
    let root = prepare_bound_visual_frame_closure_for_targets(
        request,
        bind_program,
        |program, invocation| {
            assert!(matches!(
                invocation.target,
                PreparedVisualFrameTarget::Sequence
            ));
            let extent = EffectFrameExtent::new(4, 2);
            let frame = scratch
                .prepare_timeline_frame_execution(
                    program,
                    TimelineFrameExecutionRequest::new(
                        TimelineEvaluationRequest::export(invocation.position),
                        0,
                        EffectExecutionContinuity::Discontinuous,
                        extent,
                        extent.full_frame_roi(),
                        ExecutionCancellationToken::new(),
                    ),
                )
                .map_err(|error| error.to_string())?;
            Ok(PreparedVisualFrameEvaluation::new(frame, ()))
        },
    )
    .unwrap();
    assert_eq!(
        root.len(),
        1,
        "reference roots are materialized individually"
    );
    let node = root.node(root.root()).unwrap();
    let [(key, PreparedAuxiliaryVisualSource::CleanPlate(demand))] =
        node.auxiliary_visual_sources()
    else {
        panic!("the visual closure lost the reduced plate demand");
    };
    assert_eq!(key.address, PreparedVisualAuxiliaryAddress::CleanPlate);
    assert_eq!(key.slot, slot);
    assert_eq!(key.stage_index, 1);
    assert_eq!(demand.placement().clip_id, placement.clip_id);
    assert!(demand.owner_range().contains(demand.placement().clip_time).unwrap());
    assert_eq!(demand.grade().sampling(), CleanPlateSampling::Median);
    let other = PreparedVisualProgram::prepare_for_auxiliary_preview(&sequence).unwrap();
    assert!(matches!(
        demand.current_input(&other),
        Err(CleanPlateCaptureError::StaleDemand)
    ));
    let inputs = demand.prepare_inputs(node.program(), None).unwrap();
    let wrong_grid = Rational::new(sequence_grid.num, 2 * sequence_grid.den);
    let (_, first) = inputs.references().next().unwrap();
    let refused = prepare_bound_clip_effect_input_closure::<()>(
        root_request(wrong_grid),
        first,
        bind_program,
        |_, _| panic!("wrong-grid source reached the render adapter"),
    );
    assert!(matches!(
        refused,
        Err(PreparedVisualFrameClosureError::FrameTimeProjection { .. })
    ));

    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("clean-plate-reverse.y4m");
    let mut bytes = format!(
        "YUV4MPEG2 W4 H2 F{}:{} Ip A1:1 C420jpeg\n",
        sequence_grid.den, sequence_grid.num
    )
    .into_bytes();
    for luma in [100, 16, 180, 50, 235] {
        bytes.extend_from_slice(b"FRAME\n");
        bytes.extend_from_slice(&[luma; 8]);
        bytes.extend_from_slice(&[128; 4]);
    }
    let source_identity = EffectTemporalSourceIdentity::from_complete_semantic_fingerprint(
        Sha256::digest(&bytes).into(),
    );
    std::fs::write(&path, bytes).unwrap();

    let grid = CleanPlateGrid {
        extent: EffectFrameExtent::new(4, 2),
        sampling: ImageSampling::UNIT_SQUARE,
        working_color_space: WORKING,
    };
    let mut decoder = PreviewDecodeSessionContext::new();
    let mut colors = RenderCpuColorExecutionSession::default();
    let mut receipt = Vec::new();
    let pixels = demand
        .reduce(
            node.program(),
            CleanPlateReductionRequest {
                grid,
                source_identity,
                tracking_settings: Default::default(),
                maximum_tracking_samples: 0,
                track: None,
                grant: CleanPlateCaptureGrant {
                    active_bytes: 448,
                    backing_bytes: 384,
                    band_input_bytes: 192,
                    band_pixels: 4,
                },
                backend: CleanPlateReductionBackend::Cpu,
            },
            |_| tempfile::tempfile(),
            |input, control| {
                let closure = prepare_bound_clip_effect_input_closure(
                    root_request(sequence_grid),
                    input,
                    bind_program,
                    |program, invocation| {
                        assert_eq!(invocation.position.frame, 10 + receipt.len() as i64);
                        let PreparedVisualFrameTarget::ClipEffectInput(prepared) =
                            invocation.target
                        else {
                            return Err(
                                "reference closure evaluated a Sequence instead of its Clip prefix"
                                    .into(),
                            );
                        };
                        assert_eq!(prepared.sample().placement(), input.sample().placement());
                        assert_eq!(prepared.frame_seed(), input.frame_seed());
                        let request = TimelineFrameExecutionRequest::new(
                            TimelineEvaluationRequest::export(invocation.position),
                            0,
                            EffectExecutionContinuity::Discontinuous,
                            grid.extent,
                            grid.extent.full_frame_roi(),
                            ExecutionCancellationToken::new(),
                        );
                        let frame = scratch
                            .prepare_clip_effect_input_frame_execution(program, request, prepared)
                            .map_err(|error| error.to_string())?;
                        Ok(PreparedVisualFrameEvaluation::new(frame, ()))
                    },
                )
                .map_err(|error| error.to_string())?;
                assert_eq!(closure.len(), 1);
                execute_prepared_visual_closure(
                    &closure,
                    &mut ReferenceAdapter(|plan: &crate::TimelineRenderPlan| {
                        let [TimelineRenderPlanElement::Media(media)] = plan.elements.as_slice()
                        else {
                            return Err(
                                "reference plan must contain exactly one Media layer".into()
                            );
                        };
                        assert_eq!(media.asset_id, asset);
                        let color = PreviewSourceColorContract::automatic(
                            ColorSpace::Rec709,
                            DecodedVideoRange::Limited,
                        )
                        .with_yuv_matrix_fallback(DecodedVideoMatrix::Bt709);
                        let request = PreviewDecodeRequest::new(
                            &path,
                            media.source_sample,
                            PreviewDecodeAccessMode::RandomAccessStillFrame,
                            color,
                        );
                        let decoded: DecodedCpuSourceFrame = match decoder
                            .decode_cancellable(request, || false)
                            .map_err(|error| error.to_string())?
                        {
                            PreviewDecodeOutcome::Frame(frame) => frame.into(),
                            PreviewDecodeOutcome::FloatFrame(frame) => frame.into(),
                            PreviewDecodeOutcome::Unorm16Frame(frame) => frame.into(),
                            other => {
                                return Err(format!(
                                    "expected a decoded CPU picture, got {other:?}"
                                ))
                            }
                        };
                        let source = prepare_decoded_cpu_source_frame(
                            decoded,
                            media.alpha_interpretation,
                            RenderInputTransform::to_working(
                                WORKING,
                                false,
                                ColorEngine::mondrian_standard(),
                            ),
                            grid.sampling,
                        )
                        .map_err(|error| error.to_string())?
                        .execute_cpu_with_session(&mut colors)
                        .map_err(|error| error.to_string())?
                        .frame;
                        let before = source.rgba_f32().data[0];
                        let prefix = scratch
                            .execute_clip_effect_input(
                                &source,
                                &media.effect_graph,
                                media.frame_seed,
                                IDENTITY_AFFINE,
                                TimelineEffectColorRuntime::new(&ENGINE, WORKING, grid.sampling),
                                control,
                            )
                            .map_err(|error| error.to_string())?;
                        receipt.push((media.source_sample, before));
                        Ok(prefix)
                    }),
                )
                .map_err(|error| error.to_string())
            },
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    let half = Rational::new(sequence_grid.num, sequence_grid.den * 2);
    assert_eq!(
        receipt.iter().map(|entry| entry.0).collect::<Vec<_>>(),
        [8, 5, 2].map(|frame| SourceSampleTarget::strict_predecessor(time(frame, half)))
    );
    assert!(
        receipt[0].1[0] < receipt[2].1[0] && receipt[2].1[0] < receipt[1].1[0],
        "{receipt:?}"
    );
    let expected = receipt[2].1;
    for pixel in &pixels.rgba_f32().data {
        for (channel, sample) in expected[..3].iter().enumerate() {
            assert!(
                (pixel[channel] - (1.0 - sample)).abs() <= 1.0e-6,
                "{pixel:?}"
            );
        }
        assert_eq!(pixel[3], 1.0);
    }
    // The real compiled Clip evaluates the consumer and the following Invert
    // with the single reduced picture. Earlier stages on the current image
    // must not replace any of its values.
    let primary = capture::working_output(grid, vec![[0.25, 0.5, 0.75, 0.5]; 8]);
    let applied = mondrian_effects::EffectExecutionSession::default()
        .apply_compiled_rgba_f32_with_auxiliary(
            crate::timeline_composite::working_float_view(primary.rgba_f32()),
            &current,
            0,
            &[mondrian_effects::AuxiliaryFloatInput {
                slot,
                raster: mondrian_effects::AuxiliaryFloatFrame::new(
                    crate::timeline_composite::working_float_view(pixels.rgba_f32()),
                    mondrian_effects::AuxiliaryPolicy::MATCH_PRIMARY,
                ),
            }],
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    for pixel in applied.pixels() {
        for (actual, reference) in pixel.iter().zip(expected) {
            assert!(
                (actual - reference).abs() <= 1.0e-6,
                "{pixel:?} != {expected:?}"
            );
        }
    }
}

#[test]
fn clean_plate_gpu_median_matches_cpu_on_complete_and_tail_bands() {
    let Ok(context) = pollster::block_on(crate::GpuContext::new()) else {
        eprintln!("skipping Clean Plate GPU median: no GPU adapter available");
        return;
    };
    let info = context.adapter.get_info();
    let limits = context.device.limits();
    let full_4k_band = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size)
        >= 131_072_000
        && limits.max_compute_workgroups_per_dimension >= 1_280;
    let gpu = CleanPlateGpu::new(context);
    let (program, placement, _) = prepared_reverse_clip_with_length(401, 200);
    let sequence_grid = program.evaluation_time_base();
    let current = program.evaluate_clip_effects(placement.clip_id, placement.clip_time).unwrap();
    for count in [2, 3, 30, 200] {
        let (width, height, band_rows) = if count == 200 && full_4k_band {
            (4096, 11, 10)
        } else {
            (19, 5, 2)
        };
        let frame_pixels = (width * height) as usize;
        let band_pixels = (width * band_rows) as usize;
        let grid = CleanPlateGrid {
            extent: EffectFrameExtent::new(width, height),
            sampling: ImageSampling::UNIT_SQUARE,
            working_color_space: WORKING,
        };
        let inputs = PreparedCleanPlateInputs::prepare(
            &program,
            placement,
            &current.stage_bindings()[1],
            sequence_grid,
            count,
            CleanPlateAlignment::Frozen,
        )
        .unwrap();
        let grant = CleanPlateCaptureGrant {
            active_bytes: 256 * 1024 * 1024,
            backing_bytes: (count * frame_pixels * 16) as u64,
            band_input_bytes: 128 * 1024 * 1024,
            band_pixels,
        };
        let source = |input: &PreparedClipEffectInputSample| {
            let frame = input.frame_seed() as usize;
            let data = (0..frame_pixels)
                .map(|pixel| {
                    let value = ((pixel * 383 + frame * 29) % 1193) as f32 / 190.0;
                    let alpha = if pixel % 8 == 0 {
                        0.0
                    } else {
                        ((frame + pixel) % 17) as f32 / 16.0
                    };
                    [value - 1.0, -value * 0.5, 5.3 - value, alpha]
                })
                .collect();
            CpuColorFrame::working(WorkingRgbaF32Frame {
                sampling: grid.sampling,
                alpha: ColorFrameAlpha::StraightCoverage,
                width,
                height,
                data,
                color_space: WORKING,
            })
        };
        let mut gpu_visits = 0;
        let device_budget = ((2 * count + 2) * 16 * band_pixels + 32) as u64;
        let actual = gpu
            .capture(
                &inputs,
                grid,
                CleanPlateSampling::Median,
                0.0,
                grant,
                device_budget,
                |_| tempfile::tempfile(),
                |input, _| {
                    gpu_visits += 1;
                    Ok(source(input))
                },
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        let expected = inputs
            .capture_cpu(
                grid,
                CleanPlateSampling::Median,
                0.0,
                grant,
                |_| tempfile::tempfile(),
                |input, _| Ok(source(input)),
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(gpu_visits, count);
        let error = actual
            .rgba_f32()
            .data
            .iter()
            .flatten()
            .zip(expected.rgba_f32().data.iter().flatten())
            .map(|(actual, expected)| (actual - expected).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            error <= 1.0e-4,
            "{} / {:?}, {count} refs, {error:.9e}",
            info.name,
            info.backend
        );
        assert!(actual
            .rgba_f32()
            .data
            .iter()
            .enumerate()
            .all(|(i, pixel)| i % 8 != 0 || *pixel == [0.0; 4]));
        eprintln!(
            "Clean Plate GPU median {} / {:?}, {count} refs, {band_pixels} pixels per complete band, {} bands, max error {error:.9e}",
            info.name, info.backend, height.div_ceil(band_rows)
        );
    }
}

#[test]
fn clean_plate_gpu_stream_reprojects_and_accumulates_without_backing() {
    let Ok(context) = pollster::block_on(crate::GpuContext::new()) else {
        eprintln!("skipping Clean Plate GPU stream: no GPU adapter available");
        return;
    };
    let info = context.adapter.get_info();
    let gpu = CleanPlateGpu::new(context);
    let (program, placement, _) = prepared_reverse_clip_with_length(401, 200);
    let sequence_grid = program.evaluation_time_base();
    let current = program.evaluate_clip_effects(placement.clip_id, placement.clip_time).unwrap();
    let extent = EffectFrameExtent::new(11, 7);
    let grid = CleanPlateGrid {
        extent,
        sampling: ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(4, 3).unwrap(),
            [Rational::new(3, 4), Rational::new(2, 3)],
        )
        .unwrap(),
        working_color_space: WORKING,
    };
    let grant = CleanPlateCaptureGrant {
        active_bytes: 8 * 1024 * 1024,
        backing_bytes: 0,
        band_input_bytes: 8 * 1024 * 1024,
        band_pixels: 22,
    };
    let frame_bytes = 11 * 7 * 16;
    let device_bytes = frame_bytes + (2 * 3 + 2) * 11 * 16 + 2 * 96;
    for count in [1, 2, 30, 200] {
        let mut inputs = PreparedCleanPlateInputs::prepare(
            &program,
            placement,
            &current.stage_bindings()[1],
            sequence_grid,
            count,
            CleanPlateAlignment::Frozen,
        )
        .unwrap();
        let mut omitted = 0;
        for (index, input) in inputs.inputs.iter_mut().enumerate() {
            let [x, y] = match index % 7 {
                0 => [0.375, -0.625],
                1 => [-1.75, 0.75],
                2 => [0.0, 0.0],
                3 => {
                    omitted += 1;
                    [70.0, 70.0]
                }
                4 => [2.25, 1.0],
                5 => [0.0, -1.8],
                _ => [1.0, 0.125],
            };
            input.reference.source_offset = [x / 11.0, y / 7.0];
        }
        for mode in [CleanPlateSampling::Average, CleanPlateSampling::Maximum] {
            let source = |input: &PreparedClipEffectInputSample| {
                let frame = input.frame_seed() as usize;
                let data = (0..77)
                    .map(|pixel| {
                        let value = ((pixel * 383 + frame * 29) % 1193) as f32 / 190.0;
                        let alpha = if (pixel + frame).is_multiple_of(9) {
                            0.0
                        } else {
                            ((frame + pixel) % 17) as f32 / 16.0
                        };
                        [value - 1.0, -value * 0.5, 5.3 - value, alpha]
                    })
                    .collect();
                CpuColorFrame::working(WorkingRgbaF32Frame {
                    sampling: grid.sampling,
                    alpha: ColorFrameAlpha::StraightCoverage,
                    width: 11,
                    height: 7,
                    data,
                    color_space: WORKING,
                })
            };
            let mut visits = 0;
            let actual = gpu
                .capture::<std::fs::File>(
                    &inputs,
                    grid,
                    mode,
                    2.0,
                    grant,
                    device_bytes,
                    |_| panic!("streaming must not open any backing"),
                    |input, _| {
                        visits += 1;
                        Ok(source(input))
                    },
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap();
            let expected = inputs
                .capture_cpu::<std::fs::File>(
                    grid,
                    mode,
                    2.0,
                    grant,
                    |_| panic!("streaming must not open any backing"),
                    |input, _| Ok(source(input)),
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap();
            assert_eq!(visits, count - omitted);
            let actual = &actual.rgba_f32().data;
            let expected = &expected.rgba_f32().data;
            assert!(actual.iter().any(|pixel| pixel[3] > 0.0));
            if mode == CleanPlateSampling::Average || omitted == 0 {
                assert!(actual.iter().any(|pixel| pixel[1] < 0.0));
            }
            let error = actual
                .iter()
                .flatten()
                .zip(expected.iter().flatten())
                .map(|(actual, expected)| (actual - expected).abs())
                .fold(0.0_f32, f32::max);
            assert!(
                error <= 1.0e-4,
                "{} / {:?}, {mode:?}, {count} refs, {error:.9e}",
                info.name,
                info.backend
            );
            eprintln!(
                "Clean Plate GPU stream {} / {:?}, {mode:?}, {count} refs, max error {error:.9e}",
                info.name, info.backend
            );
        }
        let denied = gpu.capture::<std::fs::File>(
            &inputs,
            grid,
            CleanPlateSampling::Average,
            2.0,
            grant,
            frame_bytes,
            |_| panic!("opened backing on a refused stream"),
            |_, _| panic!("resolved an unadmitted source"),
            &mut EffectProcessorControl::uncancelled(),
        );
        assert!(matches!(denied, Err(CleanPlateCaptureError::ActiveBudget)));
    }
}
