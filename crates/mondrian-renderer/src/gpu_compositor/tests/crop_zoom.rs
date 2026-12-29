use super::*;

#[test]
fn spatial_chain_crop_zoom_clips_each_tap_before_resampling() {
    use mondrian_core::{ImageSampling, PropertyValue, Rational, SampleAspectRatio, TimelineTime};
    use mondrian_effects::{
        apply_compiled_effect_graph_rgba_f32, compile_clip_effect_graph, instantiate_effect_node,
        lower_effect_graph_to_gpu_pipeline, EffectFloatFrameView, EffectType, EffectValueFormat,
        EffectWorkingPrecision,
    };
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("real GPU adapter for crop zoom parity");
    let extent = EffectFrameExtent::new(23, 17);
    let [width, height] = [extent.width(), extent.height()];
    let space = WorkingColorSpace::LinearRec709;
    let sampling = ImageSampling::new(
        SampleAspectRatio::new(2, 1).unwrap(),
        [Rational::new(3, 4), Rational::new(1, 2)],
    )
    .unwrap();
    let mut pixels = spatial_test_pixels(width, height);
    pixels[10 * width as usize + 9] = [4.5, 2.0, 0.25, 1.0];
    let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
        width,
        height,
        sampling,
        color_space: space,
        alpha: ColorFrameAlpha::StraightCoverage,
        data: pixels.clone(),
    });
    let kind = EffectType::Crop;
    for (edges, feather, empty) in [
        ([0., 0., 0., 0.], 3., false),
        ([12.5, 6., 23.5, 17.], 0., false),
        ([12.5, 6., 23.5, 17.], 2.25, false),
        ([65., 0., 40., 0.], 3., true),
    ] {
        let [left, top, right, bottom] = edges;
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        for (key, value) in [
            ("left", PropertyValue::Float(left)),
            ("top", PropertyValue::Float(top)),
            ("right", PropertyValue::Float(right)),
            ("bottom", PropertyValue::Float(bottom)),
            ("zoom", PropertyValue::Bool(true)),
            ("feather", PropertyValue::Float(feather)),
        ] {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        let graph = compile_clip_effect_graph(&[effect], &[], TimelineTime::ZERO, space).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
            .unwrap()
            .with_image_sampling(sampling);
        let dci = crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
        assert_eq!(dci.spatial_passes, 1);
        assert_eq!(dci.scratch_texture_request(), 0);

        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let reference = apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(extent, format, sampling, &pixels),
            &graph,
            0,
        )
        .unwrap();
        assert_eq!(reference.pixels().iter().all(|p| *p == [0.; 4]), empty);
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
        assert_eq!(diagnostics.spatial_scratch_textures_peak, 0);
        let error = max_spatial_float_error(reference.pixels(), &actual);
        eprintln!("Crop zoom {edges:?}, feather {feather}, Float32 absolute error {error:.9e}");
        assert_spatial_chain_matches(reference.pixels(), &actual);
    }
}
