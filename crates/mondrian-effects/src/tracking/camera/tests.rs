use super::*;
use crate::tracking::trajectories::{PointSample, PointSeeds, TrackRequest};
use serde_json::json;

const RASTER: [u32; 2] = [960, 720];
const COUNT: usize = 60;
const VELOCITY: DVec3 = DVec3::new(0.21, 0.015, 0.012);

fn world(index: usize) -> DVec3 {
    let x = (index % 10) as f64 * 0.44 - 1.98;
    if index < 20 {
        return DVec3::new(x, 1.15, 5.4 + 2.5 * (index / 10) as f64);
    }
    let y = ((index / 10) as f64 - 4.5) * 0.6;
    let z = 5.5 + ((index * 17 + index * index) % 29) as f64 * 0.16;
    DVec3::new(x, y, z)
}
fn lens(frame: usize) -> CameraIntrinsics {
    let fx = 620. + frame as f64 * 4.;
    CameraIntrinsics::new(RASTER, [fx, fx * 1.15], [464., 373.]).unwrap()
}

fn rotation(frame: usize) -> DMat3 {
    let u = frame as f64;
    DMat3::from_rotation_y(0.011 * u)
        * DMat3::from_rotation_z(-0.008 * u)
        * DMat3::from_rotation_x(0.004 * u)
}

fn motion(frame: usize, point: usize) -> DVec3 {
    rotation(frame) * (world(point) - VELOCITY * frame as f64)
}

fn tracks(
    frames: usize,
    mut scene: impl FnMut(usize, usize) -> DVec3,
    mut perturb: impl FnMut(usize, usize, &mut DVec2) -> f32,
) -> Vec<PointTracks> {
    (0..COUNT / 10)
        .map(|batch| {
            let samples: Vec<_> = (0..frames)
                .map(|i| {
                    let observations = (batch * 10..batch * 10 + 10)
                        .map(|j| {
                            let k = lens(i);
                            let mut px = k.project(scene(i, j)).unwrap();
                            let confidence = perturb(i, j, &mut px);
                            let position = (px / k.size()).as_vec2().to_array();
                            assert!(
                                position.into_iter().all(|v| (0.0..=1.0).contains(&v)),
                                "{i} {j} {position:?}"
                            );
                            PointMatch::Tracked { position, confidence, round_trip_error_px: 0. }
                        })
                        .collect();
                    PointSample {
                        time: TimelineTime::new(i as i64 * 1001, 24000).unwrap(),
                        observations,
                    }
                })
                .collect();
            let request = TrackRequest {
                reference: 0,
                seeds: PointSeeds::Automatic(10),
                matching: Default::default(),
            };
            serde_json::from_value(json!({"request":request,"samples":samples,"raster":RASTER}))
                .unwrap()
        })
        .collect()
}

fn clean(_: usize, _: usize, _: &mut DVec2) -> f32 {
    1.
}

fn solve(t: &[PointTracks], cuts: &[usize]) -> CameraSolve {
    let lenses: Vec<_> = (0..t[0].samples().len()).map(lens).collect();
    CameraSolve::solve(t, &lenses, cuts, || false).unwrap()
}

#[test]
fn camera_solve_known_zoom_rotation_translation_and_ground() {
    let t = tracks(7, motion, clean);
    let result = solve(&t, &[]);
    let scene = result.shots[0].reconstruction.as_ref().unwrap();
    assert_eq!(scene.points.len(), COUNT);
    let ReconstructionScale::Relative { unit_baseline_frame: k } = scene.scale;
    let unit = VELOCITY.length() * k as f64;
    assert!((DVec3::from_array(scene.cameras[k].center()).length() - 1.).abs() < 1e-10);
    for (i, c) in scene.cameras.iter().enumerate() {
        assert_eq!(c.time, t[0].samples()[i].time);
        assert_eq!(c.quality.inliers, COUNT);
        assert!(c.quality.rms_pixels < 0.001, "{:?}", c.quality);
        assert!(c.pose.center().distance(VELOCITY * (i as f64 / unit)) < 1e-5);
        assert!(c.pose.r.abs_diff_eq(rotation(i), 1e-5));
        assert!(c.project((c.pose.center() - c.pose.r.row(2)).to_array()).is_none());
        for point in &scene.points {
            let p = DVec3::from_array(point.position);
            let u = world(point.id.batch * 10 + point.id.point);
            assert!((p * unit).distance(u) < 0.0002);
            let ray = c.world_ray(c.project(point.position).unwrap()).unwrap();
            assert!(DVec3::from_array(ray).distance((p - c.pose.center()).normalize()) < 1e-10);
        }
    }
    let ids: Vec<_> = scene.points[..22].iter().map(|p| p.id).collect();
    let ground: GroundPlane = scene.ground(&ids, 0.001).unwrap();
    assert_eq!(ground.inliers, 20);
    assert!(DVec3::from_array(ground.normal).distance(-DVec3::Y) < 1e-4);
    assert!((ground.origin[1] * unit - 1.15).abs() < 1e-4);
    assert!(scene.ground(&ids[..2], 0.001).is_none());
    assert!(scene.ground(&[ids[0]; 4], 0.001).is_none());
    assert!(scene.ground(&ids[..8], 0.001).is_none());
}

