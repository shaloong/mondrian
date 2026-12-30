use super::*;
use mondrian_effects::{
    EffectRenderOp, InvertChannels, MagnifyGrade, MagnifyScaling, MagnifyShape,
};

#[test]
fn spatial_chain_magnify_agrees_with_the_compiled_graph_for_every_lens_blend() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for magnify");
    let mut tested = 0;
    for mode in mondrian_core::display_labels::blend_mode_options()
        .iter()
        .filter_map(|item| item.mode)
        .filter(|mode| mondrian_effects::magnify::is_declared_blend_mode(*mode))
    {
        let grade = MagnifyGrade::new(
            [31.25, 24.375],
            66.,
            2.125,
            6.5,
            0.73,
            MagnifyShape::Circle,
            MagnifyScaling::Supersample4,
            mode,
        )
        .unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(63, 51),
            EffectRenderOp::Magnify { grade },
            1,
            true,
            |plan| {
                assert_eq!(plan.scratch_bytes, 32 * (1 + 4096 + 2160));
            },
        );
        tested += 1;
    }
    assert_eq!(tested, 22);
}

#[test]
fn spatial_chain_magnify_orders_point_stages_and_preserves_fractional_positions_at_8k() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for magnify");
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        EffectRenderOp::Magnify {
            grade: MagnifyGrade::new(
                [7284.125, 0.],
                4000.,
                1.375,
                100.,
                1.,
                MagnifyShape::Square,
                MagnifyScaling::Supersample2,
                BlendMode::Normal,
            )
            .unwrap(),
        },
        EffectRenderOp::Invert {
            channels: InvertChannels::Rgb,
            blend_with_original: 0.25,
        },
    ];
    super::spatial_parity::compare_graph(
        &context,
        EffectFrameExtent::new(8192, 1),
        &ops,
        1,
        true,
        |plan| {
            assert_eq!(plan.point_stages, 2);
            assert_eq!(plan.spatial_passes, 1);
        },
    );
}
