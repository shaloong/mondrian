use super::*;

#[test]
#[ignore = "real GPU Export Smear qualification; run independently"]
fn export_smear_uses_non_square_owner_sampling_and_matches_cpu() {
    export_spatial_effect_matches_cpu(mondrian_effects::EffectType::Smear);
}

#[test]
#[ignore = "real GPU Export Reshape qualification; run independently"]
fn export_reshape_uses_non_square_owner_sampling_and_matches_cpu() {
    export_spatial_effect_matches_cpu(mondrian_effects::EffectType::Reshape);
}

#[test]
#[ignore = "real GPU Export upscale qualification; run independently"]
fn export_detail_preserving_upscale_keeps_delivery_extent_and_matches_cpu() {
    export_spatial_effect_matches_cpu(mondrian_effects::EffectType::DetailPreservingUpscale);
}

#[test]
#[ignore = "real GPU Export Glass qualification; run independently"]
fn export_glass_projects_composition_light_and_matches_cpu() {
    export_spatial_effect_matches_cpu(mondrian_effects::EffectType::Glass);
}

#[test]
#[ignore = "real GPU Export Paint qualification; run independently"]
fn export_native_paint_replays_frozen_strokes_and_matches_cpu() {
    export_spatial_effect_matches_cpu(mondrian_effects::EffectType::Paint);
}

#[test]
#[ignore = "real GPU Export Dead Pixel Fixer qualification; run independently"]
fn export_dead_pixel_fixer_replays_frozen_clone_patch_on_the_source_grid() {
    export_spatial_effect_matches_cpu(mondrian_effects::EffectType::DeadPixelFixer);
}

#[test]
#[ignore = "real GPU Export Liquify qualification; run independently"]
fn export_liquify_replays_the_frozen_distortion_on_the_source_grid() {
    export_spatial_effect_matches_cpu(mondrian_effects::EffectType::Liquify);
}