#[test]
fn camera_solve_with_noise_and_gross_outliers_keeps_measured_consensus() {
    let t = tracks(7, motion, |i, j, p| {
        if i > 0 && j % 6 == 0 {
            p.x = 70. + ((j * 313 + i * 74) % 720) as f64;
            p.y = 50. + ((j * 93 + i * 40) % 560) as f64;
        } else {
            p.x += 0.31 * ((i * 321 + j * 57) as f64).sin();
            p.y += 0.31 * ((i * 71 + j * 35) as f64).cos();
        }
        1.
    });
    let result = solve(&t, &[]);
    let scene = result.shots[0].reconstruction.as_ref().unwrap();
    let ReconstructionScale::Relative { unit_baseline_frame: k } = scene.scale;
    let unit = VELOCITY.length() * k as f64;
    assert!(scene.points.len() >= 46);
    assert!(scene.points.iter().all(|p| (p.id.batch * 10 + p.id.point) % 6 != 0));
    for (i, c) in scene.cameras.iter().enumerate() {
        assert!(c.quality.inliers >= 45 && c.quality.rms_pixels < 0.7);
        assert!(c.pose.center().distance(VELOCITY * (i as f64 / unit)) < 0.04);
        assert!(c.pose.r.abs_diff_eq(rotation(i), 0.01));
    }
    assert_eq!(result, solve(&t, &[]));
}

#[test]
fn camera_solve_cuts_reset_world_and_scale_without_stitching_fictitious_points() {
    let t = tracks(
        9,
        |i, j| match i {
            0..=2 => motion(i, j),
            3..=5 => rotation(i - 3) * world(j),
            _ => motion(i - 6, COUNT - j - 1),
        },
        clean,
    );
    let result = solve(&t, &[3, 6]);
    assert_eq!(result.shots.len(), 3);
    for i in [0, 2] {
        let s = &result.shots[i];
        let r = s.reconstruction.as_ref().unwrap();
        assert_eq!(s.frames, 3 * i..(3 * i + 3));
        assert_eq!(r.cameras.len(), 3);
        assert_eq!(r.cameras[0].pose, Pose::ORIGIN);
        assert_eq!(r.cameras[0].time, t[0].samples()[3 * i].time);
        assert!(r.cameras[2].pose.r.abs_diff_eq(rotation(2), 0.0001));
    }
    assert_eq!(
        result.shots[1].reconstruction,
        Err(Degeneracy::UnobservableDepth)
    );
}

#[test]
fn camera_solve_never_invents_depth_from_homographies_or_tiny_motion() {
    for case in 0..4 {
        let t = tracks(
            5,
            |i, j| match case {
                0 => rotation(i) * world(j),
                1 => rotation(i) * (world(j) - VELOCITY * i as f64 * 0.001),
                2 => rotation(i) * (world(j).truncate().extend(6.) - VELOCITY * i as f64),
                _ => world(j),
            },
            clean,
        );
        assert_eq!(
            solve(&t, &[]).shots[0].reconstruction,
            Err(Degeneracy::UnobservableDepth)
        );
    }
}

