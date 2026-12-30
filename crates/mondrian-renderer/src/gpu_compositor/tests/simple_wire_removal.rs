use super::*;
use mondrian_effects::{
    EffectRenderOp, InvertChannels, SimpleWireRemovalGrade, SimpleWireRemovalStyle as Style,
};

#[test]
fn spatial_chain_simple_wire_removal_retains_surrounding_point_stages() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for wire removal");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    for style in [Style::Fade, Style::Displace, Style::DisplaceHorizontal] {
        let grade =
            SimpleWireRemovalGrade::new([5.25, 3.5], [49.75, 31.], style, 6.25, 0.75, 0.8, 5)
                .unwrap();
        let repair = EffectRenderOp::SimpleWireRemoval { grade, frame_shift: None };
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(67, 41),
            repair.clone(),
            1,
            true,
            |plan| {
                assert_eq!(plan.scratch_bytes, 64 + 4096 * 40);
            },
        );
        let ops = [
            EffectRenderOp::BrightnessContrast {
                grade: mondrian_effects::BrightnessContrastGrade::new(12., 21., false).unwrap(),
            },
            repair,
            EffectRenderOp::Invert {
                channels: InvertChannels::Rgb,
                blend_with_original: 0.25,
            },
        ];
        super::spatial_parity::compare_graph(
            &context,
            EffectFrameExtent::new(113, 79),
            &ops,
            1,
            true,
            |plan| {
                assert_eq!(plan.point_stages, 2);
                assert_eq!(plan.scratch_bytes, 64 + 4096 * 40);
            },
        );
    }
}
