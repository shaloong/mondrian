use super::*;
use mondrian_core::{Color, PropertyValue, TimelineTime};
use mondrian_effects::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    CompiledEffectGraph, EffectType, PaintBucketGrade,
};

fn authored(grade: PaintBucketGrade) -> std::sync::Arc<CompiledEffectGraph> {
    let kind = EffectType::PaintBucket;
    let mut node = instantiate_effect_node(kind.clone()).unwrap();
    let [r, g, b, a] = grade.color();
    let option = |code: u8| PropertyValue::Enum(code.to_string());
    for (id, value) in [
        (
            "fill_point",
            PropertyValue::Vec2(glam::Vec2::from_array(grade.fill_point())),
        ),
        ("fill_selector", option(grade.fill_selector())),
        ("tolerance", PropertyValue::Float(grade.tolerance())),
        (
            "view_threshold",
            PropertyValue::Float(grade.view_threshold()),
        ),
        ("stroke", option(grade.stroke())),
        ("context", PropertyValue::Float(grade.context())),
        ("invert_fill", PropertyValue::Float(grade.invert_fill())),
        ("color", PropertyValue::Color(Color { r, g, b, a })),
        ("opacity", PropertyValue::Float(grade.opacity())),
        ("blend_mode", option(grade.blend_mode())),
    ] {
        node.set_static_value_by_parameter(&kind.parameter_id(id).unwrap(), value)
            .unwrap();
    }
    let graph = compile_clip_effect_graph(
        &[node],
        &[],
        TimelineTime::ZERO,
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    assert!(
        matches!(pipeline.stages(), [EffectGpuStage::Spatial {pass:EffectGpuSpatialPass::PaintBucket{grade:actual},..}] if *actual==grade)
    );
    graph
}

#[test]
fn paint_bucket_storage_is_reused_after_resolving_the_mask() {
    use crate::spatial_driver::{gpu_spatial_chain_plan, GpuSpatialChainBlocker};
    let grade = PaintBucketGrade::new([0., 0.], 1, 10., 0., 2, 40., 0., [1.; 4], 100., 2).unwrap();
    let plan = lower_effect_graph_to_gpu_pipeline(&authored(grade)).unwrap();
    let dci = gpu_spatial_chain_plan(&plan, 4096, 2160).unwrap();
    assert_eq!(dci.spatial_passes, 13);
    assert_eq!(dci.scratch_bytes, 70_779_280);
    assert_eq!(dci.scratch_texture_request(), 0);
    assert!(matches!(gpu_spatial_chain_plan(&plan,4096,4096),
        Err(GpuSpatialChainBlocker::ScratchBudgetExceeded{required_bytes,..})
            if required_bytes==4096*4096*(2*16+2*4)+400));
}

#[test]
fn spatial_chain_paint_bucket_runs_complete_authored_graphs_without_cpu_fallback() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for paint bucket");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let make = |point, selector, tol, preview, stroke, radius, mode| {
        PaintBucketGrade::new(
            point,
            selector,
            tol,
            preview,
            stroke,
            radius,
            0.,
            [0.25, 0.95, 0.06, 0.75],
            74.,
            mode,
        )
        .unwrap()
    };
    for (grade, draws, dci_draws, bytes) in [
        // 37x29 has three merges from the 8x8 local tiles. 4K has nine.
        (make([0., 0.], 1, 254., 0., 1, 0., 1), 6, 12, 70_779_280),
        (make([0., 0.], 1, 254., 0., 2, 4.25, 3), 7, 13, 70_779_280),
        (make([1.5, 0.], 2, 254., 0., 3, 0., 22), 5, 11, 35_389_840),
        (make([0., 0.], 1, 254.5, 0., 1, 0., 1), 2, 2, 35_389_840),
        (make([0., 0.], 5, 0., 0.7, 1, 3., 2), 2, 2, 35_389_840),
        (make([0., 0.], 5, 255., 0., 5, 3., 2), 3, 3, 70_779_280),
        (make([0., 0.], 5, 255., 0., 2, 0., 2), 1, 1, 404),
        (make([-0.25, 0.], 1, 255., 0.45, 2, 20., 1), 1, 1, 404),
    ] {
        super::spatial_parity::compare_compiled(
            &context,
            EffectFrameExtent::new(37, 29),
            &authored(grade),
            draws,
            true,
            |plan| {
                assert_eq!(plan.spatial_passes, dci_draws);
                assert_eq!(plan.scratch_bytes, bytes);
            },
        );
    }
}
