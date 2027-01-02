use super::*;
use mondrian_effects::{EffectRenderOp, MosaicGrade};

#[test]
fn spatial_chain_mosaic_preserves_partial_blocks_across_all_reduction_levels() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for mosaic");
    for (w, h, bx, by, sharp, draws) in [
        (37, 19, 10, 10, false, 2),
        (37, 19, 17, 9, true, 1),
        (37, 19, 17, 9, false, 3),
        (1, 49, 1, 33, false, 3),
        (67, 1, 16, 1, false, 2),
        (503, 263, 257, 131, false, 4),
        (520, 301, 4000, 4000, false, 4),
    ] {
        let grade = MosaicGrade::new(bx, by, sharp).unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(w, h),
            EffectRenderOp::Mosaic { grade },
            draws,
            true,
            |dci| {
                if sharp {
                    assert_eq!(dci.scratch_bytes, 32);
                }
                if bx == 4000 {
                    // 4000 + 96 columns; the final six first-level tiles form
                    // a separate block, even when we reduce to one row.
                    assert_eq!(dci.spatial_passes, 4);
                    assert_eq!(dci.scratch_bytes, 16 * (256 * 135 + 17 * 9 + 2) + 4 * 32);
                }
            },
        );
    }
}
