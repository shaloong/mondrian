use super::*;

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

fn reverse_target(selected: bool) -> PreparedCleanPlateInputs {
    reverse_target_with_tracking_rate(selected, 1)
}

fn reverse_target_with_tracking_rate(selected: bool, rate: i64) -> PreparedCleanPlateInputs {
    let mut sequence = Sequence::new("Tracked removal");
    let grid = sequence.time_base();
    let mut clip = Clip::new(AssetId::new(), time(5, grid), time(3, grid)).unwrap();
    clip.set_constant_source_time_map(time(48, grid), TimeScale::new(-1, 1).unwrap())
        .unwrap();
    let tracking_grid = Rational::new(grid.num, grid.den * rate);
    let target = clip.add_mask_component(tracked_foreground(
        tracking_grid,
        [(0.5, 0.5), (0., 0.5), (0., 0.5)],
    ));
    clip.add_mask_component(tracked_foreground(grid, [(0., 0.25); 3]));
    let kind = EffectType::ObjectRemoval;
    let mut effect = EffectNode::with_defaults(kind.clone());
    effect
        .set_static_value_by_parameter(
            &kind.parameter_id("alignment").unwrap(),
            mondrian_core::PropertyValue::Enum("frozen".into()),
        )
        .unwrap();
    if selected {
        effect
            .set_static_value_by_parameter(
                &kind.parameter_id("target_mask").unwrap(),
                mondrian_core::PropertyValue::MaskReference(Some(target)),
            )
            .unwrap();
    }
    clip.add_effect_node(effect);
    let placement = TimelineClipExecutionRef {
        sequence_id: sequence.id,
        sequence_revision: sequence.revision,
        clip_id: clip.id,
        clip_time: time(2, grid),
        endpoint: TimelineClipEndpointContext::Ordinary,
    };
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let program = PreparedVisualProgram::prepare(&sequence).unwrap();
    let graph = program.evaluate_clip_effects(placement.clip_id, placement.clip_time).unwrap();
    let [slot] = graph.auxiliary_inputs() else {
        panic!("expected a single clean plate");
    };
    let (inputs, _) = PreparedCleanPlateInputs::prepare_for_slot(
        &program,
        &graph,
        placement,
        grid,
        slot.slot(),
        None,
    )
    .unwrap();
    assert_eq!(inputs.references().len(), 3);
    for (index, (reference, input)) in inputs.references().enumerate() {
        assert_eq!(reference.time, time(index as i64, grid));
        assert_eq!(
            input.sample().source().unwrap().source_sample,
            SourceSampleTarget::strict_predecessor(time(48 - index as i64, grid))
        );
    }
    inputs
}

fn grid() -> CleanPlateGrid {
    CleanPlateGrid {
        extent: EffectFrameExtent::new(8, 5),
        sampling: ImageSampling::UNIT_SQUARE,
        working_color_space: WORKING,
    }
}

fn grant() -> CleanPlateCaptureGrant {
    CleanPlateCaptureGrant {
        active_bytes: 1024 * 1024,
        backing_bytes: 3 * 8 * 5 * 16,
        band_input_bytes: 3 * 16 * 16,
        band_pixels: 16,
    }
}

fn frame(input: &PreparedClipEffectInputSample) -> CpuColorFrame {
    let index = (input.frame_seed() - 5) as usize;
    let mut data = vec![
        [
            [0.1, -0.8, 0., 1.],
            [0.3, -0.6, 0., 1.],
            [0.9, -0.2, 0., 1.]
        ][index];
        40
    ];
    if index == 1 {
        for row in data.chunks_mut(8) {
            row[6] = [0.; 4];
        }
    }
    CpuColorFrame::working(WorkingRgbaF32Frame {
        sampling: grid().sampling,
        alpha: ColorFrameAlpha::StraightCoverage,
        width: 8,
        height: 5,
        data,
        color_space: WORKING,
    })
}