fn export_spatial_effect_matches_cpu(kind: mondrian_effects::EffectType) {
    use mondrian_core::mask_data::MaskParticipation;
    use mondrian_core::{
        MaskCorrespondenceInterpolation, MaskCorrespondencePoint, MaskCorrespondencePoints,
    };
    use mondrian_effects::{
        instantiate_effect_node, EffectType, MaskComponent, MaskEvaluation, MaskShape,
    };
    use mondrian_renderer::SpatialChainPreference;

    let _gpu_visual = GpuVisualExecutionGuard::activate();
    let raster = Resolution { width: 37, height: 23 };
    let mut sequence = Sequence::new("Spatial effect Export owner sampling");
    sequence.settings.resolution = raster;
    sequence.settings.pixel_aspect_ratio =
        mondrian_core::timeline_data::PixelAspectRatio::Anamorphic2x;
    let time_base = sequence.time_base();
    let mut clip = Clip::new_solid_color(
        AssetId::new(),
        mondrian_core::Color::BLACK,
        tt(0, time_base),
        tt(1, time_base),
    )
    .unwrap();
    let mut ramp = instantiate_effect_node(EffectType::Ramp).unwrap();
    for (key, point) in [("start", [0.0_f32, 0.0]), ("end", [37.0, 0.0])] {
        ramp.set_static_value_by_parameter(
            &EffectType::Ramp.parameter_id(key).unwrap(),
            PropertyValue::Vec2(point.into()),
        )
        .unwrap();
    }
    clip.add_effect_node(ramp);
    let mask = |x, width| {
        let mut mask = MaskComponent::new(
            "Deformation mask".into(),
            MaskEvaluation {
                shape: MaskShape::Rectangle { x, y: x, width, height: width, corner_radius: 0.0 },
                ..MaskEvaluation::default()
            },
        );
        mask.participation = MaskParticipation::EffectOnly;
        mask
    };
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    let mut controls = if kind == EffectType::DetailPreservingUpscale {
        vec![
            ("scale", PropertyValue::Float(150.0)),
            ("reduce_noise", PropertyValue::Float(35.0)),
            ("detail", PropertyValue::Float(80.0)),
        ]
    } else if kind == EffectType::Glass {
        use mondrian_core::{SceneLightFalloff, SceneLightSample, SceneLightSource};
        use mondrian_timeline::scene_light::SceneLight;
        clip.transform.set_position([0.5, 0.25].into());
        sequence
            .scene_lights
            .push(SceneLight::new("Ambient", SceneLightSample::default()));
        sequence.scene_lights.push(SceneLight::new(
            "Key",
            SceneLightSample {
                color: [1.0, 0.9, 0.4],
                intensity_percent: 120.0,
                source: SceneLightSource::Point {
                    position: [14.0, 8.0, 20.0],
                    falloff: SceneLightFalloff::Smooth { radius: 20.0, distance: 55.0 },
                },
            },
        ));
        vec![
            ("lighting", PropertyValue::Enum("composition".into())),
            ("softness", PropertyValue::Float(2.75)),
            ("displacement", PropertyValue::Float(22.0)),
        ]
    } else if kind == EffectType::Liquify {
        use mondrian_effects::liquify::{LiquifyBrush, LiquifyStroke, LiquifyStrokes};
        LiquifyStrokes::try_from(vec![LiquifyStroke {
            brush: LiquifyBrush {
                diameter: 24.,
                pressure: 100.,
                ..Default::default()
            },
            normalized_path: vec![[0.23, 0.5], [0.55, 0.5]],
        }])
        .unwrap()
        .store_in_params(&mut effect.params)
        .unwrap();
        vec![("show_mesh", PropertyValue::Bool(true))]
    } else if kind == EffectType::DeadPixelFixer {
        use mondrian_effects::dead_pixel_fixer::{
            PatchFill, PatchShape, RepairPatch, RepairPatches,
        };
        RepairPatches::try_from(vec![RepairPatch {
            id: 1,
            center: [0.25, 0.5],
            follow_anchor: None,
            size: [8.0, 8.0],
            feather: 0.0,
            shape: PatchShape::Rectangle,
            fill: PatchFill::Clone { center: [0.82, 0.5] },
            enabled: true,
        }])
        .unwrap()
        .store_in_params(&mut effect.params)
        .unwrap();
        vec![("automatic", PropertyValue::Bool(false))]
    } else if kind == EffectType::Paint {
        use mondrian_effects::paint::{PaintOptions, PaintStroke, PaintStrokes, StrokeDuration};

        let mut strokes = PaintStrokes::default();
        strokes
            .append(PaintStroke {
                id: 1,
                begin: TimelineTime::ZERO,
                duration: StrokeDuration::SingleFrame(tt(1, time_base)),
                options: PaintOptions {
                    diameter: 7.0,
                    color: [0.05, 0.12, 1.7, 1.0],
                    ..PaintOptions::default()
                },
                normalized_path: vec![[0.16, 0.4], [0.55, 0.53], [0.82, 0.64]],
            })
            .unwrap();
        strokes.store_in_params(&mut effect.params).unwrap();
        Vec::new()
    } else {
        let source = clip.add_mask_component(mask(0.27, 0.46));
        let boundary = clip.add_mask_component(mask(0.05, 0.9));
        vec![
            ("source_mask", PropertyValue::MaskReference(Some(source))),
            (
                "boundary_mask",
                PropertyValue::MaskReference(Some(boundary)),
            ),
            ("percent", PropertyValue::Float(100.0)),
        ]
    };
    if kind == EffectType::Reshape {
        let destination = clip.add_mask_component(mask(0.35, 0.49));
        controls.extend([
            (
                "destination_mask",
                PropertyValue::MaskReference(Some(destination)),
            ),
            (
                "correspondence_points",
                PropertyValue::MaskCorrespondencePoints(
                    MaskCorrespondencePoints::new(vec![MaskCorrespondencePoint {
                        id: 1,
                        source: 0.125,
                        destination: 0.2,
                        interpolation: MaskCorrespondenceInterpolation::Smooth,
                    }])
                    .unwrap(),
                ),
            ),
        ]);
    } else if kind == EffectType::Smear {
        controls.push(("mask_rotation", PropertyValue::Float(47.0)));
    }
    for (key, value) in controls {
        effect
            .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
            .unwrap();
    }
    clip.add_effect_node(effect);
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let mut timeline = TimelineExportSnapshot {
        sequence,
        sequences: vec![],
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        sound_timecodes: Default::default(),
        prepared_execution: None,
        range: TimelineExportRange::EntireSequence,
    };
    let mut session = captured_visual_session_for_test(&mut timeline);
    let color_context = timeline
        .sequence
        .settings
        .root_program_color_context(&timeline.color_environment)
        .unwrap();
    let cancellation = ExecutionCancellationToken::new();
    let render = |session: &mut ExportVisualRenderSession, allow_gpu| {
        session.resource_policy.opportunistic_gpu_acceleration = allow_gpu;
        session
            .composite_scratch
            .set_spatial_chain_preference(SpatialChainPreference::ForceGpu);
        let mut output = Vec::new();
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
            &timeline,
            &mut context,
            &timeline.sequence,
            0,
            raster,
            color_context.clone(),
            SequenceRenderTarget::Deliverable(&mut output),
        )
        .unwrap();
        output
    };
    let cpu = render(&mut session, false);
    let gpu = render(&mut session, true);
    let diagnostics = session.visual_diagnostics();
    assert_eq!(diagnostics.gpu_visual_spatial_effect_layers, 1);
    assert_eq!(diagnostics.gpu_visual_output_readbacks, 1);
    assert_eq!(diagnostics.gpu_visual_spatial_cpu_retries, 0);
    assert_eq!(cpu.len(), (raster.width * raster.height * 4) as usize);
    assert_eq!(gpu.len(), cpu.len());
    assert!(cpu.chunks_exact(4).any(|pixel| pixel[0] > 0 && pixel[3] == 255));
    if kind == EffectType::Paint {
        assert!(cpu.chunks_exact(4).any(|pixel| pixel[2] > pixel[0].saturating_add(80)));
    }
    if kind == EffectType::Liquify {
        let red = |x: usize, y: usize| cpu[(y * raster.width as usize + x) * 4];
        assert!(
            red(19, 0) > red(19, 11).saturating_add(15),
            "the warp must visibly move the ramp"
        );
    }
    if kind == EffectType::DeadPixelFixer {
        let red = |x: usize| cpu[(11 * raster.width as usize + x) * 4];
        assert!(
            red(9) > red(14).saturating_add(20),
            "clone patch should apply the brighter donor"
        );
    }
    let max_error = cpu.iter().zip(&gpu).map(|(cpu, gpu)| cpu.abs_diff(*gpu)).max().unwrap();
    eprintln!(
        "{} production Export maximum error: {max_error} RGBA8 steps",
        kind.key()
    );
    assert!(max_error <= 1);
}

