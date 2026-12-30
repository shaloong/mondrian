use super::*;
use mondrian_effects::{AverageMode, EffectRenderOp, EyedropperFillGrade, InvertChannels};

#[test]
fn spatial_chain_eyedropper_fill_reduces_the_previous_stage_without_cpu_fallback() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for eyedropper fill");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "physical GPU required: {adapter:?}"
    );
    for mode in AverageMode::ALL {
        let grade = EyedropperFillGrade::for_space(
            [200., 200.],
            200.,
            mode,
            mode == AverageMode::Median,
            0.37,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let draws = if mode == AverageMode::Mode { 13 } else { 2 };
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(401, 401),
            EffectRenderOp::EyedropperFill { grade },
            draws,
            true,
            |plan| {
                assert_eq!(plan.spatial_passes, draws);
                assert_eq!(
                    plan.scratch_bytes,
                    if mode == AverageMode::Mode {
                        16 + 401 * 401 * 16 + 11 * 48
                    } else {
                        80
                    }
                );
            },
        );
    }
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        EffectRenderOp::EyedropperFill {
            grade: EyedropperFillGrade::new([-200., 12.5], 5.5, AverageMode::Mean, false, 0.)
                .unwrap(),
        },
        EffectRenderOp::Invert {
            channels: InvertChannels::Rgb,
            blend_with_original: 0.25,
        },
    ];
    super::spatial_parity::compare_graph(
        &context,
        EffectFrameExtent::new(31, 39),
        &ops,
        2,
        true,
        |plan| {
            assert_eq!(plan.spatial_passes, 2);
            assert_eq!(plan.point_stages, 2);
        },
    );
}
