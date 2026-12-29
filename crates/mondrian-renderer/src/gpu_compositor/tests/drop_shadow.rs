use super::*;
use mondrian_effects::{
    apply_compiled_effect_graph_rgba_f32, compile_reference_render_graph,
    lower_effect_graph_to_gpu_pipeline, DropShadowGrade, EffectFloatFrameView,
    EffectGraphBuilderState, EffectRenderOp, EffectValueFormat, EffectWorkingPrecision,
};

#[test]
fn spatial_chain_drop_shadow_keeps_constant_color_for_hard_and_soft_masks() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for shadow parity");
    let space = WorkingColorSpace::LinearRec709;
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    for (width, height, softness, only, distance, draws) in [
        (19, 11, 0., false, 3.75, 1),
        (19, 11, 0.5, true, 1.25, 1),
        (19, 11, 1.5, true, 1.25, 8),
        (53, 23, 9.25, false, 3.75, 8),
        (1, 65, 66.5, false, 0., 11),
        (103, 71, 65.25, true, 4., 14),
        (103, 71, 79.5, false, 4., 14),
        (103, 71, 30000., true, 0., 14),
        (19, 11, 4., true, 4000., 8),
    ] {
        let grade = DropShadowGrade::new(
            mondrian_core::Color { r: 2.5, g: 0.25, b: 0.8, a: 1. },
            173.,
            123.,
            distance,
            softness,
            only,
        )
        .unwrap();
        let extent = EffectFrameExtent::new(width, height);
        let mut pixels = spatial_test_pixels(width, height);
        for (index, pixel) in pixels.iter_mut().enumerate() {
            pixel[3] = (index % 5) as f32 * 0.25;
        }
        pixels[0] = [3., 0., -0.2, 0.];
        let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            sampling,
            color_space: space,
            alpha: ColorFrameAlpha::StraightCoverage,
            data: pixels.clone(),
        });
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::DropShadow { grade });
        let graph = compile_reference_render_graph(builder.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let plan = crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, width, height).unwrap();
        assert_eq!(plan.spatial_passes, draws);
        assert_eq!(plan.scratch_texture_request(), 0);
        let dci = crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
        assert_eq!(dci.scratch_texture_request(), 0);
        assert_eq!(
            dci.scratch_bytes,
            if softness <= 0.5 {
                48
            } else {
                let blocks = if softness >= 64. {
                    128 * 2160 + 4096 * 67
                } else {
                    0
                };
                (4096 * 2160 * 2 + blocks) * 4 + u64::from(dci.spatial_passes) * 48
            }
        );
        let expected = apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(extent, format, sampling, &pixels),
            &graph,
            0,
        )
        .unwrap();
        assert!(max_spatial_float_error(expected.pixels(), &pixels) > 0.1);
        assert_eq!(
            expected.pixels().iter().any(|p| p[3] > 0.),
            distance < 4000.
        );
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
        assert_eq!(diagnostics.spatial_effect_passes, u64::from(draws));
        assert_eq!(diagnostics.cpu_fallback_composites, 0);
        let error = max_spatial_float_error(expected.pixels(), &actual);
        eprintln!(
            "Drop shadow {width}x{height}, softness {softness}, shadow only {only}: {error:e}"
        );
        assert_spatial_chain_matches(expected.pixels(), &actual);
    }
}
