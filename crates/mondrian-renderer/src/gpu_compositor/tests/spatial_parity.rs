use super::*;
use mondrian_effects::{
    apply_compiled_effect_graph_rgba_f32, compile_reference_render_graph,
    lower_effect_graph_to_gpu_pipeline, EffectFloatFrameView, EffectGraphBuilderState,
    EffectRenderOp, EffectValueFormat, EffectWorkingPrecision,
};

pub(super) fn compare(
    context: &crate::GpuContext,
    extent: EffectFrameExtent,
    op: EffectRenderOp,
    draws: u32,
    visible: bool,
    check_dci: impl FnOnce(&crate::spatial_driver::GpuSpatialChainPlan),
) {
    compare_graph(context, extent, &[op], draws, visible, check_dci);
}

pub(super) fn compare_graph(
    context: &crate::GpuContext,
    extent: EffectFrameExtent,
    ops: &[EffectRenderOp],
    draws: u32,
    visible: bool,
    check_dci: impl FnOnce(&crate::spatial_driver::GpuSpatialChainPlan),
) {
    let mut builder = EffectGraphBuilderState::new();
    for op in ops {
        builder.append_unary(op.clone());
    }
    let graph = compile_reference_render_graph(builder.finish()).unwrap();
    compare_compiled(context, extent, &graph, draws, visible, check_dci);
}

pub(super) fn compare_compiled(
    context: &crate::GpuContext,
    extent: EffectFrameExtent,
    graph: &mondrian_effects::CompiledEffectGraph,
    draws: u32,
    visible: bool,
    check_dci: impl FnOnce(&crate::spatial_driver::GpuSpatialChainPlan),
) {
    let (width, height) = (extent.width(), extent.height());
    let space = WorkingColorSpace::LinearRec709;
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let mut pixels = spatial_test_pixels(width, height);
    for (index, pixel) in pixels.iter_mut().enumerate() {
        pixel[3] = (index % 5) as f32 * 0.25;
    }
    pixels[0] = [3., 0., -0.2, 0.];
    if let Some(hdr) = pixels.get_mut(1) {
        *hdr = [2.5, -0.125, 1.25, 0.25];
    }
    let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
        width,
        height,
        sampling,
        color_space: space,
        alpha: ColorFrameAlpha::StraightCoverage,
        data: pixels.clone(),
    });
    let pipeline = lower_effect_graph_to_gpu_pipeline(graph).unwrap().with_image_sampling(sampling);
    let plan = crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, width, height).unwrap();
    assert_eq!(plan.spatial_passes, draws);
    assert_eq!(plan.scratch_texture_request(), 0);
    let dci = crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
    assert_eq!(dci.scratch_texture_request(), 0);
    check_dci(&dci);
    let expected = apply_compiled_effect_graph_rgba_f32(
        EffectFloatFrameView::new(extent, format, sampling, &pixels),
        graph,
        0,
    )
    .unwrap();
    assert!(max_spatial_float_error(expected.pixels(), &pixels) > 0.1);
    let composed: Vec<_> = expected
        .pixels()
        .iter()
        .map(|p| mondrian_effects::blend_rgba_f32_pixel([0.; 4], *p, 1., BlendMode::Normal))
        .collect();
    // A hidden RGB value disappears over black even under an identity op.
    // Require a visible change as well as a nontrivial raw output.
    for pixel in &mut pixels {
        if pixel[3] == 0. {
            *pixel = [0.; 4];
        }
    }
    assert!(max_spatial_float_error(&composed, &pixels) > 0.1);
    assert_eq!(composed.iter().any(|p| p[3] > 0.), visible);
    let (actual, diagnostics) = readback_spatial_test_composite_with_diagnostics(
        context,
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
    let error = max_spatial_float_error(&composed, &actual);
    eprintln!("{:?} {width}x{height}: {error:e}", pipeline.stages());
    assert_spatial_chain_matches(&composed, &actual);
}
