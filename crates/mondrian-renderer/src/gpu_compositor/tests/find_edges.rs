use super::*;
use mondrian_effects::{EffectRenderOp, FindEdgesGrade, InvertChannels};

fn detector(blend: f32, invert: bool) -> EffectRenderOp {
    EffectRenderOp::FindEdges { grade: FindEdgesGrade::new(blend, invert).unwrap() }
}
fn hardware_context() -> std::sync::Arc<crate::GpuContext> {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for Find Edges parity");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "Find Edges requires a physical GPU: {adapter:?}"
    );
    context
}

#[test]
fn spatial_chain_find_edges_preserves_coverage_without_intermediate_planes() {
    let context = hardware_context();
    for (width, height, blend, invert) in [
        (1, 131, 0., false),
        (129, 1, 0.25, true),
        (2, 129, 0.125, false),
        (135, 77, 0., true),
        (121, 59, 0.35, false),
        (141, 73, 0.5, true),
    ] {
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(width, height),
            detector(blend, invert),
            1,
            true,
            |plan| {
                assert_eq!(plan.spatial_passes, 1);
                assert_eq!(plan.scratch_bytes, 80);
            },
        );
    }
}

#[test]
fn spatial_chain_find_edges_preserves_point_stage_order() {
    let context = hardware_context();
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        detector(0.25, true),
        EffectRenderOp::Invert {
            channels: InvertChannels::Rgb,
            blend_with_original: 0.25,
        },
    ];
    super::spatial_parity::compare_graph(
        &context,
        EffectFrameExtent::new(169, 111),
        &ops,
        1,
        true,
        |plan| {
            assert_eq!(plan.point_stages, 2);
            assert_eq!(plan.spatial_passes, 1);
        },
    );
}
