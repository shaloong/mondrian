use super::*;
use crate::{particle_system_gpu::ParticleGpu, spatial_driver::gpu_spatial_chain_plan};
use mondrian_core::{
    Color, ImageSampling, PropertyValue, Rational, SampleAspectRatio, TimelineTime,
};
use mondrian_effects::{
    apply_compiled_effect_graph_rgba_f32, instantiate_effect_node,
    lower_effect_graph_to_gpu_pipeline, EffectFloatFrameView, EffectFrameExtent, EffectType,
    EffectValueFormat, EffectWorkingPrecision, PreparedEffectProgram,
};

#[tokio::test]
async fn spatial_chain_radio_waves_profiles_match_raw_and_composited_coverage() {
    let gpu = crate::GpuContext::new_without_float32_filterable_for_test()
        .await
        .expect("GPU for wave strokes");
    assert!(matches!(
        gpu.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let executor = ParticleGpu::new(&gpu.device);
    let (width, height) = (61, 39);
    let extent = EffectFrameExtent::new(width, height);
    let sampling = ImageSampling::new(
        SampleAspectRatio::new(4, 3).unwrap(),
        [Rational::new(1, 2), Rational::new(2, 3)],
    )
    .unwrap();
    let space = WorkingColorSpace::LinearRec709;
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let pixels = vec![[0.; 4]; (width * height) as usize];
    let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
        width,
        height,
        sampling,
        alpha: ColorFrameAlpha::StraightCoverage,
        color_space: space,
        data: pixels.clone(),
    });
    let source = key_cleaner_upload(&gpu, &pixels, width, height);
    let target = key_cleaner_scratch(&gpu, width, height, 1);
    let mut circular_coverage = None;
    for (shape, profile, quality, sides) in [
        ("circle", "square", 1_u64, 5.),
        ("polygon", "triangle", 2, 5.),
        ("star", "saw_out", 3, 5.),
        ("star", "saw_in", 4, 5.),
        ("polygon", "gaussian", 7, 5.),
        ("circle", "sine", 11, 5.),
        ("star", "bell", 16, 5.),
        ("polygon", "square", 1, 64.),
        ("polygon", "square", 1, 65.),
        ("polygon", "square", 1, 128.),
        ("mask", "saw_out", 3, 5.),
        ("star", "triangle", 3, 7.),
    ] {
        let kind = EffectType::RadioWaves;
        let mut mask = mondrian_effects::MaskComponent::new(
            "Wave".into(),
            mondrian_effects::MaskEvaluation {
                shape: mondrian_effects::MaskShape::Rectangle {
                    x: 0.,
                    y: 0.,
                    width: 0.8,
                    height: 0.5,
                    corner_radius: 0.,
                },
                ..Default::default()
            },
        );
        mask.participation = mondrian_core::mask_data::MaskParticipation::EffectOnly;
        let curved = shape == "star" && sides == 7.;
        let mut node = instantiate_effect_node(kind.clone()).unwrap();
        for (key, value) in [
            ("profile", PropertyValue::Enum(profile.into())),
            ("render_quality", PropertyValue::Enum(quality.to_string())),
            ("reflection", PropertyValue::Float(0.63)),
            ("shape", PropertyValue::Enum(shape.into())),
            (
                "mask",
                PropertyValue::MaskReference((shape == "mask").then_some(mask.id)),
            ),
            (
                "curve_size",
                PropertyValue::Float(if curved { 0.8 } else { 0. }),
            ),
            ("curve_bend", PropertyValue::Float(0.25)),
            ("sides", PropertyValue::Float(sides)),
            ("orientation", PropertyValue::Float(27.)),
            ("expansion", PropertyValue::Float(27.)),
            ("position", PropertyValue::Vec2(glam::Vec2::new(8.25, 7.75))),
            (
                "color",
                PropertyValue::Color(Color { r: 1.7, g: -0.2, b: 0.32, a: 0.8 }),
            ),
        ] {
            node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        let graph = PreparedEffectProgram::prepare(&[node], &[mask], space)
            .unwrap()
            .evaluate(TimelineTime::new(7, 4).unwrap())
            .unwrap();
        let lowered = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        assert!(lowered.requires_image_sampling());
        let pipeline = lowered.with_image_sampling(sampling);
        let plan = gpu_spatial_chain_plan(&pipeline, width, height).unwrap();
        let dci = gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
        for (plan, tiles) in [(&plan, 4 * 3), (&dci, 256 * 135)] {
            assert_eq!(plan.spatial_passes, 1);
            assert_eq!(plan.scratch_texture_request(), 0);
            assert_eq!(plan.particle_systems.len(), 1);
            let layout = &plan.particle_systems[&0];
            let (device, cpu) = layout.coverage_work();
            assert_eq!(device, cpu);
            assert!(device > 0);
            let geometry = if curved {
                16
            } else if shape == "mask" {
                4
            } else {
                0
            };
            let candidates = device / (quality * 256 * geometry.max(1));
            // Direct mark plus left and top echoes, one shared grid, CSR and uniform.
            assert_eq!(
                layout.payload_bytes(),
                3 * 64 + (quality + geometry) * 16 + 4 * (tiles + 1 + candidates) + 32
            );
        }
        let expected = apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(extent, format, sampling, &pixels),
            &graph,
            0,
        )
        .unwrap();
        assert!(expected.pixels().iter().any(|p| p[3] > 0.2));
        assert!(expected.pixels().contains(&[0.; 4]));
        let mut encoder =
            gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        executor
            .record(
                &gpu.device,
                &mut encoder,
                &source,
                &target[0],
                &plan.particle_systems[&0],
                None,
            )
            .unwrap();
        gpu.queue.submit(Some(encoder.finish()));
        let raw = key_cleaner_readback(&gpu, &target[0], width, height);
        if shape == "circle" && profile == "square" {
            circular_coverage = Some(raw.clone());
        } else if shape == "polygon" && profile == "square" {
            // Merely matching the CPU would not detect both paths sending
            // the same circular record for high-order polygons.
            let circle = circular_coverage.as_ref().unwrap();
            assert!(
                max_spatial_float_error(circle, &raw) > 1e-4,
                "collapsed {sides} sides into a circle"
            );
        }
        let layers = [GpuCompositeSpatialLayer {
            layer: spatial_test_layer(&frame),
            spatial_plan: Some(&pipeline),
        }];
        let (actual, diagnostics) =
            readback_spatial_test_composite_with_diagnostics(&gpu, &layers, width, height, space);
        assert_eq!(diagnostics.spatial_effect_passes, 1);
        assert_eq!(diagnostics.spatial_scratch_textures_peak, 0);
        assert_eq!(diagnostics.cpu_fallback_composites, 0);
        for (label, image) in [("raw", raw), ("composite", actual)] {
            assert!(image.iter().flatten().all(|v| v.is_finite()));
            let error = max_spatial_float_error(expected.pixels(), &image);
            eprintln!("Radio Waves {shape} {profile} sides={sides} n={quality} {label} max error {error:e}");
            assert!(error <= 1e-4);
        }
    }
}

