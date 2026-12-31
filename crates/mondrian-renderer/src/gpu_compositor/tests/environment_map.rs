use super::*;

#[test]
fn spatial_chain_environment_map_three_charts_and_independent_raster() {
    use mondrian_core::{ImageSampling, PropertyValue, Rational, SampleAspectRatio, TimelineTime};
    use mondrian_effects::{
        apply_compiled_effect_graph_rgba_f32, compile_clip_effect_graph,
        environment_map::{EnvironmentCamera, EnvironmentMapGrade, EnvironmentMapping},
        instantiate_effect_node, lower_effect_graph_to_gpu_pipeline, AuxiliaryRole,
        AuxiliarySampling, EffectFloatFrameView, EffectRenderOp, EffectType, EffectValueFormat,
        EffectWorkingPrecision,
    };
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("real device for environment projection");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let space = WorkingColorSpace::LinearRec709;
    let sampling = ImageSampling::new(
        SampleAspectRatio::new(2, 1).unwrap(),
        [Rational::new(3, 4), Rational::new(1, 2)],
    )
    .unwrap();
    let extent = EffectFrameExtent::new(27, 36);
    let (width, height) = (extent.width(), extent.height());
    let mut pixels = spatial_test_pixels(width, height);
    pixels[12 * width as usize + 13] = [3.2, -1., 0.25, 0.025];
    let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
        width,
        height,
        sampling,
        color_space: space,
        alpha: ColorFrameAlpha::StraightCoverage,
        data: pixels.clone(),
    });
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let camera = EnvironmentCamera::from_world_from_camera(
        [[0.8, 0., 0.6], [0., 1., 0.], [-0.6, 0., 0.8]],
        112.,
    )
    .unwrap();
    for (layout, pan, distortion, filtered) in [
        ("equirectangular", 144., 500., false),
        ("equirectangular", 137., -200., true),
        ("angular_probe", 24.5, 203., false),
        ("vertical_cross", -714., -47., false),
    ] {
        let kind = EffectType::EnvironmentMap;
        let mut node = instantiate_effect_node(kind.clone()).unwrap();
        for (key, value) in [
            ("mapping", PropertyValue::Enum(layout.into())),
            ("horizontal_pan", PropertyValue::Float(pan)),
            ("lens_distortion", PropertyValue::Float(distortion)),
            ("filter_environment", PropertyValue::Bool(filtered)),
        ] {
            node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        let graph = compile_clip_effect_graph(&[node], &[], TimelineTime::ZERO, space)
            .unwrap()
            .bind_scene_camera(camera);
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
            .unwrap()
            .with_image_sampling(sampling);
        let dci = crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
        assert_eq!(dci.spatial_passes, 1);
        assert_eq!(dci.scratch_texture_request(), 0);
        assert_eq!(dci.scratch_bytes, 80);
        let reference = apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(extent, format, sampling, &pixels),
            &graph,
            0,
        )
        .unwrap();
        assert!(reference.pixels().iter().any(|p| p[3] > 0.25));
        assert!(max_spatial_float_error(reference.pixels(), &pixels) > 0.1);
        let (actual, diagnostics) = readback_spatial_test_composite_with_diagnostics(
            &context,
            &[GpuCompositeSpatialLayer {
                layer: spatial_test_layer(&frame),
                spatial_plan: Some(&pipeline),
            }],
            width,
            height,
            space,
        );
        assert_eq!(diagnostics.spatial_effect_passes, 1);
        assert_eq!(diagnostics.cpu_fallback_composites, 0);
        let error = max_spatial_float_error(reference.pixels(), &actual);
        assert!(error <= 1e-4, "{layout}: {error:e}");
        assert_spatial_chain_matches(reference.pixels(), &actual);
    }
    let cases = [false, true].into_iter().map(|filtered| {
        let grade =
            EnvironmentMapGrade::new(EnvironmentMapping::Equirectangular, -120., filtered, 32.)
                .unwrap()
                .with_camera(camera);
        (
            EffectRenderOp::EnvironmentMap { grade: std::sync::Arc::new(grade) },
            AuxiliarySampling::PRIMARY_GRID_LINEAR_CLAMP,
            [1., 0., 0., 0., 1., 0.],
        )
    });
    assert_auxiliary_texture_cases(&context, AuxiliaryRole::Map, cases);
}
