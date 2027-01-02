use super::*;
use mondrian_effects::{DirectionalBlurPlan, EffectRenderOp, InvertChannels};

#[test]
fn spatial_chain_directional_blur_integrates_axial_and_oblique_lines() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for directional blur");
    for (length, direction_degrees) in [
        (0.5, 0.),
        (1., 90.),
        (4., 30.),
        (12.5, -45.),
        (128.5, 180.),
        (130.5, 90.),
        (512., 0.),
        (1000., 72.),
    ] {
        let op = EffectRenderOp::DirectionalBlur { length, direction_degrees };
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(187, 139),
            op,
            1,
            true,
            |plan| {
                assert_eq!(plan.spatial_passes, 1);
                let kernel = DirectionalBlurPlan::new(length, direction_degrees).unwrap();
                if direction_degrees % 90. == 0. {
                    assert_eq!(plan.scratch_bytes, if length >= 130. { 32 } else { 80 });
                } else {
                    let bytes = kernel.gpu_words().unwrap().len() as u64 * 4;
                    assert!((bytes..=16040).contains(&plan.scratch_bytes));
                }
            },
        );
    }
}

#[test]
fn spatial_chain_directional_blur_preserves_point_stage_order() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for directional blur");
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        EffectRenderOp::DirectionalBlur { length: 31.5, direction_degrees: 63. },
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