fn capture(inputs: &PreparedCleanPlateInputs, mode: CleanPlateSampling) -> CpuColorFrame {
    inputs
        .capture_cpu(
            grid(),
            mode,
            0.,
            grant(),
            |_| tempfile::tempfile(),
            |input, _| Ok(frame(input)),
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap()
}

const MODES: [CleanPlateSampling; 3] = [
    CleanPlateSampling::Average,
    CleanPlateSampling::Median,
    CleanPlateSampling::Maximum,
];

#[test]
fn clean_plate_visibility_uses_clip_time_and_target_membership() {
    for selected in [false, true] {
        let inputs = reverse_target(selected);
        for mode in MODES {
            let result = capture(&inputs, mode);
            for row in result.rgba_f32().data.chunks_exact(8) {
                // In all-target mode the left quarter is never visible: preserve the entering value.
                assert_eq!(row[0][0], if selected { 0.1 } else { 0.9 });
                assert_eq!(row[2], [0.1, -0.8, 0., 1.]);
                let maximum = mode == CleanPlateSampling::Maximum;
                let expected = if maximum { [0.9, -0.2] } else { [0.6, -0.4] };
                for (actual, wanted) in row[5].iter().zip(expected) {
                    assert!((*actual - wanted).abs() < 1e-6, "{mode:?} {row:?}");
                }
                // A transparent visible sample must still count towards mean and median.
                assert_eq!(row[6][3], if maximum { 1. } else { 0.5 });
            }
        }
    }
}

#[test]
fn clean_plate_visibility_excludes_fractional_taps_and_reserves_workspace_before_decoding() {
    let mut inputs = reverse_target(true);
    inputs.inputs[0].reference.source_offset = [0.5 / 8., 0.];
    for mode in MODES {
        let result = capture(&inputs, mode);
        assert_eq!(result.rgba_f32().data[3], [0.9, -0.2, 0., 1.]);
    }
    let small = CleanPlateCaptureGrant { active_bytes: 8 * 5 * 32 + 8 * 16, ..grant() };
    let result = inputs.capture_cpu(
        grid(),
        CleanPlateSampling::Average,
        0.,
        small,
        |_| tempfile::tempfile(),
        |_, _| panic!("must admit coverage before reading"),
        &mut EffectProcessorControl::uncancelled(),
    );
    assert!(matches!(result, Err(CleanPlateCaptureError::ActiveBudget)));
}

#[test]
fn clean_plate_visibility_does_not_extrapolate_a_track_or_count_disjoint_frames() {
    let mut inputs = reverse_target_with_tracking_rate(true, 2);
    for mode in MODES {
        let out = inputs
            .capture_cpu(
                grid(),
                mode,
                0.,
                grant(),
                |_| tempfile::tempfile(),
                |input, _| {
                    assert_ne!(
                        input.frame_seed(),
                        7,
                        "current is outside tracking, all pixels have earlier evidence"
                    );
                    Ok(frame(input))
                },
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(out.rgba_f32().data[5], [0.3, -0.6, 0., 1.]);
    }
    inputs.inputs[0].reference.source_offset = [2., 0.];
    for mode in MODES {
        let out = capture(&inputs, mode);
        assert_eq!(out.rgba_f32().data[2], [0.9, -0.2, 0., 1.]);
        assert_eq!(out.rgba_f32().data[5], [0.3, -0.6, 0., 1.]);
    }
}

#[test]
fn clean_plate_gpu_visibility_matches_cpu_for_each_mode_and_tail_band() {
    let context =
        pollster::block_on(crate::GpuContext::new()).expect("Clean Plate requires GPU coverage");
    let gpu = CleanPlateGpu::new(context);
    let mut inputs = reverse_target(false);
    inputs.inputs[0].reference.source_offset = [0.5 / 8., 0.];
    for mode in MODES {
        let expected = capture(&inputs, mode);
        let actual = gpu
            .capture(
                &inputs,
                grid(),
                mode,
                0.,
                grant(),
                1024 * 1024,
                |_| tempfile::tempfile(),
                |input, _| Ok(frame(input)),
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        for (actual, wanted) in actual
            .rgba_f32()
            .data
            .iter()
            .flatten()
            .zip(expected.rgba_f32().data.iter().flatten())
        {
            assert!(
                (*actual - *wanted).abs() <= 1e-4,
                "{mode:?}: {actual} vs {wanted}"
            );
        }
    }
}
