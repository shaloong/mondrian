use super::*;

const W: u32 = 160;
const H: u32 = 104;

fn noise(x: i32, y: i32) -> f32 {
    let mut z = (x as u32).wrapping_mul(0x9e3779b1) ^ (y as u32).wrapping_mul(0x24684c35);
    z = (z ^ (z >> 16)).wrapping_mul(0x45d9f3b);
    (z ^ (z >> 16)) as f32 / u32::MAX as f32
}

fn image(sample: impl Fn(i32, i32) -> (f32, f32)) -> PointTrackingFrame {
    let pixels: Vec<_> = (0..W * H)
        .map(|i| {
            let (v, a) = sample((i % W) as i32, (i / W) as i32);
            [v, v, v, a]
        })
        .collect();
    PointTrackingFrame::from_rgba_f32(W, H, pixels.as_flattened()).unwrap()
}

fn translate(dx: i32, dy: i32) -> PointTrackingFrame {
    image(|x, y| (noise(x - dx, y - dy), 1.))
}

fn time(n: i64) -> TimelineTime {
    TimelineTime::new(n * 1001, 30000).unwrap()
}

fn measure(mode: PlanarMode) -> PlanarTracks {
    let times = [time(0), time(1), time(2), time(3)];
    let mut order = vec![];
    let mut progress = vec![];
    let tracks = PlanarTracks::analyze::<TrackingError>(
        PlanarRequest {
            mode,
            reference: 1,
            precision: 0.,
            ..Default::default()
        },
        &times,
        |i| {
            order.push(i);
            Ok(translate(i as i32 * 3, -(i as i32)))
        },
        || false,
        |i, n| progress.push((i, n)),
    )
    .unwrap();
    assert_eq!(order, [1, 0, 2, 3]);
    assert_eq!(progress, [(1, 4), (2, 4), (3, 4), (4, 4)]);
    assert_eq!(tracks.raster(), [W, H]);
    assert_eq!(
        tracks.samples().iter().map(|s| s.time).collect::<Vec<_>>(),
        times
    );
    tracks
}

#[test]
fn planar_tracks_all_modes_both_directions_on_real_samples() {
    for mode in [PlanarMode::Point, PlanarMode::Plane, PlanarMode::Mesh] {
        let tracks = measure(mode);
        for (i, row) in tracks.samples().iter().enumerate() {
            assert_eq!(row.quality.is_none(), i == 1);
            for ([x, y], [u, v]) in row.pose.corners().into_iter().zip(tracks.request().corners) {
                let dt = i as f32 - 1.;
                assert!(
                    ((x - u) * W as f32 - 3. * dt).abs() < 0.03,
                    "{mode:?} {row:?}"
                );
                assert!(((y - v) * H as f32 + dt).abs() < 0.03, "{mode:?} {row:?}");
            }
        }
        let json = serde_json::to_vec(&tracks).unwrap();
        assert_eq!(
            serde_json::from_slice::<PlanarTracks>(&json).unwrap(),
            tracks
        );
    }
}

fn texture(x: f32, y: f32) -> f32 {
    let (i, j) = (x.floor() as i32, y.floor() as i32);
    let (u, v) = (x - i as f32, y - j as f32);
    let row = |y| noise(i, y) * (1. - u) + noise(i + 1, y) * u;
    row(j) * (1. - v) + row(j + 1) * v
}

fn pair(mode: PlanarMode, image: PointTrackingFrame) -> Result<PlanarTracks, TrackingError> {
    let mut frames = [translate(0, 0), image].into_iter();
    PlanarTracks::analyze(
        PlanarRequest { mode, precision: 70., ..Default::default() },
        &[time(0), time(1)],
        |_| Ok(frames.next().unwrap()),
        || false,
        |_, _| {},
    )
}

#[test]
fn planar_estimates_a_projective_warp_and_preserves_projective_midpoints() {
    let target = image(|x, y| {
        let w = W as f32;
        let q = x as f32 + 0.5 - 3.;
        let d = 1. - q * 0.025 / w;
        (texture(q / d - 0.5, (y as f32 + 0.5 + 1.) / d - 0.5), 1.)
    });
    let tracks = pair(PlanarMode::Plane, target).unwrap();
    let pose = tracks.pose(1, 0.).unwrap();
    for (i, &[x, y]) in pose.nodes().iter().enumerate() {
        let (u, v) = ((i % 3) as f32 / 2., (i / 3) as f32 / 2.);
        let d = 1. + 0.025 * u;
        assert!(((x - u / d) * W as f32 - 3.).abs() < 0.5, "{pose:?}");
        assert!(((y - v / d) * H as f32 + 1.).abs() < 0.5, "{pose:?}");
    }
    assert!((pose.0[1][0] - (pose.0[0][0] + pose.0[2][0]) * 0.5).abs() > 0.002);
}

