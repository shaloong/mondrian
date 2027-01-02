use super::*;
use mondrian_effects::{ConvolutionGrade, EffectRenderOp, InvertChannels};

fn filter(kernel: [f32; 9], absolute: bool, blend: f32) -> EffectRenderOp {
    EffectRenderOp::Convolution {
        grade: ConvolutionGrade::new(kernel, absolute, blend).unwrap(),
    }
}

#[test]
fn spatial_chain_convolution_samples_signed_windows_without_intermediate_planes() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for convolution parity");
    for (width, height, op) in [
        (
            1,
            131,
            filter([1., 0., 0., 0., 0., 0., 0., 0., 0.], false, 0.),
        ),
        (
            129,
            1,
            filter([0., 0., 0., 0., 0., 0., 0., 0., 1.], false, 0.),
        ),
        (
            135,
            77,
            filter([0., -1., 0., -1., 5., -1., 0., -1., 0.], false, 0.),
        ),
        (
            121,
            59,
            filter([-1., 0., 1., -2., 0., 2., -1., 0., 1.], true, 0.35),
        ),
        (
            141,
            73,
            filter([0., 0., 0., -100., 100., 0., 0., 0., 0.], true, 0.5),
        ),
        (141, 73, filter([1. / 9.; 9], false, 0.125)),
    ] {
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(width, height),
            op,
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
fn spatial_chain_convolution_preserves_point_stage_order() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for convolution parity");
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        filter([0., 0., -0.5, 0., 1., 0., 0.5, 0., 0.], true, 0.25),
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