#[test]
#[ignore = "real GPU Export spatial recording qualification; run independently"]
fn abandoned_export_spatial_recording_does_not_change_next_frame() {
    use mondrian_effects::{
        compile_reference_render_graph, lower_effect_graph_to_gpu_pipeline,
        lower_effect_graph_to_gpu_plan, EffectGraphBuilderState, EffectRenderOp, TwirlGrade,
    };

    let _gpu_visual = GpuVisualExecutionGuard::activate();
    let mut runtime = ExportGpuExecutionRuntime::default();
    let sequence = Sequence::new("Export spatial restart");
    let color_context = sequence
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .expect("program color context");
    let boundary = export_output_boundary_from_context(&color_context).expect("Export output");
    let cancellation = ExecutionCancellationToken::new();
    let (width, height) = (9, 7);
    let working_color_space = color_context.working_color_space();
    let identity = Arc::new(
        lower_effect_graph_to_gpu_plan(
            &identity_compiled_effect_graph().expect("identity Effect graph"),
        )
        .expect("identity GPU plan"),
    );
    let mut builder = EffectGraphBuilderState::new();
    builder.append_unary(EffectRenderOp::Twirl {
        grade: TwirlGrade::new(135.0, 80.0, [4.5, 3.5]).expect("twirl parameters"),
    });
    let graph = compile_reference_render_graph(builder.finish()).expect("twirl graph");
    let spatial = GpuVisualSpatialPlan {
        pipeline: Arc::new(lower_effect_graph_to_gpu_pipeline(&graph).expect("twirl GPU plan")),
        auxiliary: Vec::new(),
    };
    let layer = |data, spatial_plan| {
        GpuVisualFrameElement::Source(Box::new(GpuVisualSourceLayer {
            source: GpuVisualFrameSource::Working(Arc::new(CpuColorFrame::working(
                WorkingRgbaF32Frame {
                    sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                    alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                    width,
                    height,
                    color_space: working_color_space,
                    data,
                },
            ))),
            opacity: 1.0,
            blend_mode: mondrian_core::BlendMode::Normal,
            transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            effect_plan: Arc::clone(&identity),
            spatial_plan,
            frame_seed: 0,
        }))
    };
    let gradient = (0..width * height)
        .map(|index| [(index % width) as f32 / (width - 1) as f32, 0.25, 0.0, 1.0])
        .collect::<Vec<_>>();
    let fresh = [layer(gradient.clone(), Some(spatial.clone()))];
    let identity_layer = [layer(gradient, None)];
    let abandoned = [layer(
        vec![[0.0, 0.0, 1.0, 1.0]; (width * height) as usize],
        Some(spatial),
    )];
    let request = |elements| GpuVisualFrameRequest {
        width,
        height,
        working_color_space,
        color_engine: color_context.engine().clone(),
        elements,
    };
    let read = |runtime: &mut ExportGpuExecutionRuntime, elements, expected_spatial_layers| {
        runtime.begin_visual_frame().expect("real Export GPU adapter");
        let ExportGpuExecutionRuntimeState::Ready { backend, .. } = &runtime.state else {
            panic!("Export GPU backend did not remain ready");
        };
        assert_eq!(backend.runtime.retained_frame_count(), 0);
        let frame = runtime.record_visual_node(request(elements), &cancellation).expect("record");
        assert_eq!(
            frame.compositing_diagnostics.spatial_effect_layers,
            expected_spatial_layers
        );
        runtime
            .execute_gpu_frame(
                &frame.output,
                &boundary,
                ExportDeliveryPixelContract::unmodified(ExportFrameContract::EncodedRgba8Unorm),
                &cancellation,
                &mut Vec::new(),
            )
            .expect("read back working output")
            .pipe_bytes
    };
    let control = read(&mut runtime, &identity_layer, 0);
    let expected = read(&mut runtime, &fresh, 1);
    assert_eq!(expected.len(), (width * height * 4) as usize);
    assert!(expected.chunks_exact(4).all(|pixel| pixel[3] == 255));
    assert_ne!(
        expected, control,
        "the spatial pass must affect the gradient"
    );

    runtime.begin_visual_frame().expect("begin abandoned frame");
    // A completed child has already submitted. The root still owns its encoder.
    runtime
        .record_visual_node(request(&abandoned), &cancellation)
        .expect("record child");
    let ExportGpuExecutionRuntimeState::Ready { backend, .. } = &mut runtime.state else {
        panic!("Export GPU backend did not remain ready");
    };
    let mut encoder = backend.context.device.create_command_encoder(&Default::default());
    let partial = backend
        .visual
        .as_ref()
        .expect("prepared recorder")
        .record(
            &mut backend.runtime,
            &backend.context.device,
            &backend.context.queue,
            &mut encoder,
            None,
            request(&abandoned),
        )
        .expect("record unpublished root");
    assert_eq!(partial.compositing_diagnostics.spatial_effect_layers, 1);
    drop(encoder);
    assert!(backend.runtime.retained_frame_count() > 0);

    assert_eq!(read(&mut runtime, &fresh, 1), expected);
}

