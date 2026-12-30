use super::*;
use mondrian_effects::{EffectRenderOp, InvertChannels, TwirlGrade};

#[test]
fn spatial_chain_twirl_projects_in_one_pass_without_a_temporary_texture() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for twirl");
    for (width, height, angle, radius, centre) in [
        (127, 81, 90., 35.25, [48.125, 42.375]),
        (57, 77, -135., 85., [0., 0.]),
        (113, 83, 359999.75, 61.75, [-12.5, 12.5]),
        (8192, 13, -360000., 100., [8089.5, 6.]),
        (19, 8192, 360000., 100., [6.125, 6932.375]),
        (8192, 1, 160., 100., [8000.5, 0.]),
        (257, 133, -325984.75, 93., [125.25, 60.25]),
    ] {
        let grade = TwirlGrade::new(angle, radius, centre).unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(width, height),
            EffectRenderOp::Twirl { grade },
            1,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, 1);
                assert_eq!(dci.scratch_bytes, 165_636);
            },
        );
    }
}

#[test]
fn spatial_chain_twirl_preserves_surrounding_point_stages() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for twirl");
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        EffectRenderOp::Twirl {
            grade: TwirlGrade::new(-360000., 53.125, [91.5, 48.375]).unwrap(),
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