#[test]
fn camera_solve_refuses_duplicate_seeds_missing_support_and_corrupted_intermediate_frame() {
    let t = tracks(6, motion, |i, j, p| {
        if i == 2 {
            p.x = 200. + ((j * 137) % 550) as f64;
            p.y = 120. + ((j * 301) % 400) as f64;
        }
        1.
    });
    assert_eq!(
        solve(&t, &[]).shots[0].reconstruction,
        Err(Degeneracy::UnsupportedFrame(2))
    );
    let same = [t[0].clone(), t[0].clone(), t[0].clone()];
    assert_eq!(
        solve(&same, &[]).shots[0].reconstruction,
        Err(Degeneracy::InsufficientTracks)
    );
    let weak = tracks(6, motion, |i, _, _| if i == 3 { 0.1 } else { 1. });
    assert_eq!(
        solve(&weak, &[]).shots[0].reconstruction,
        Err(Degeneracy::UnsupportedFrame(3))
    );
}

#[test]
fn camera_solve_intrinsics_admission_time_alignment_and_cancel() {
    for fov in [0., 180., f64::NEG_INFINITY, f64::NAN] {
        assert_eq!(
            CameraIntrinsics::from_horizontal_fov(RASTER, fov, 1.),
            Err(CameraSolveError::Calibration)
        );
    }
    let c = CameraIntrinsics::from_horizontal_fov(RASTER, 90., 1.5).unwrap();
    assert_eq!(c.principal_pixels(), [480., 360.]);
    let [fx, fy] = c.focal_pixels();
    assert!((fx - 480.).abs() < 1e-10 && (fy - 720.).abs() < 1e-10);
    let t = tracks(7, motion, clean);
    for cuts in [&[0][..], &[7], &[2, 2], &[5, 3]] {
        assert_eq!(
            CameraSolve::solve(&t, &[c; 7], cuts, || false),
            Err(CameraSolveError::Alignment)
        );
    }
    let wrong = CameraIntrinsics::from_horizontal_fov([640, 480], 90., 1.).unwrap();
    assert_eq!(
        CameraSolve::solve(&t, &[wrong; 7], &[], || false),
        Err(CameraSolveError::Calibration)
    );
    assert_eq!(
        CameraSolve::solve(&t, &[c; 6], &[], || false),
        Err(CameraSolveError::Alignment)
    );
    let mut asked = 0;
    let result = CameraSolve::solve(&t, &[c; 7], &[], || {
        asked += 1;
        asked >= 12
    });
    assert_eq!(result, Err(CameraSolveError::Canceled));
    let many = vec![t[0].clone(); MAX_BATCHES + 1];
    assert_eq!(
        CameraSolve::solve(&many, &[c; 7], &[], || false),
        Err(CameraSolveError::Budget)
    );
}

#[test]
fn camera_solve_cheirality_discards_points_behind_both_cameras() {
    let t = tracks(
        5,
        |i, j| {
            if j.is_multiple_of(6) {
                // These rays satisfy the epipolar equation exactly, but their
                // intersection is behind both cameras.
                -(rotation(i) * (-world(j) - VELOCITY * i as f64))
            } else {
                motion(i, j)
            }
        },
        clean,
    );
    let result = solve(&t, &[]);
    let scene = result.shots[0].reconstruction.as_ref().unwrap();
    assert_eq!(scene.points.len(), 50);
    assert!(scene.points.iter().all(|p| !(p.id.batch * 10 + p.id.point).is_multiple_of(6)));
}

#[test]
fn camera_solve_large_roll_recovers_the_intermediate_measured_pose() {
    let roll = DMat3::from_rotation_z(1.25);
    let t = tracks(
        5,
        |i, j| {
            if i == 2 {
                roll * motion(i, j)
            } else {
                motion(i, j)
            }
        },
        clean,
    );
    let result = solve(&t, &[]);
    let scene = result.shots[0].reconstruction.as_ref().unwrap();
    assert!(scene.cameras[2].pose.r.abs_diff_eq(roll * rotation(2), 1e-5));
    assert!(scene.cameras[2].quality.rms_pixels < 0.001);
}

