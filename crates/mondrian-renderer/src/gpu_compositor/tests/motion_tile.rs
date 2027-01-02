use super::*;
use mondrian_effects::{EffectRenderOp, MotionTileGrade};

#[test]
fn spatial_chain_motion_tile_preserves_nearest_texels_at_mirrored_seams() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for motion tile parity");
    for (width, height, center, tile, output, mirror, phase, shift) in [
        (8, 1, [0., 0.5], [50., 100.], [100., 100.], true, 0., 0.),
        (1, 49, [0.5, 8.], [100., 32.], [100., 100.], true, -2., 1.),
        (
            38,
            18,
            [0., 128.],
            [100., 100.],
            [100., 100.],
            false,
            0.,
            0.,
        ),
        (37, 19, [18.5, 9.5], [0., 0.], [0., 0.], false, 0., 0.),
        (
            103,
            71,
            [-14.5, 80.25],
            [33.3, 43.7],
            [120., 77.],
            false,
            -17.5,
            0.55,
        ),
        (
            73,
            21,
            [30., 6.],
            [150., 30000.],
            [30000., 60.],
            true,
            1.75,
            0.25,
        ),
        (
            2063,
            7,
            [1050.25, -8.5],
            [30.25, 45.],
            [74.5, 104.],
            true,
            -11.25,
            0.32,
        ),
    ] {
        let grade = MotionTileGrade::new(
            center, tile[0], tile[1], output[0], output[1], mirror, phase, shift,
        )
        .unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(width, height),
            EffectRenderOp::MotionTile { grade },
            1,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, 1);
                assert_eq!(dci.scratch_bytes, 25_024);
            },
        );
    }
}
