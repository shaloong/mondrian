use super::*;
use mondrian_effects::{EffectRenderOp, InvertChannels};

fn compare_relief_chain(effect: impl Fn([f32; 4]) -> EffectRenderOp) {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for relief");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "Relief requires a physical GPU: {adapter:?}"
    );
    for (width, height, parameters) in [
        (1, 131, [90., 1., 100., 0.]),
        (127, 1, [0., 2., 250., 0.25]),
        (127, 69, [45., 1., 100., 0.]),
        (132, 77, [-45., 5., 0., 0.25]),
        (71, 49, [-13., 1000., 32767., 0.9995]),
        (4097, 3, [32., 3., 150., 0.35]),
    ] {
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(width, height),
            effect(parameters),
            1,
            true,
            |plan| {
                assert_eq!(plan.spatial_passes, 1);
                assert_eq!(plan.scratch_bytes, 80);
            },
        );
    }
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        effect([27., 2., 90., 0.25]),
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

#[test]
fn spatial_chain_emboss_preserves_coverage_and_stage_order() {
    compare_relief_chain(
        |[direction, relief, contrast, blend]| EffectRenderOp::Emboss {
            grade: mondrian_effects::EmbossGrade::for_space(
                direction,
                relief,
                contrast,
                blend,
                mondrian_core::WorkingColorSpace::LinearRec709,
            )
            .unwrap(),
        },
    );
}

#[test]
fn spatial_chain_color_emboss_preserves_coverage_and_stage_order() {
    compare_relief_chain(
        |[direction, relief, contrast, blend]| EffectRenderOp::ColorEmboss {
            grade: mondrian_effects::ColorEmbossGrade::new(direction, relief, contrast, blend)
                .unwrap(),
        },
    );
}