#[test]
fn camera_solve_rejects_unsynchronized_tracks_and_never_holds_a_lost_pose() {
    use crate::tracking::PointLoss;
    let mut t = tracks(5, motion, clean);
    let mut raw = serde_json::to_value(&t[2]).unwrap();
    let original = raw.clone();
    raw["samples"][2]["time"] = json!(TimelineTime::new(2001, 24000).unwrap());
    t[2] = serde_json::from_value(raw).unwrap();
    assert_eq!(
        CameraSolve::solve(&t, &(0..5).map(lens).collect::<Vec<_>>(), &[], || false),
        Err(CameraSolveError::Alignment)
    );
    t[2] = serde_json::from_value(original).unwrap();
    for track in &mut t {
        let mut wire = serde_json::to_value(&*track).unwrap();
        wire["samples"][4]["observations"] =
            json!([PointMatch::Lost(PointLoss::Occluded); 10].to_vec());
        *track = serde_json::from_value(wire).unwrap();
    }
    assert_eq!(
        solve(&t, &[]).shots[0].reconstruction,
        Err(Degeneracy::UnsupportedFrame(4))
    );
}

#[test]
fn camera_solve_real_tracker_pixel_batches_recover_translation_and_depth_order() {
    use crate::tracking::TrackingError;
    const WIDTH: usize = 256;
    const HEIGHT: usize = 160;
    let center = |i: usize| (38 + 38 * (i % 6), 20 + 38 * (i / 6));
    let disparity = |i: usize| 2 + (i * 5) % 9;
    let images: Vec<_> = (0..3).map(camera_pixels).collect();
    let times = [0, 1, 2].map(|i| TimelineTime::new(i, 30).unwrap());
    let batches: Vec<_> = (0..3)
        .map(|batch| {
            let positions = (8 * batch..8 * batch + 8)
                .map(|i| {
                    let (x, y) = center(i);
                    [
                        (x as f32 + 0.5) / WIDTH as f32,
                        (y as f32 + 0.5) / HEIGHT as f32,
                    ]
                })
                .collect();
            let mut request = TrackRequest {
                reference: 0,
                seeds: PointSeeds::Positions(positions),
                matching: Default::default(),
            };
            request.matching.search_radius = 12;
            PointTracks::analyze::<TrackingError>(
                request,
                &times,
                |i| Ok(images[i].clone()),
                || false,
                |_, _| {},
            )
            .unwrap()
        })
        .collect();
    let k = CameraIntrinsics::new([WIDTH as u32, HEIGHT as u32], [200.; 2], [128., 80.]).unwrap();
    let solve = CameraSolve::solve(&batches, &[k; 3], &[], || false).unwrap();
    let scene = solve.shots[0].reconstruction.as_ref().unwrap();
    assert_eq!(scene.points.len(), 24);
    let ReconstructionScale::Relative { unit_baseline_frame: anchor } = scene.scale;
    let end = scene.cameras[2];
    assert!(end.pose.center().distance(DVec3::X * (2. / anchor as f64)) < 0.025);
    for p in &scene.points {
        let expected = 200. / (anchor * disparity(8 * p.id.batch + p.id.point)) as f64;
        assert!((p.position[2] / expected - 1.).abs() < 0.03);
    }
}

#[test]
fn camera_solve_rotation_only_measures_zoom_and_attitude_without_claiming_translation() {
    let tracks_rot = tracks(
        7,
        |i, j| rotation(i) * world(j),
        |i, j, p| {
            if i > 0 && j % 10 == 0 {
                p.x += 55.;
            }
            1.
        },
    );
    let k: Vec<_> = (0..7).map(lens).collect();
    let result = CameraSolve::rotation_only(&tracks_rot, &k, &[], || false).unwrap();
    let seq = result.shots[0].reconstruction.as_ref().unwrap();
    assert_eq!(seq.orientations.len(), 7);
    for (i, frame) in seq.orientations.iter().enumerate() {
        assert!(frame.rotation.abs_diff_eq(rotation(i), 1e-5));
        assert!(frame.quality.inliers >= 54);
        let origin = (k[i].center / k[i].size()).to_array();
        let ray = frame.world_ray(origin).unwrap();
        assert!(DVec3::from_array(ray).distance(rotation(i).row(2)) < 1e-5);
        assert!(frame.world_ray([f64::NAN, 0.]).is_none());
    }
    let moving = tracks(7, motion, clean);
    assert!(
        CameraSolve::rotation_only(&moving, &k, &[], || false).unwrap().shots[0]
            .reconstruction
            .is_err()
    );
}

