use super::*;
use mondrian_effects::{EffectRenderOp, InvertChannels, LensFlareGrade, LensFlareType};

#[test]
fn spatial_chain_lens_flare_projects_in_one_pass_without_a_temporary_texture() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for lens_flare");
    for (width, height, lens, centre) in [
        (127, 81, LensFlareType::Prime35, [48.125, 42.375]),
        (121, 93, LensFlareType::Zoom50To300, [57.25, 56.125]),
        (81, 81, LensFlareType::Prime105, [40.5, 40.5]),
        (8192, 13, LensFlareType::Prime35, [4089.5, 6.5]),
        (19, 8192, LensFlareType::Zoom50To300, [6.125, 6932.375]),
    ] {
        let grade = LensFlareGrade::new(300., 0.125, centre, lens).unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(width, height),
            EffectRenderOp::LensFlare { grade },
            1,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, 1);
                assert_eq!(dci.scratch_bytes, 208);
            },
        );
    }
}

#[test]
fn spatial_chain_lens_flare_preserves_surrounding_point_stages() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for lens_flare");
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        EffectRenderOp::LensFlare {
            grade: LensFlareGrade::new(175., 0.35, [91.5, 48.375], LensFlareType::Prime105)
                .unwrap(),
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
