use super::*;
use mondrian_effects::{BevelGrade, EffectRenderOp};

#[test]
fn spatial_chain_bevel_matches_coverage_normals_without_float_filtering() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for bevel parity");
    for (width, height, thickness, angle, intensity) in [
        (1, 97, 200., 0., 1.),
        (113, 1, 2., 270., 0.9),
        (85, 33, 200., 90., 1.),
        (41, 69, 200., 180., 1.),
        (21, 37, 0.01, -60., 0.8),
        (113, 71, 2., -60., 0.4),
        (8192, 3, 13.5, 439.25, 1.),
    ] {
        let grade = BevelGrade::new(thickness, angle, [2.5, -0.4, 0.8], intensity).unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(width, height),
            EffectRenderOp::Bevel { grade },
            1,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, 1);
                assert_eq!(dci.scratch_bytes, 80);
            },
        );
    }
}