#[test]
fn camera_solve_source_lens_crop_and_proxy_preserve_corresponding_rays() {
    let full = CameraIntrinsics::from_horizontal_fov([3840, 2160], 74., 1.2).unwrap();
    let crop = CameraIntrinsics::from_source_crop(
        [3840, 2160],
        [640., 360., 2560., 1800.],
        [480, 240],
        74.,
        1.2,
    )
    .unwrap();
    assert_eq!(crop.principal_pixels(), [320., 120.]);
    for xy in [[0., 0.], [0.5, 0.5], [1., 1.], [0.55, 0.7]] {
        let uv = DVec2::from_array(xy);
        let pixel = DVec2::new(640., 360.) + DVec2::new(1920., 1440.) * uv;
        assert!(crop.ray(uv * crop.size()).distance(full.ray(pixel)) < 1e-12);
    }
    for invalid in [
        [0., 0., 0., 990.],
        [-1., 0., 1920., 1080.],
        [20., 0., 1921., 200.],
    ] {
        assert!(
            CameraIntrinsics::from_source_crop([1920, 1080], invalid, [480, 240], 74., 1.2)
                .is_err()
        );
    }
}

#[test]
fn camera_solve_rejects_noisy_plane_even_with_false_matches() {
    for phase in 0..6 {
        let t = tracks(
            5,
            |i, j| rotation(i) * (world(j).truncate().extend(6.) - VELOCITY * i as f64),
            |i, j, p| {
                if i > 0 && j % 8 == 0 {
                    p.x = 200. + ((j * 211 + i * 137) % 550) as f64;
                    p.y = 120. + ((j * 37 + i * 25) % 420) as f64;
                } else {
                    p.x += 0.55 * ((i * 169 + j * 33 + phase) as f64).sin();
                    p.y += 0.55 * ((i * 19 + j * 103 + phase) as f64).cos();
                }
                1.
            },
        );
        assert!(
            solve(&t, &[]).shots[0].reconstruction.is_err(),
            "phase {phase}"
        );
    }
}

pub(crate) fn camera_pixels(i: usize) -> crate::tracking::PointTrackingFrame {
    let mut pixels = vec![[0u8, 0, 0, 255]; 256 * 160];
    for point in 0..24usize {
        let x = 38 + 38 * (point % 6) - (2 + (point * 5) % 9) * i;
        let y = 20 + 38 * (point / 6);
        for v in 0..15 {
            for u in 0..15 {
                let t = (u * 39 + v * 57 + u * v * 17 + point * 79 + point * u * 51) as u8;
                pixels[(y + v - 7) * 256 + x + u - 7] = [t, t, t, 255];
            }
        }
    }
    crate::tracking::PointTrackingFrame::from_rgba8(256, 160, pixels.as_flattened()).unwrap()
}

fn request(method: CameraMethod) -> CameraRequest {
    CameraRequest {
        method,
        shot_type: ShotType::Slow,
        horizontal_fov: 65.23849,
        detailed: false,
        auto_delete: false,
    }
}

fn picture() -> mondrian_core::ResolvedPictureGeometry {
    mondrian_core::ResolvedPictureGeometry::resolve(
        mondrian_core::Resolution { width: 256, height: 160 },
        Default::default(),
        None,
        None,
    )
    .unwrap()
}