#[test]
fn planar_mesh_fits_local_motion_independent_of_outer_corners() {
    let target = image(|x, y| {
        let u = (x as f32 + 0.5) / W as f32;
        let v = (y as f32 + 0.5) / H as f32;
        let dx = 3. * (1. - (2. * u - 1.).abs()) * (1. - (2. * v - 1.).abs());
        (texture(x as f32 - dx, y as f32), 1.)
    });
    let pose = pair(PlanarMode::Mesh, target).unwrap().pose(1, 0.).unwrap();
    let center = (pose.0[4][0] - 0.5) * W as f32;
    assert!((center - 3.).abs() < 0.65, "{pose:?}");
    let global = PlanarPose::projective(pose.corners()).unwrap();
    assert!((pose.0[4][0] - global.0[4][0]) * W as f32 > 2.);
}

#[test]
fn planar_interpolation_uses_exact_differences_and_anchors_the_reference() {
    let mut tracks = measure(PlanarMode::Point);
    let offset = 9_000_000_000_000_000_000;
    let large = |n: i64| TimelineTime::new(offset + n, 1).unwrap();
    for (row, n) in tracks.0.samples.iter_mut().zip([0, 4, 12, 14]) {
        row.time = large(n);
    }
    let pose = tracks.pose_at(large(6), 0.).unwrap();
    assert!((pose.0[0][0] * W as f32 - 0.75).abs() < 0.01);
    assert_eq!(
        tracks.pose_at(large(20), 0.).unwrap(),
        tracks.samples()[3].pose
    );
    assert_eq!(
        tracks.pose_at(large(4), 100.).unwrap().corners(),
        tracks.request().corners
    );
    let smoothed = tracks.pose_at(large(14), 100.).unwrap();
    assert!(smoothed.0[0][0].abs() * (W as f32) < 0.1);
    assert!(tracks.pose(4, 0.).is_err());
    assert!(tracks.pose(1, f32::NAN).is_err());
}

#[test]
fn planar_expansion_changes_feature_selection_but_leaves_the_attachment_in_place() {
    let corners = [[0.32, 0.25], [0.68, 0.25], [0.68, 0.75], [0.32, 0.75]];
    let run = |expansion| {
        PlanarTracks::analyze::<TrackingError>(
            PlanarRequest { corners, expansion, ..Default::default() },
            &[time(0), time(1)],
            |i| {
                Ok(image(|x, y| {
                    let x = x - i as i32 * 2;
                    if (54..106).contains(&x) && (27..77).contains(&y) {
                        (0., 1.)
                    } else {
                        (noise(x, y), 1.)
                    }
                }))
            },
            || false,
            |_, _| {},
        )
    };
    assert_eq!(run(-50.), Err(TrackingError::InsufficientTexture));
    let expanded = run(50.).unwrap();
    assert_eq!(expanded.pose(0, 0.).unwrap().corners(), corners);
    for (p, q) in expanded.pose(1, 0.).unwrap().corners().into_iter().zip(corners) {
        assert!(((p[0] - q[0]) * W as f32 - 2.).abs() < 0.05);
    }
}

#[test]
fn planar_refuses_absent_or_sparse_coverage_and_does_not_hallucinate_motion() {
    for target in [
        image(|x, y| (noise(x, y), 0.)),
        image(|x, y| (noise(x, y), if x < 36 && y < 36 { 1. } else { 0. })),
        image(|_, _| (0.5, 1.)),
        image(|x, y| (noise(y, x + 71), 1.)),
    ] {
        assert!(matches!(
            pair(PlanarMode::Plane, target),
            Err(TrackingError::InsufficientMatches | TrackingError::LowConfidence)
        ));
    }
    let missing = image(|x, y| (noise(x, y), if x < 80 || y < 52 { 1. } else { 0. }));
    assert_eq!(
        pair(PlanarMode::Mesh, missing),
        Err(TrackingError::LowConfidence)
    );
}