#[test]
#[ignore = "real GPU Export spatial routing qualification; run independently"]
fn export_twirl_routes_on_actual_source_grid_and_retries_a_refusal() {
    use mondrian_effects::{instantiate_effect_node, EffectType};
    use mondrian_renderer::SpatialChainPreference;

    let _gpu_visual = GpuVisualExecutionGuard::activate();
    let raster = Resolution { width: 9, height: 7 };
    let mut child = Sequence::new("Twirl actual source grid");
    child.settings.resolution = raster;
    let time_base = child.time_base();
    let mut gradient = Clip::new_solid_color(
        AssetId::new(),
        mondrian_core::Color::BLACK,
        tt(0, time_base),
        tt(1, time_base),
    )
    .unwrap();
    let mut ramp = instantiate_effect_node(EffectType::Ramp).expect("registered Ramp");
    for (parameter, value) in [("start", [0.0_f32, 0.0]), ("end", [9.0, 0.0])] {
        ramp.apply_property_mutation(PropertyMutation::SetStaticValue {
            path: EffectType::Ramp.property_path(parameter),
            value: PropertyValue::Vec2(value.into()),
        })
        .expect("author Ramp");
    }
    gradient.add_effect_node(ramp);
    child.video_tracks[0].add_clip(gradient).unwrap();
    let mut root = Sequence::new("Twirl larger canvas");
    let canvas_size = Resolution { width: 12, height: 10 };
    root.settings.resolution = canvas_size;
    let mut nested = Clip::new_nested_sequence(child.id, tt(0, time_base), tt(1, time_base), None)
        .expect("nested picture");
    let mut effect = instantiate_effect_node(EffectType::Twirl).expect("registered Twirl");
    for (parameter, value) in [
        ("angle", 135.0),
        ("radius", 80.0),
        ("centre_x", 4.5),
        ("centre_y", 3.5),
    ] {
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Twirl.property_path(parameter),
                value: PropertyValue::Float(value),
            })
            .expect("author Twirl");
    }
    nested.add_effect_node(effect);
    root.video_tracks[0].add_clip(nested).unwrap();
    let mut timeline = TimelineExportSnapshot {
        sequence: root,
        sequences: vec![child],
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        sound_timecodes: Default::default(),
        prepared_execution: None,
        range: TimelineExportRange::EntireSequence,
    };
    let mut visual_session = captured_visual_session_for_test(&mut timeline);
    let color_context = timeline
        .sequence
        .settings
        .root_program_color_context(&timeline.color_environment)
        .unwrap();
    let cancellation = ExecutionCancellationToken::new();
    let render = |session: &mut ExportVisualRenderSession, allow_gpu, preference, alpha_mode| {
        session.resource_policy.opportunistic_gpu_acceleration = allow_gpu;
        session.composite_scratch.set_spatial_chain_preference(preference);
        let mut output = vec![255];
        let mut context = ExportFrameRenderContext {
            media: &timeline.media,
            color_environment: &timeline.color_environment,
            alpha_mode,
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
            &timeline,
            &mut context,
            &timeline.sequence,
            0,
            canvas_size,
            color_context.clone(),
            SequenceRenderTarget::Deliverable(&mut output),
        )
        .expect("production Export visual frame");
        output
    };
    let cpu = render(
        &mut visual_session,
        false,
        SpatialChainPreference::ForceCpu,
        ExportAlphaMode::Preserve,
    );
    assert_eq!(
        cpu.len(),
        (canvas_size.width * canvas_size.height * 4) as usize
    );
    assert!(cpu.chunks_exact(4).any(|pixel| pixel[0] > 128 && pixel[3] == 255));

    let retried = render(
        &mut visual_session,
        true,
        SpatialChainPreference::ForceCpu,
        ExportAlphaMode::Preserve,
    );
    let diagnostics = visual_session.visual_diagnostics();
    assert_eq!(diagnostics.gpu_visual_spatial_cpu_retries, 1);
    assert_eq!(
        diagnostics.gpu_visual_nodes_completed, 1,
        "the child already submitted"
    );
    assert_eq!(diagnostics.gpu_visual_output_readbacks, 0);

    let gpu = render(
        &mut visual_session,
        true,
        SpatialChainPreference::ForceGpu,
        ExportAlphaMode::Preserve,
    );
    let diagnostics = visual_session.visual_diagnostics();
    assert_eq!(diagnostics.gpu_visual_spatial_cpu_retries, 1);
    assert_eq!(diagnostics.gpu_visual_spatial_effect_layers, 1);
    assert_eq!(diagnostics.gpu_visual_output_readbacks, 1);
    for result in [&retried, &gpu] {
        assert_eq!(result.len(), cpu.len());
        let max_error = result.iter().zip(&cpu).map(|(gpu, cpu)| gpu.abs_diff(*cpu)).max().unwrap();
        eprintln!("Export Twirl maximum error: {max_error} RGBA8 steps");
        assert!(max_error <= 1, "RGBA8 maximum error was {max_error}");
    }
    let flattened = render(
        &mut visual_session,
        true,
        SpatialChainPreference::ForceGpu,
        ExportAlphaMode::FlattenBlack,
    );
    assert_eq!(flattened.len(), cpu.len());
    assert!(flattened.chunks_exact(4).all(|pixel| pixel[3] == 255));
}
