use super::*;
use mondrian_effects::{EffectRenderOp, InvertChannels};

#[test]
fn spatial_chain_sharpen_uses_a_single_compute_dispatch_without_intermediate_planes() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for sharpening");
    for amount in [0.75, 1., 2., 4., 12., 40.] {
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(181, 113),
            EffectRenderOp::Sharpen { amount },
            1,
            true,
            |plan| {
                assert_eq!(plan.spatial_passes, 1);
                assert_eq!(plan.scratch_bytes, 32);
            },
        );
    }
}

#[test]
fn spatial_chain_sharpen_preserves_point_stage_order() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for sharpening");
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        EffectRenderOp::Sharpen { amount: 4. },
        EffectRenderOp::Invert {
            channels: InvertChannels::Rgb,
            blend_with_original: 0.25,
        },
    ];
    super::spatial_parity::compare_graph(
        &context,
        EffectFrameExtent::new(149, 107),
        &ops,
        1,
        true,
        |plan| {
            assert_eq!(plan.point_stages, 2);
            assert_eq!(plan.spatial_passes, 1);
        },
    );
}
