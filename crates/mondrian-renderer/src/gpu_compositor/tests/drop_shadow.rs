use super::*;
use mondrian_effects::{DropShadowGrade, EffectRenderOp};

#[test]
fn spatial_chain_drop_shadow_keeps_constant_color_for_hard_and_soft_masks() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for shadow parity");
    for (width, height, softness, only, distance, draws) in [
        (19, 11, 0., false, 3.75, 1),
        (19, 11, 0.5, true, 1.25, 1),
        (19, 11, 1.5, true, 1.25, 8),
        (53, 23, 9.25, false, 3.75, 8),
        (1, 65, 66.5, false, 0., 11),
        (103, 71, 65.25, true, 4., 14),
        (103, 71, 79.5, false, 4., 14),
        (103, 71, 30000., true, 0., 14),
        (19, 11, 4., true, 4000., 8),
    ] {
        let grade = DropShadowGrade::new(
            mondrian_core::Color { r: 2.5, g: 0.25, b: 0.8, a: 1. },
            173.,
            123.,
            distance,
            softness,
            only,
        )
        .unwrap();
        let extent = EffectFrameExtent::new(width, height);
        super::spatial_parity::compare(
            &context,
            extent,
            EffectRenderOp::DropShadow { grade },
            draws,
            distance < 4000.,
            |dci| {
                assert_eq!(
                    dci.scratch_bytes,
                    if softness <= 0.5 {
                        48
                    } else {
                        let blocks = if softness >= 64. {
                            128 * 2160 + 4096 * 67
                        } else {
                            0
                        };
                        (4096 * 2160 * 2 + blocks) * 4 + u64::from(dci.spatial_passes) * 48
                    }
                );
            },
        );
    }
}
