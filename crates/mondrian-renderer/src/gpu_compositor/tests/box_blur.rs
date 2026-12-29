use super::*;
use mondrian_effects::{BoxBlurDirection as Direction, EffectRenderOp, InvertChannels};

#[test]
fn spatial_chain_box_blur_reuses_one_intermediate_across_all_iterations() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for box blur");
    for (radius, iterations, direction, repeat_edge_pixels, draws) in [
        (0.375, 1, Direction::Horizontal, false, 1),
        (8.5, 3, Direction::HorizontalAndVertical, true, 6),
        (63.875, 3, Direction::Vertical, true, 3),
        (64., 1, Direction::Horizontal, false, 1),
        (79.5, 5, Direction::Vertical, false, 5),
        (128.5, 3, Direction::HorizontalAndVertical, true, 6),
        (30000., 50, Direction::HorizontalAndVertical, true, 100),
    ] {
        let op = EffectRenderOp::BoxBlur { radius, iterations, direction, repeat_edge_pixels };
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(269, 143),
            op,
            draws,
            true,
            |plan| {
                let uniforms = u64::from(draws.min(4)) * if radius >= 64. { 32 } else { 80 };
                let intermediate = if draws == 1 { 0 } else { 4096 * 2160 * 16 };
                assert_eq!(plan.spatial_passes, draws);
                assert_eq!(plan.scratch_bytes, intermediate + uniforms);
            },
        );
    }
}

#[test]
fn spatial_chain_box_blur_orders_point_stages_around_compute() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for box blur");
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        EffectRenderOp::BoxBlur {
            radius: 64.5,
            iterations: 3,
            direction: Direction::HorizontalAndVertical,
            repeat_edge_pixels: false,
        },
        EffectRenderOp::Invert {
            channels: InvertChannels::Rgb,
            blend_with_original: 0.25,
        },
    ];
    super::spatial_parity::compare_graph(
        &context,
        EffectFrameExtent::new(171, 133),
        &ops,
        6,
        true,
        |plan| {
            assert_eq!(plan.point_stages, 2);
            assert_eq!(plan.spatial_passes, 6);
        },
    );
}
