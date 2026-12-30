use super::*;
use mondrian_effects::{EffectRenderOp, InvertChannels, RippleGrade, RippleType};

#[test]
fn spatial_chain_ripple_preserves_the_wave_across_project_grids_and_point_stages() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for ripple");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "Ripple requires a physical GPU: {adapter:?}"
    );
    for (w, h, centre, kind, wavelength, amplitude, phase, grid) in [
        (
            173,
            121,
            [86., 60.],
            RippleType::Asymmetric,
            20.,
            20.,
            0.,
            None,
        ),
        (
            133,
            127,
            [63.25, 67.],
            RippleType::Symmetric,
            2.,
            400.,
            0.125,
            None,
        ),
        (
            157,
            131,
            [-4., 60.5],
            RippleType::Asymmetric,
            3.25,
            73.,
            0.75,
            None,
        ),
        (
            257,
            193,
            [2047.5, 1079.5],
            RippleType::Symmetric,
            2.5,
            400.,
            0.225,
            Some([4096, 2160]),
        ),
        (
            241,
            139,
            [4095.5, 2159.5],
            RippleType::Asymmetric,
            2.,
            400.,
            -0.3125,
            Some([8192, 4320]),
        ),
    ] {
        let mut grade = RippleGrade::new(90., centre, kind, wavelength, amplitude, phase).unwrap();
        if let Some(grid) = grid {
            grade = grade.with_reference_grid(grid).unwrap();
        }
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(w, h),
            EffectRenderOp::Ripple { grade },
            1,
            true,
            |plan| {
                assert_eq!(plan.spatial_passes, 1);
                assert_eq!(plan.scratch_bytes, 238_948);
            },
        );
    }
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        EffectRenderOp::Ripple {
            grade: RippleGrade::new(95., [77., 47.5], RippleType::Symmetric, 9., 13., 0.125)
                .unwrap(),
        },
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
