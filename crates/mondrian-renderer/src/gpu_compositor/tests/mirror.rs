use super::*;
use mondrian_effects::{EffectRenderOp, InvertChannels, MirrorGrade};

#[test]
fn spatial_chain_mirror_projects_in_one_pass_without_a_temporary_texture() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for mirror");
    for (width, height, angle, centre) in [
        (127, 81, 90., [48.125, 42.375]),
        (57, 77, -135., [21., 21.]),
        (113, 83, 359999.75, [-12.5, 12.5]),
        (8192, 13, 37.5, [4089.5, 6.]),
        (19, 8192, 360000., [6.125, 6932.375]),
        (8192, 1, 90., [4000.5, 0.]),
        (257, 133, -325984.75, [125.25, 60.25]),
    ] {
        let grade = MirrorGrade::new(angle, centre).unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(width, height),
            EffectRenderOp::Mirror { grade },
            1,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, 1);
                assert_eq!(dci.scratch_bytes, 75_076);
            },
        );
    }
}

#[test]
fn spatial_chain_mirror_preserves_surrounding_point_stages() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for mirror");
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        EffectRenderOp::Mirror {
            grade: MirrorGrade::new(-133.875, [91.5, 48.375]).unwrap(),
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
