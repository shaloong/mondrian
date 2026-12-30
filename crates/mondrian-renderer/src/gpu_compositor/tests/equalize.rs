use super::*;
use mondrian_effects::{EffectRenderOp, EqualizeGrade, EqualizeMode, InvertChannels};

#[test]
fn spatial_chain_equalize_preserves_stage_order_and_has_fixed_device_scratch() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for equalization");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "Equalization requires a physical GPU: {adapter:?}"
    );
    for mode in EqualizeMode::ALL {
        for (w, h, amount) in [(1, 129, 100.), (127, 67, 100.), (4097, 3, 62.5)] {
            let grade = EqualizeGrade::new(mode, amount).unwrap();
            super::spatial_parity::compare(
                &context,
                EffectFrameExtent::new(w, h),
                EffectRenderOp::Equalize { grade },
                3,
                true,
                |plan| {
                    assert_eq!(plan.spatial_passes, 3);
                    assert_eq!(plan.scratch_bytes, 6160);
                },
            );
        }
    }
    let invert = EffectRenderOp::Invert {
        channels: InvertChannels::Rgb,
        blend_with_original: 0.,
    };
    let ops = [
        invert.clone(),
        EffectRenderOp::Equalize { grade: EqualizeGrade::default() },
        invert,
    ];
    super::spatial_parity::compare_graph(
        &context,
        EffectFrameExtent::new(131, 79),
        &ops,
        3,
        true,
        |plan| {
            assert_eq!(plan.point_stages, 2);
            assert_eq!(plan.spatial_passes, 3);
        },
    );
}
