use super::*;
use mondrian_effects::{BrushStrokesGrade, EffectRenderOp};

#[test]
fn spatial_chain_brush_strokes_matches_signed_jitter_and_associated_blend() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for brush stroke parity");
    for (width, height, angle, size, length, density, randomness, surface, blend) in [
        (43, 37, 135., 2., 5., 1., 1., 1, 0.),
        (81, 1, 0., 0., 2., 1., 0., 1, 0.5),
        (1, 97, 90., 5., 40., 2., 2., 2, 0.25),
        (8192, 3, 0., 5., 40., 2., 2., 4, 0.),
        (115, 73, -52.375, 4.25, 30.375, 0.75, 1.25, 3, 0.33),
        (203, 59, 180., 1., 7., 1., 0., 3, 0.),
        (163, 91, 270., 5., 5., 1., 0.00001, 4, 0.),
        (79, 53, 45., 3., 0.25, 0., 1., 2, 0.),
    ] {
        let grade =
            BrushStrokesGrade::new(angle, size, length, density, randomness, surface, blend)
                .unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(width, height),
            EffectRenderOp::BrushStrokes { grade },
            1,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, 1);
                assert_eq!(dci.scratch_bytes, 1056);
            },
        );
    }
}
