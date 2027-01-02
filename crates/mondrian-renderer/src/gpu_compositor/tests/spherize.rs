use super::*;
use mondrian_effects::{EffectRenderOp, InvertChannels, SpherizeGrade};

#[test]
fn spatial_chain_spherize_projects_in_one_pass_without_a_temporary_texture() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for spherize");
    for (width, height, radius, centre) in [
        (127, 81, 35.25, [48.125, 42.375]),
        (57, 77, 32., [0., 0.]),
        (113, 83, 61.75, [-12.5, 12.5]),
        (8192, 1, 2500., [4071.5, 0.]),
        (1, 8192, 2500., [0., 5632.375]),
        (8192, 9, 10.5, [8000.125, 3.75]),
        (257, 133, 2500., [2543.25, 60.25]),
    ] {
        let grade = SpherizeGrade::new(radius, centre).unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(width, height),
            EffectRenderOp::Spherize { grade },
            1,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, 1);
                assert_eq!(dci.scratch_bytes, 141_144);
            },
        );
    }
}

#[test]
fn spatial_chain_spherize_preserves_surrounding_point_stages() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for spherize");
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        EffectRenderOp::Spherize {
            grade: SpherizeGrade::new(53.125, [91.5, 48.375]).unwrap(),
        },
        EffectRenderOp::Invert {
            channels: InvertChannels::Rgb,
            blend_with_original: 0.25,
        },
    ];
    super::spatial_parity::compare_graph(
        &context,
        EffectFrameExtent::new(183, 113),
        &ops,
        1,
        true,
        |plan| {
            assert_eq!(plan.point_stages, 2);
            assert_eq!(plan.spatial_passes, 1);
        },
    );
}