#[test]
fn camera_tracker_sensor_frames_to_solved_record_and_tiled_straight_overlay() {
    use crate::{
        point_trails::{point_trails_frame_f32, PointTrailsGrade},
        EffectFrameExtent,
    };
    let times = [0, 1, 2].map(|i| TimelineTime::new(i, 24).unwrap());
    let mut loaded = Vec::new();
    let solution = CameraAnalysis::analyze::<crate::tracking::TrackingError>(
        request(CameraMethod::Perspective),
        picture(),
        &times,
        |i| {
            loaded.push(i);
            Ok(camera_pixels(i))
        },
        || false,
        |_, _| {},
    )
    .unwrap();
    assert_eq!(loaded, [0, 1, 2]);
    assert_eq!(solution.frames().len(), 3);
    let position = solution.frames()[2].position().unwrap();
    assert!(position[0] > 0.95 && position[1].abs() < 0.02 && position[2].abs() < 0.02);
    assert!(solution.starts_shot(0) && !solution.starts_shot(2));
    assert_eq!(solution.ground(1), None);
    let wire = serde_json::to_value(&solution).unwrap();
    let recovered: CameraAnalysis = serde_json::from_value(wire.clone()).unwrap();
    recovered.validate_picture(picture()).unwrap();
    assert_eq!(recovered, solution);
    let points = solution.markers(1).unwrap();
    assert!(points.len() >= 12);
    let extent = EffectFrameExtent::new(256, 160);
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    for projected in [true, false] {
        let grade = PointTrailsGrade::camera(&solution, 1, projected, [125., 150.])
            .unwrap()
            .unwrap();
        let packet = grade.packet(extent, sampling).unwrap();
        assert_eq!(packet.marks.len(), points.len() + 2);
        assert_eq!(packet.controls[1][0], 6.25);
        let mut pixels = vec![[2., -0.5, 0., 0.]; 256 * 160];
        point_trails_frame_f32(&mut pixels, extent, sampling, &grade).unwrap();
        assert!(pixels.iter().any(|p| p[3] > 0.99));
        assert!(pixels.contains(&[2., -0.5, 0., 0.]));
    }
    assert!(PointTrailsGrade::camera(&solution, 1, false, [0., 0.]).unwrap().is_none());
    for (path, bad) in [
        ("/frames/1/orientation", json!([0., 0., 0., 0.])),
        ("/frames/1/position", json!(null)),
        ("/frames/0/samples/0/1", json!([0., 0.])),
        ("/shots/0/first", json!(1)),
        ("/shots/0/unit_baseline", json!(null)),
        ("/shots/0/reference/0/1", json!([0., 0., -1.])),
        ("/raster", json!([0, 0])),
    ] {
        let mut corrupt = wire.clone();
        *corrupt.pointer_mut(path).unwrap() = bad;
        assert!(
            serde_json::from_value::<CameraAnalysis>(corrupt).is_err(),
            "{path}"
        );
    }
}

#[test]
fn camera_tracker_unobserved_depth_requires_explicit_rotation_mode_and_never_fakes_points() {
    use crate::tracking::TrackingError;
    let times = [0, 1, 2].map(|i| TimelineTime::new(i, 24).unwrap());
    let run = |req| {
        CameraAnalysis::analyze::<TrackingError>(
            req,
            picture(),
            &times,
            |_| Ok(camera_pixels(0)),
            || false,
            |_, _| {},
        )
    };
    assert!(run(request(CameraMethod::Perspective)).is_err());
    let mut req = request(CameraMethod::Rotation);
    req.auto_delete = true;
    let sol = run(req).unwrap();
    assert!(sol.frames().iter().all(|p| p.position().is_none()));
    assert!(sol.ground(0).is_none());
    let result = CameraAnalysis::analyze::<TrackingError>(
        req,
        picture(),
        &times,
        |_| panic!("must cancel before decode"),
        || true,
        |_, _| {},
    );
    assert_eq!(result.unwrap_err(), TrackingError::Canceled);
    req.horizontal_fov = 0.;
    assert!(run(req).is_err());
}

#[test]
fn camera_tracker_persists_complete_four_sample_rasters_and_rejects_bad_aperture() {
    let times = [0, 1, 2, 3].map(|i| TimelineTime::new(i, 10).unwrap());
    let sol = CameraAnalysis::analyze::<crate::tracking::TrackingError>(
        request(CameraMethod::Perspective),
        picture(),
        &times,
        |i| Ok(camera_pixels(i)),
        || false,
        |_, _| {},
    )
    .unwrap();
    let bytes = serde_json::to_vec(&sol).unwrap();
    let restored = serde_json::from_slice::<CameraAnalysis>(&bytes).unwrap();
    restored.validate_picture(picture()).unwrap();
    assert_eq!(restored, sol);
    let wide = mondrian_core::ResolvedPictureGeometry::resolve(
        mondrian_core::Resolution { width: 512, height: 160 },
        Default::default(),
        None,
        None,
    )
    .unwrap();
    assert!(restored.validate_picture(wide).is_err());
}
