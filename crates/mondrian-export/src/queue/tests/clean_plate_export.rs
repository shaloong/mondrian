use super::*;

#[test]
fn export_clean_plate_replays_independent_clip_prefix_roots() {
    use mondrian_core::timeline_data::TimelineClipEndpointContext;
    use mondrian_effects::clean_plate::CleanPlateSampling;
    use mondrian_effects::{EffectNode, EffectNodeExt, EffectProcessorControl, EffectType};
    use mondrian_renderer::clean_plate::{
        CleanPlateAlignment, CleanPlateCaptureGrant, CleanPlateGrid, PreparedCleanPlateInputs,
    };

    let mut sequence = Sequence::new("Independent Export references");
    let size = Resolution { width: 4, height: 2 };
    sequence.settings.resolution = size;
    let grid = sequence.time_base();
    let mut clip = Clip::new_solid_color(
        AssetId::new(),
        mondrian_core::Color::from_rgba8(0, 255, 0, 255),
        tt(1, Rational::new(grid.num, grid.den * 4)),
        tt(3, grid),
    )
    .unwrap();
    clip.add_effect_node(EffectNode::with_defaults(EffectType::Invert));
    clip.add_effect_node(EffectNode::with_defaults(EffectType::Invert));
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let mut timeline = TimelineExportSnapshot::unprepared(
        mondrian_core::ProjectColorEnvironment::default(),
        sequence,
        vec![],
        HashMap::new(),
        TimelineExportRange::EntireSequence,
    );
    let mut session = captured_visual_session_for_test(&mut timeline);
    let sequence = &timeline.sequence;
    let color = sequence
        .settings
        .root_program_color_context(&timeline.color_environment)
        .unwrap();
    let program = session.prepare_program(sequence).unwrap();
    let plan = mondrian_renderer::evaluate_prepared_visual_program(
        &program,
        TimelineEvaluationRequest::export(FramePosition::new(1, grid)),
    )
    .unwrap();
    let [TimelineRenderPlanElement::SolidColor(consumer)] = plan.elements.as_slice() else {
        panic!("expected the consumer on one solid Clip");
    };
    assert_eq!(
        consumer.placement.endpoint,
        TimelineClipEndpointContext::Ordinary
    );
    let references = PreparedCleanPlateInputs::prepare(
        &program,
        consumer.placement,
        &consumer.effect_graph.stage_bindings()[1],
        grid,
        3,
        CleanPlateAlignment::Frozen,
    )
    .unwrap();
    let extent = EffectFrameExtent::new(size.width, size.height);
    let cancellation = ExecutionCancellationToken::new();
    let mut context = ExportFrameRenderContext {
        media: &timeline.media,
        color_environment: &timeline.color_environment,
        alpha_mode: ExportAlphaMode::Preserve,
        delivery_pixels: ExportDeliveryPixelContract::unmodified(
            ExportFrameContract::EncodedRgba8Unorm,
        ),
        input_color_counts: None,
        stage_diagnostics: None,
        composite_diagnostics: None,
        export_diagnostics: None,
        visual_session: &mut session,
        cancellation: &cancellation,
    };
    let mut times = Vec::new();
    let output = references
        .capture_cpu(
            CleanPlateGrid {
                extent,
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                working_color_space: color.working_color_space(),
            },
            CleanPlateSampling::Median,
            0.0,
            CleanPlateCaptureGrant {
                active_bytes: 4096,
                backing_bytes: 384,
                band_input_bytes: 192,
                band_pixels: 4,
            },
            |_| tempfile::tempfile(),
            |input, _| {
                let closure = prepare_export_visual_frame_closure(
                    &timeline,
                    context.visual_session,
                    context.cancellation,
                    sequence,
                    FramePosition::new(1, grid),
                    size,
                    color.clone(),
                    TimelineVisualExecutionIntent::Export,
                    Some(input),
                    None,
                )?;
                let root = closure.node(closure.root()).unwrap();
                assert_eq!(
                    root.clip_effect_input().unwrap().sample().placement(),
                    input.sample().placement()
                );
                assert_eq!(
                    root.clip_effect_input().unwrap().frame_seed(),
                    input.frame_seed()
                );
                times.push(root.frame());
                let mut output = None;
                execute_export_visual_frame_closure(
                    &timeline,
                    &mut context,
                    &closure,
                    SequenceRenderTarget::Working(&mut output),
                )?;
                output.ok_or_else(|| "Export reference produced no working raster".to_owned())
            },
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    assert_eq!(times, [0, 1, 2]);
    assert_eq!(output.rgba_f32().data, vec![[1.0, 0.0, 1.0, 1.0]; 8]);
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
fn export_clean_plate_materializes_a_frozen_nested_window_in_the_production_adapter() {
    use mondrian_effects::{instantiate_effect_node, EffectType};

    let _gpu_visual = GpuVisualExecutionGuard::activate();
    let size = Resolution { width: 32, height: 24 };
    let mut child = Sequence::new("Clean Plate source");
    child.settings.resolution = size;
    let grid = child.time_base();
    for (frame, rgb) in [(0, [0, 255, 0]), (1, [0, 255, 0]), (2, [255, 0, 0])] {
        let [r, g, b] = rgb;
        let clip = Clip::new_solid_color(
            AssetId::new(),
            mondrian_core::Color::from_rgba8(r, g, b, 255),
            tt(frame, grid),
            tt(1, grid),
        )
        .unwrap();
        child.video_tracks[0].add_clip(clip).unwrap();
    }
    let mut parent = Sequence::new("Clean Plate Export");
    parent.settings.resolution = size;
    let mut clip = Clip::new_nested_sequence(child.id, tt(0, grid), tt(3, grid), None).unwrap();
    let mut untreated = parent.clone();
    untreated.video_tracks[0].add_clip(clip.clone()).unwrap();
    let mut removal = parent.clone();
    let mut tracked = clip.clone();
    tracked.add_mask_component(tracked_foreground(
        grid,
        [(0., 0.75), (0., 0.75), (0.25, 0.75)],
    ));
    let removal_kind = EffectType::ObjectRemoval;
    let mut removal_effect = instantiate_effect_node(removal_kind.clone()).unwrap();
    removal_effect
        .set_static_value_by_parameter(
            &removal_kind.parameter_id("blend_soften").unwrap(),
            mondrian_core::PropertyValue::Float(0.),
        )
        .unwrap();
    removal_effect
        .set_static_value_by_parameter(
            &removal_kind.parameter_id("alignment").unwrap(),
            mondrian_core::PropertyValue::Enum("frozen".into()),
        )
        .unwrap();
    tracked.add_effect_node(removal_effect);
    removal.video_tracks[0].add_clip(tracked).unwrap();
    let kind = EffectType::CleanPlate;
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    effect
        .set_static_value_by_parameter(
            &kind.parameter_id("alignment").unwrap(),
            mondrian_core::PropertyValue::Enum("frozen".into()),
        )
        .unwrap();
    clip.add_effect_node(effect);
    parent.video_tracks[0].add_clip(clip).unwrap();
    let mut timeline = TimelineExportSnapshot::unprepared(
        mondrian_core::ProjectColorEnvironment::default(),
        parent,
        vec![child],
        HashMap::new(),
        TimelineExportRange::EntireSequence,
    );
    let mut session = captured_visual_session_for_test(&mut timeline);
    let mut untreated = TimelineExportSnapshot::unprepared(
        timeline.color_environment.clone(),
        untreated,
        timeline.sequences.clone(),
        HashMap::new(),
        TimelineExportRange::EntireSequence,
    );
    let mut untreated_session = captured_visual_session_for_test(&mut untreated);
    untreated_session.resource_policy.opportunistic_gpu_acceleration = false;
    let color = timeline
        .sequence
        .settings
        .root_program_color_context(&timeline.color_environment)
        .unwrap();
    let cancellation = ExecutionCancellationToken::new();
    let render = |timeline: &TimelineExportSnapshot,
                  session: &mut ExportVisualRenderSession,
                  frame,
                  canvas: &mut Vec<u8>| {
        let mut context = ExportFrameRenderContext {
            media: &timeline.media,
            color_environment: &timeline.color_environment,
            alpha_mode: ExportAlphaMode::Preserve,
            delivery_pixels: ExportDeliveryPixelContract::unmodified(
                ExportFrameContract::EncodedRgba8Unorm,
            ),
            input_color_counts: None,
            stage_diagnostics: None,
            composite_diagnostics: None,
            export_diagnostics: None,
            visual_session: session,
            cancellation: &cancellation,
        };
        render_sequence_frame_into(
            timeline,
            &mut context,
            &timeline.sequence,
            frame,
            size,
            color.clone(),
            SequenceRenderTarget::Deliverable(canvas),
        )
    };
    session.resource_policy.opportunistic_gpu_acceleration = false;
    let backing_limit = session.resource_policy.clean_plate_backing_bytes;
    session.resource_policy.clean_plate_backing_bytes = 0;
    let mut cpu = Vec::new();
    let error = render(&timeline, &mut session, 2, &mut cpu).unwrap_err();
    assert!(error.contains("backing bytes"), "{error}");
    session.resource_policy.clean_plate_backing_bytes = backing_limit;
    render(&timeline, &mut session, 2, &mut cpu).unwrap();
    assert_eq!(cpu.len(), (size.width * size.height * 4) as usize);
    let mut expected = Vec::new();
    render(&untreated, &mut untreated_session, 0, &mut expected).unwrap();
    assert_eq!(
        cpu, expected,
        "the frozen plate must match the first two pictures"
    );
    let mut untreated_late = Vec::new();
    render(&untreated, &mut untreated_session, 2, &mut untreated_late).unwrap();
    assert_ne!(
        cpu, untreated_late,
        "the late source picture must be replaced"
    );
    assert!(session.frozen_auxiliary.is_empty());

    // The tracked target covers the left three quarters of frames 0/1,
    // then moves one quarter to the right. The overlap has no evidence.
    let mut removal = TimelineExportSnapshot::unprepared(
        timeline.color_environment.clone(),
        removal,
        timeline.sequences.clone(),
        HashMap::new(),
        TimelineExportRange::EntireSequence,
    );
    let mut removal_session = captured_visual_session_for_test(&mut removal);
    removal_session.resource_policy.opportunistic_gpu_acceleration = false;
    let mut restored = Vec::new();
    render(&removal, &mut removal_session, 2, &mut restored).unwrap();
    assert_eq!(restored.len(), cpu.len());
    for (i, pixel) in restored.chunks_exact(4).enumerate() {
        let original = if i % 32 >= 24 {
            &expected
        } else {
            &untreated_late
        };
        assert_eq!(pixel, &original[i * 4..i * 4 + 4], "pixel {i}");
    }
    assert!(removal_session.frozen_auxiliary.is_empty());

    session.resource_policy.opportunistic_gpu_acceleration = true;
    session
        .gpu_output
        .begin_visual_frame()
        .expect("DX12 for production Clean Plate");
    let mut gpu = Vec::new();
    render(&timeline, &mut session, 2, &mut gpu).unwrap();
    let diagnostics = session.visual_diagnostics();
    assert!(diagnostics.gpu_visual_nodes_completed >= 2);
    assert_eq!(diagnostics.gpu_visual_spatial_cpu_retries, 0);
    assert_eq!(gpu.len(), cpu.len());
    let error = cpu.iter().zip(&gpu).map(|(&a, &b)| a.abs_diff(b)).max().unwrap();
    eprintln!("Export Clean Plate production CPU/GPU maximum RGBA8 error: {error}");
    assert!(error <= 1);
}
