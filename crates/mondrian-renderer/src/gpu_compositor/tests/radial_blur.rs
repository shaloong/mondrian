use super::*;
use mondrian_effects::{EffectRenderOp, InvertChannels, RadialBlurGrade, RadialBlurMode};

#[test]
fn spatial_chain_radial_blur_preserves_the_exposure_and_storage_budget() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for radial blur");
    for (amount, centre, best, seed) in [
        (10., [112., 12.5], false, 0),
        (83.5, [95.25, -17.], true, 10000),
        (1000., [81., 51.], true, 417),
        (1., [-1e6, 3e5], false, 91),
    ] {
        for mode in [RadialBlurMode::Spin, RadialBlurMode::Zoom] {
            let grade = RadialBlurGrade::new(amount, centre, mode, best, seed).unwrap();
            super::spatial_parity::compare(
                &context,
                EffectFrameExtent::new(181, 113),
                EffectRenderOp::RadialBlur { grade },
                1,
                true,
                |plan| {
                    assert_eq!(plan.spatial_passes, 1);
                    let packet = grade.projection_packet(4096, 2160).unwrap();
                    assert_eq!(
                        plan.scratch_bytes,
                        std::mem::size_of_val(packet.as_slice()) as u64
                    );
                },
            );
        }
    }
}

#[test]
fn spatial_chain_radial_blur_preserves_point_stage_order() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for radial blur");
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        EffectRenderOp::RadialBlur {
            grade: RadialBlurGrade::new(34., [87.125, 39.], RadialBlurMode::Zoom, true, 51)
                .unwrap(),
        },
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
