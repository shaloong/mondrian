use super::*;
use crate::{motion_warp_frame_f32, EffectFrameExtent};

#[test]
fn spherical_stabilizer_inverse_matches_independent_rays() {
    let size = Vec2::new(4097., 2049.);
    let extent = EffectFrameExtent::new(4097, 2049);
    let m =
        DMat3::from_rotation_y(-1.46) * DMat3::from_rotation_x(0.27) * DMat3::from_rotation_z(0.74);
    let controls = MotionWarpGrade::sphere(m.transpose().to_cols_array_2d(), SphericalCrop::None)
        .unwrap()
        .gpu_controls(extent);
    let tau = std::f64::consts::TAU;
    for y in [0., 1., 20., 513., 1024., 1857., 2048.] {
        for x in (0..4097).step_by(43) {
            let uv = (Vec2::new(x as f32, y) + Vec2::splat(0.5)) / size;
            let ray = |p: Vec2| {
                let (s, c) = ((f64::from(p.x) - 0.5) * tau).sin_cos();
                let (v, h) = ((0.5 - f64::from(p.y)) * tau * 0.5).sin_cos();
                glam::DVec3::new(s * h, v, c * h)
            };
            let source = position(uv, size, controls);
            let actual = ray((source + Vec2::splat(0.5)) / size);
            assert!(
                (actual - m * ray(uv)).length() < 1.5e-6,
                "{uv:?} mapped to {source:?}"
            );
        }
    }
}

#[test]
fn spherical_stabilizer_interpolates_across_the_last_column_in_associated_color() {
    let extent = EffectFrameExtent::new(4, 1);
    let rotation = DMat3::from_rotation_y(-std::f64::consts::FRAC_PI_4);
    let grade =
        MotionWarpGrade::sphere(rotation.transpose().to_cols_array_2d(), SphericalCrop::None)
            .unwrap();
    let mut data = [[900., -2., 3., 0.], [1.; 4], [0.; 4], [2., -1., 0.5, 0.75]];
    motion_warp_frame_f32(&mut data, extent, &grade).unwrap();
    for (v, expected) in data[0].into_iter().zip([2., -1., 0.5, 0.375]) {
        assert!((v - expected).abs() < 1e-6, "{data:?}");
    }
}

#[test]
fn spherical_stabilizer_rejects_reflections_shear_and_non_finite_data() {
    for m in [
        DMat3::from_diagonal(glam::DVec3::new(-1., 1., 1.)),
        DMat3::from_cols(
            glam::DVec3::X,
            glam::DVec3::new(0.5, 1., 0.),
            glam::DVec3::Z,
        ),
        DMat3::NAN,
    ] {
        assert!(MotionWarpGrade::sphere(m.to_cols_array_2d(), SphericalCrop::Automatic).is_err());
    }
}