#[test]
fn planar_preflight_and_cancellation_stop_before_publication() {
    let never = || -> Result<PointTrackingFrame, TrackingError> { panic!("unexpected decode") };
    for request in [
        PlanarRequest { precision: -0.01, ..Default::default() },
        PlanarRequest { expansion: 50.1, ..Default::default() },
        PlanarRequest { reference: 2, ..Default::default() },
        PlanarRequest {
            corners: [[0., 0.], [1., 1.], [1., 0.], [0., 1.]],
            ..Default::default()
        },
    ] {
        assert!(PlanarTracks::analyze(
            request,
            &[time(0), time(1)],
            |_| never(),
            || false,
            |_, _| {}
        )
        .is_err());
    }
    assert_eq!(
        PlanarTracks::analyze(
            Default::default(),
            &[time(0)],
            |_| never(),
            || true,
            |_, _| {}
        ),
        Err(TrackingError::Canceled)
    );
    assert!(PlanarTracks::analyze(
        Default::default(),
        &[time(0), time(0)],
        |_| never(),
        || false,
        |_, _| {}
    )
    .is_err());
    let loaded = std::cell::Cell::new(false);
    let mut events = vec![];
    let result = PlanarTracks::analyze::<TrackingError>(
        Default::default(),
        &[time(0), time(1)],
        |index| {
            loaded.set(index == 1);
            Ok(translate(0, 0))
        },
        || loaded.get(),
        |i, _| events.push(i),
    );
    assert_eq!(result, Err(TrackingError::Canceled));
    assert_eq!(events, [1]);
}

#[test]
fn planar_reload_rejects_invalid_lattice_evidence_and_time_order() {
    let tracks = measure(PlanarMode::Plane);
    let json = serde_json::to_value(tracks).unwrap();
    for (key, value) in [
        ("/request/reference", serde_json::json!(0)),
        ("/samples/1/time", serde_json::json!(time(0))),
        ("/samples/2/quality/inlier_ratio", serde_json::json!(0.1)),
        ("/samples/2/quality/rms_error_px", serde_json::json!(5.)),
        ("/samples/2/pose/4", serde_json::json!([0.6, 0.4])),
        ("/samples/2/pose/1", serde_json::json!([-1., 1.])),
        ("/samples/2/pose/8", serde_json::json!([0., 0.])),
        ("/raster/0", serde_json::json!(2049)),
    ] {
        let mut damaged = json.clone();
        *damaged.pointer_mut(key).unwrap() = value;
        assert!(
            serde_json::from_value::<PlanarTracks>(damaged).is_err(),
            "{key}"
        );
    }
}

#[test]
fn planar_reload_rejects_implausible_motion_and_oversized_sequences() {
    let mut tracks = measure(PlanarMode::Point);
    let mut oversized = serde_json::to_value(&tracks).unwrap();
    // Even a rigid displacement must be consistent with the stored
    // pairwise search budget, independently of its reported inlier ratio.
    for p in &mut tracks.0.samples[0].pose.0 {
        p[0] += 0.25;
    }
    assert_eq!(
        PlanarTracks::try_from(tracks.0),
        Err(TrackingError::LowConfidence)
    );
    oversized["samples"] =
        serde_json::Value::Array(vec![serde_json::Value::Null; MAX_TRACK_FRAMES + 1]);
    let err = serde_json::from_value::<PlanarTracks>(oversized).unwrap_err();
    assert!(err.to_string().contains("10001"), "{err}");
}

#[test]
fn planar_rejects_mixed_grids_and_primaries() {
    let frames = |other: PointTrackingFrame| {
        let mut frames = [translate(0, 0), other].into_iter();
        PlanarTracks::analyze::<TrackingError>(
            Default::default(),
            &[time(0), time(1)],
            |_| Ok(frames.next().unwrap()),
            || false,
            |_, _| {},
        )
    };
    let small = PointTrackingFrame::from_rgba_f32(16, 16, &[0.; 16 * 16 * 4]).unwrap();
    assert_eq!(frames(small), Err(TrackingError::FrameExtentMismatch));
    let other = translate(0, 0).with_working_space(mondrian_core::WorkingColorSpace::LinearRec2020);
    assert!(matches!(
        frames(other),
        Err(TrackingError::InvalidSettings(_))
    ));
}

#[test]
fn planar_rejects_foldovers_created_only_during_interpolation() {
    let origin = PlanarPose::projective(PlanarRequest::default().corners).unwrap();
    let mut flipped = origin.0;
    flipped.reverse();
    // Both endpoint poses have positive areas. Ordinary linear interpolation
    // of their nodes at one half would collapse every cell.
    let mid =
        std::array::from_fn(|i| std::array::from_fn(|k| (origin.0[i][k] + flipped[i][k]) * 0.5));
    assert_eq!(
        PlanarPose::replay(PlanarMode::Mesh, origin, mid),
        Err(TrackingError::DegenerateTransform)
    );
}
