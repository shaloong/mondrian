use super::*;
use mondrian_effects::{
    EffectRenderOp, InvertChannels, MagnifyGrade, MagnifyScaling, MagnifyShape,
};

#[test]
fn spatial_chain_magnify_composites_the_full_asymmetric_lens_at_the_layer_origin() {
    use mondrian_core::ImageSampling;
    use mondrian_effects::{
        apply_compiled_effect_graph_rgba_f32, compile_reference_render_graph,
        lower_effect_graph_to_gpu_pipeline, EffectFloatFrameView, EffectGraphBuilderState,
        EffectValueFormat, EffectWorkingPrecision,
    };
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("hardware required for magnify");
    assert_ne!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::Cpu
    );
    let extent = EffectFrameExtent::new(31, 19);
    let pixels: Vec<_> = (0..31 * 19)
        .map(|i| [i as f32 / 123., -0.25, 0.3, 0.25 + (i % 4) as f32 / 4.])
        .collect();
    let space = WorkingColorSpace::LinearRec709;
    let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
        width: extent.width(),
        height: extent.height(),
        sampling: ImageSampling::UNIT_SQUARE,
        alpha: ColorFrameAlpha::StraightCoverage,
        color_space: space,
        data: pixels.clone(),
    });
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    for shape in [MagnifyShape::Circle, MagnifyShape::Square] {
        let grade = MagnifyGrade::new(
            [1.25, 2.5],
            17.,
            4.,
            2.5,
            0.81,
            shape,
            MagnifyScaling::Supersample4,
            BlendMode::Normal,
        )
        .unwrap()
        .with_layer_resize(1.)
        .unwrap();
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::Magnify { grade });
        let graph = compile_reference_render_graph(builder.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let bounds = graph.output_raster_bounds(extent).unwrap();
        assert_eq!(bounds.origin(), [-7, -5]);
        assert_eq!(bounds.extent(), EffectFrameExtent::new(38, 24));
        let plan = crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 31, 19).unwrap();
        assert_eq!(plan.output_bounds, bounds);
        assert_eq!(plan.scratch_bytes, 32 * (1 + 38 + 24));
        let expected = apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(extent, format, ImageSampling::UNIT_SQUARE, &pixels),
            &graph,
            0,
        )
        .unwrap();
        assert_eq!(expected.extent(), bounds.extent());
        assert!(expected.pixels()[..38 * 5].iter().any(|p| p[3] > 0.1));
        let mut layer = spatial_test_layer(&frame);
        layer.transform[2] = 7.;
        layer.transform[5] = 5.;
        let (actual, d) = readback_spatial_test_composite_with_diagnostics(
            &context,
            &[GpuCompositeSpatialLayer { layer, spatial_plan: Some(&pipeline) }],
            38,
            24,
            space,
        );
        assert_eq!(d.spatial_effect_passes, 1);
        assert_eq!(d.spatial_scratch_textures_peak, 0);
        assert_eq!(d.cpu_fallback_composites, 0);
        assert_eq!(actual.len(), expected.pixels().len());
        assert!(actual.iter().flatten().all(|v| v.is_finite()));
        let error = max_spatial_float_error(expected.pixels(), &actual);
        assert!(error <= 1e-4, "{shape:?} composite error {error:e}");
    }
}

#[test]
fn spatial_chain_magnify_agrees_with_the_compiled_graph_for_every_lens_blend() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for magnify");
    let mut tested = 0;
    for mode in mondrian_core::display_labels::blend_mode_options()
        .iter()
        .filter_map(|item| item.mode)
        .filter(|mode| mondrian_effects::magnify::is_declared_blend_mode(*mode))
    {
        let grade = MagnifyGrade::new(
            [31.25, 24.375],
            66.,
            2.125,
            6.5,
            0.73,
            MagnifyShape::Circle,
            MagnifyScaling::Supersample4,
            mode,
        )
        .unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(63, 51),
            EffectRenderOp::Magnify { grade },
            1,
            true,
            |plan| {
                assert_eq!(plan.scratch_bytes, 32 * (1 + 4096 + 2160));
            },
        );
        tested += 1;
    }
    assert_eq!(tested, 22);
}

#[test]
fn spatial_chain_magnify_orders_point_stages_and_preserves_fractional_positions_at_8k() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for magnify");
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        EffectRenderOp::Magnify {
            grade: MagnifyGrade::new(
                [7284.125, 0.],
                4000.,
                1.375,
                100.,
                1.,
                MagnifyShape::Square,
                MagnifyScaling::Supersample2,
                BlendMode::Normal,
            )
            .unwrap(),
        },
        EffectRenderOp::Invert {
            channels: InvertChannels::Rgb,
            blend_with_original: 0.25,
        },
    ];
    super::spatial_parity::compare_graph(
        &context,
        EffectFrameExtent::new(8192, 1),
        &ops,
        1,
        true,
        |plan| {
            assert_eq!(plan.point_stages, 2);
            assert_eq!(plan.spatial_passes, 1);
        },
    );
}
