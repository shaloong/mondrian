use super::*;
use mondrian_effects::{EffectRenderOp, KaleidoscopeGrade};

#[test]
fn spatial_chain_kaleidoscope_matches_folded_texels_across_signed_sectors() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for kaleidoscope parity");
    for (w, h, center, size, count, degrees, relative) in [
        (31, 17, [15.5, 8.5], 77., 1, -12.5, false),
        (1, 65, [0.5, 32.5], 100., 2, 0., false),
        (61, 27, [0.43, 0.62], 83., 3, -365., true),
        (8192, 1, [4096., 0.5], 100., 4, 0., false),
        (77, 39, [-1.25, 11.], 70., 5, 359.9, false),
        (256, 256, [128., 128.], 20., 6, 0., false),
        (93, 53, [0.5, 0.5], 1., 7, 721., true),
        (511, 23, [229., 8.5], 174.375, 8, 45., false),
        (37, 19, [18.5, 9.5], 1000., 9, -450., false),
        (8192, 7, [4096., 3.5], 72.325, 9, 97.25, false),
        (31, 19, [f32::MAX, -f32::MAX], 1000., 9, -270., true),
    ] {
        let grade = KaleidoscopeGrade::new(center, size, count, degrees, relative).unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(w, h),
            EffectRenderOp::Kaleidoscope { grade },
            1,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, 1);
                assert_eq!(dci.scratch_bytes, 2160 * 6 * 9 * 4);
            },
        );
    }
}
