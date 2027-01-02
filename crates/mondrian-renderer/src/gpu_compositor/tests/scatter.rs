use super::*;
use mondrian_effects::{EffectRenderOp, ScatterGrade};

#[test]
fn spatial_chain_scatter_matches_signed_offsets_and_straight_coverage() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for scatter parity");
    for (width, height, amount, copies, randomness) in [
        (37, 19, 2., 1, 0.),
        (67, 39, 7.2, 2, 0.33),
        (113, 47, 18.5, 3, 1.),
        (1, 97, 1., 2, 0.5),
        (8192, 1, 0.000002, 3, 1.),
        (8192, 1, 1.0e-6_f32.next_up(), 2, 1. - f32::EPSILON),
        (8192, 3, 25.375, 2, 0.75),
        (1091, 89, 1000., 3, 0.),
        (503, 233, 1000., 3, 1.),
    ] {
        let grade = ScatterGrade::new(amount, copies, randomness).unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(width, height),
            EffectRenderOp::Scatter { grade },
            1,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, 1);
                assert_eq!(dci.scratch_bytes, 4 * (4 + 4097));
            },
        );
    }
}
