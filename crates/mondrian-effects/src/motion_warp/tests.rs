use super::*;

const UNIT: [f64; 4] = [0., 0., 1., 1.];

fn surface() -> [[f64; 2]; 9] {
    std::array::from_fn(|i| [(i % 3) as f64 * 0.5, (i / 3) as f64 * 0.5])
}

fn rolling(x: f32, y: f32) -> MotionWarpGrade {
    MotionWarpGrade::rolling(RollingMesh { size: [2; 2], offsets: Box::new([[x, y]; 4]) }).unwrap()
}

#[test]
fn motion_warp_identity_is_lossless_even_for_empty_coverage() {
    let extent = EffectFrameExtent::new(3, 1);
    let data = [[4., -1., 1., 0.], [5., 2., -0.4, 1e-8], [0.; 4]];
    for grade in [
        rolling(0., 0.),
        MotionWarpGrade::reframe(UNIT, UNIT).unwrap(),
        MotionWarpGrade::surface(surface()).unwrap(),
    ] {
        assert!(grade.is_identity());
        assert_eq!(grade.scratch_bytes(extent), Some(0));
        let mut copy = data;
        motion_warp_frame_f32(&mut copy, extent, &grade).unwrap();
        assert_eq!(copy, data);
    }
}

#[test]
fn motion_warp_translation_does_not_leak_hidden_rgb() {
    let mut data = [
        [100., -4., 0., 0.],
        [0., -0.5, 3., 0.5],
        [1., 0., 0., 1.],
        [0.; 4],
    ];
    let extent = EffectFrameExtent::new(4, 1);
    motion_warp_frame_f32(&mut data, extent, &rolling(0.125, 0.)).unwrap();
    assert_eq!(data[0], [0., -0.5, 3., 0.25]);
    assert_eq!(data[1], [2. / 3., -1. / 6., 1., 0.75]);
    assert_eq!(data[2], [1., 0., 0., 0.5]);
    assert_eq!(data[3], [0.; 4]);
}

#[test]
fn motion_warp_reframe_has_exact_window_boundaries_and_no_edge_extension() {
    let mut data = std::array::from_fn::<_, 8, _>(|x| [x as f32, 0., 0., 1.]);
    let grade = MotionWarpGrade::reframe(UNIT, [0.25, 0., 0.75, 1.]).unwrap();
    motion_warp_frame_f32(&mut data, EffectFrameExtent::new(8, 1), &grade).unwrap();
    assert_eq!(data.map(|p| p[0]), [0., 0., 0.5, 2.5, 4.5, 6.5, 0., 0.]);
    assert_eq!(data.map(|p| p[3]), [0., 0., 1., 1., 1., 1., 0., 0.]);
    let mut all = [[0., 1., 0., 1.]; 8];
    let grade = MotionWarpGrade::reframe([-0.25, 0., 0.75, 1.], UNIT).unwrap();
    motion_warp_frame_f32(&mut all, EffectFrameExtent::new(8, 1), &grade).unwrap();
    assert_eq!(all.map(|p| p[3]), [0., 0., 1., 1., 1., 1., 1., 1.]);
}

#[test]
fn motion_warp_non_affine_cells_invert_edges_and_interior_points() {
    let mut points = surface();
    points[0] = [-0.23, 0.01];
    points[4] = [0.73, 0.31];
    points[8] = [1.14, 1.24];
    let grade = MotionWarpGrade::surface(points).unwrap();
    let extent = EffectFrameExtent::new(100, 100);
    let raster = Raster {
        size: Vec2::splat(100.),
        controls: grade.gpu_controls(extent),
        points: grade.gpu_points(),
    };
    for i in [0, 1, 3, 4] {
        let [a, b, c, d] =
            [i, i + 1, i + 3, i + 4].map(|idx| Vec2::from_array(points[idx].map(|x| x as f32)));
        for y in 1..16 {
            for x in 1..16 {
                let (s, t) = (x as f32 / 16., y as f32 / 16.);
                let target = a.lerp(b, s).lerp(c.lerp(d, s), t);
                let expected =
                    Vec2::new((i % 3) as f32 + s, (i / 3) as f32 + t) * 50. - Vec2::splat(0.5);
                let src = raster.source(target * 100. - Vec2::splat(0.5)).unwrap();
                assert!(src.distance(expected) < 0.0001, "{src} vs {expected}");
            }
        }
    }
}

#[test]
fn motion_warp_shared_edges_and_global_mirror_cover_every_center() {
    let grade = MotionWarpGrade::surface(surface().map(|[x, y]| [1. - x, y])).unwrap();
    let mut data = (0..35).map(|x| [x as f32, 0., 0., 1.]).collect::<Vec<_>>();
    motion_warp_frame_f32(&mut data, EffectFrameExtent::new(7, 5), &grade).unwrap();
    for (i, p) in data.iter().enumerate() {
        assert_eq!(p[3], 1.);
        assert!((p[0] - (i / 7 * 7 + 6 - i % 7) as f32).abs() < 1e-5);
    }
}

#[test]
fn motion_warp_prevents_folded_or_nonfinite_geometry() {
    let mut mesh = surface();
    mesh[4] = [1.2, 0.9];
    assert_eq!(
        MotionWarpGrade::surface(mesh),
        Err(MotionWarpError::Degenerate)
    );
    mesh[4] = [f64::NAN, 0.5];
    assert_eq!(
        MotionWarpGrade::surface(mesh),
        Err(MotionWarpError::Coordinates)
    );
    assert_eq!(
        MotionWarpGrade::reframe([0.; 4], UNIT),
        Err(MotionWarpError::Degenerate)
    );
    assert_eq!(
        MotionWarpGrade::rolling(RollingMesh { size: [65, 65], offsets: Box::new([]) }),
        Err(MotionWarpError::Grid)
    );
    assert_eq!(
        MotionWarpGrade::rolling(RollingMesh {
            size: [2, 2],
            offsets: Box::new([[0., 0.], [-1., 0.], [0., 0.], [0., 0.]])
        }),
        Err(MotionWarpError::Degenerate)
    );
}

#[test]
fn motion_warp_validates_extent_and_cancels_before_partial_snapshot_publication() {
    let grade = rolling(0.01, -0.03);
    let extent = EffectFrameExtent::new(4097, 3);
    assert_eq!(grade.scratch_bytes(extent), Some(4097 * 3 * 16));
    assert_eq!(grade.gpu_payload_bytes(), 48 + 32);
    assert_eq!(
        motion_warp_frame_f32(&mut [], extent, &grade),
        Err(MotionWarpError::Frame)
    );
    let mut data = vec![[1., 2., 0., 0.75]; 4097 * 3];
    let mut calls = 0;
    let result = apply_motion_warp_controlled(&mut data, extent, &grade, &mut || {
        calls += 1;
        if calls == 3 {
            Err(MotionWarpError::Allocation)
        } else {
            Ok(())
        }
    });
    assert_eq!(result, Err(MotionWarpError::Allocation));
    assert!(data.iter().all(|p| *p == [1., 2., 0., 0.75]));
}
