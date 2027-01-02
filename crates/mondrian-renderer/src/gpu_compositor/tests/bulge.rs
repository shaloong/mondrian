use super::*;
use mondrian_effects::{BulgeGrade, EffectRenderOp};

#[test]
fn spatial_chain_bulge_matches_cpu_across_the_rim_and_at_large_coordinates() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for bulge parity");
    for (width, height, radius, centre, power, taper, antialias, pinned) in [
        (251, 181, [50., 50.], [128., 128.], 1., 0., false, false),
        (113, 71, [15.5, 21.], [45.7, 32.25], -4., 12., true, false),
        (111, 117, [6., 9.], [64.25, 60.], -4., 2.75, false, true),
        (73, 103, [8.5, 17.5], [0.2, 26.75], 2., 1., true, true),
        (1, 97, [1., 32.], [0., 45.5], 1.5, 5., true, false),
        (8192, 1, [4200., 1.], [4000.125, 0.], -4., 0., false, false),
        (
            8192,
            3,
            [8000., 8000.],
            [7829.75, 1.],
            4.,
            8000.,
            true,
            false,
        ),
        (8192, 5, [12.5, 2.], [8001.125, 0.75], -2.75, 0., true, true),
        (121, 31, [0.000002, 8000.], [12.5, 3.5], 2., 0., false, true),
    ] {
        let grade = BulgeGrade::new(radius, centre, power, taper, antialias, pinned).unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(width, height),
            EffectRenderOp::Bulge { grade },
            1,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, 1);
                assert_eq!(dci.scratch_bytes, 280_344);
            },
        );
    }
}