#[tokio::test]
async fn spatial_chain_radio_waves_selects_the_live_image_contour_on_device() {
    use mondrian_core::{AssetId, VisualSourceReference};
    use mondrian_effects::{
        AuxiliaryFloatFrame, AuxiliaryFloatInput, AuxiliaryPolicy, AuxiliaryResolution,
        EffectExecutionSession, EffectProcessorControl,
    };
    let gpu = crate::GpuContext::new_without_float32_filterable_for_test()
        .await
        .expect("GPU for image wave contours");
    let executor = ParticleGpu::new(&gpu.device);
    let (width, height) = (64, 64);
    let extent = EffectFrameExtent::new(width, height);
    let sampling = ImageSampling::UNIT_SQUARE;
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let pixels = vec![[0.4; 4]; (width * height) as usize];
    let primary = EffectFloatFrameView::new(extent, format, sampling, &pixels);
    let mut picture = vec![[1., 0., 0., 0.]; 96 * 48];
    for y in 7..28 {
        for x in 7..40 {
            picture[y * 96 + x] = [1.; 4];
        }
    }
    for y in 18..43 {
        for x in 64..88 {
            picture[y * 96 + x] = [1.; 4];
        }
    }
    let texels =
        EffectFloatFrameView::new(EffectFrameExtent::new(96, 48), format, sampling, &picture);
    let mut raster =
        AuxiliaryFloatFrame::new(texels, AuxiliaryPolicy::new(AuxiliaryResolution::Authored));
    raster.transform = [-1., 0., 1., 0., 1., 0.];
    let source = key_cleaner_upload(&gpu, &pixels, width, height);
    let texture = key_cleaner_upload(&gpu, &picture, 96, 48);
    let target = key_cleaner_scratch(&gpu, width, height, 1);
    let mut previous: Option<Vec<[f32; 4]>> = None;
    for ordinal in 1..=3 {
        let kind = EffectType::RadioWaves;
        let mut node = instantiate_effect_node(kind.clone()).unwrap();
        for (key, value) in [
            ("shape", PropertyValue::Enum("image".into())),
            ("value_channel", PropertyValue::Enum("alpha".into())),
            ("contour", PropertyValue::Int(ordinal)),
            ("tolerance", PropertyValue::Float(0.25)),
            ("pre_blur", PropertyValue::Float(1.5)),
            ("position", PropertyValue::Vec2(glam::Vec2::splat(32.))),
            ("expansion", PropertyValue::Float(36.)),
            (
                "source_layer",
                PropertyValue::VisualSource(VisualSourceReference::Asset {
                    asset_id: AssetId::new(),
                    retime: Default::default(),
                }),
            ),
        ] {
            node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        let graph = PreparedEffectProgram::prepare(&[node], &[], WorkingColorSpace::LinearRec709)
            .unwrap()
            .evaluate(TimelineTime::new(7, 4).unwrap())
            .unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
            .unwrap()
            .with_image_sampling(sampling);
        let plan = crate::spatial_driver::gpu_spatial_chain_plan_with_auxiliary(
            &pipeline,
            width,
            height,
            &[0],
        )
        .unwrap();
        assert_eq!(plan.spatial_passes, 1);
        let expected = EffectExecutionSession::default()
            .apply_compiled_rgba_f32_with_auxiliary(
                primary,
                &graph,
                0,
                &[AuxiliaryFloatInput { slot: 0, raster }],
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        let mut encoder =
            gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        executor
            .record(
                &gpu.device,
                &mut encoder,
                &source,
                &target[0],
                &plan.particle_systems[&0],
                Some(crate::multi_source_gpu::SourceRaster {
                    texture: &texture,
                    sampling,
                    transform: raster.transform,
                }),
            )
            .unwrap();
        gpu.queue.submit(Some(encoder.finish()));
        let raw = key_cleaner_readback(&gpu, &target[0], width, height);
        assert!(raw.iter().flatten().all(|v| v.is_finite()));
        if ordinal == 3 {
            assert!(raw.iter().all(|p| *p == [0.; 4]));
        } else {
            assert!(raw.iter().any(|p| p[3] > 0.9));
            if let Some(ref prior) = previous {
                assert!(max_spatial_float_error(prior, &raw) > 0.5);
            }
        }
        let error = max_spatial_float_error(expected.pixels(), &raw);
        eprintln!("Radio Waves image contour {ordinal} max error {error:e}");
        assert!(error <= 1e-4);
        previous = Some(raw);
    }
}
