use super::*;
use mondrian_effects::{EffectRenderOp, InvertChannels, OffsetGrade};

#[test]
fn spatial_chain_offset_preserves_seams_coverage_and_large_coordinates() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for offset");
    for (width, height, shift, blend) in [
        (61, 37, [3., -5.], 0.),
        (63, 51, [-1_000_000. + 0.125, 1_000_000. - 0.0625], 0.375),
        (8192, 1, [1.000013, -3.25], 0.),
        (1, 511, [0.375, 7.25], 0.25),
        (107, 31, [-0.000032, 0.000028], 0.125),
    ] {
        let grade = OffsetGrade::new(shift, blend).unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(width, height),
            EffectRenderOp::Offset { grade },
            1,
            true,
            |plan| {
                assert_eq!(plan.scratch_bytes, 80);
            },
        );
    }
}

#[test]
fn spatial_chain_offset_orders_the_wrap_between_two_point_stages() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for offset");
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        EffectRenderOp::Offset {
            grade: OffsetGrade::new([213.25, -121.75], 0.3).unwrap(),
        },
        EffectRenderOp::Invert {
            channels: InvertChannels::Rgb,
            blend_with_original: 0.25,
        },
    ];
    super::spatial_parity::compare_graph(
        &context,
        EffectFrameExtent::new(171, 133),
        &ops,
        1,
        true,
        |plan| {
            assert_eq!(plan.point_stages, 2);
            assert_eq!(plan.spatial_passes, 1);
        },
    );
}
