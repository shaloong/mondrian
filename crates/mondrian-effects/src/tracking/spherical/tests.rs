use super::*;
use glam::{DMat3, DVec3};
use std::f64::consts::TAU;

fn time(n: i64) -> TimelineTime {
    TimelineTime::new(n, 24).unwrap()
}

fn measured(q: DQuat) -> SphericalEvidence {
    SphericalEvidence::Measured {
        rotation: q.to_array().map(|x| x as f32),
        support: 12,
        matched: 16,
        rms_radians: 0.002,
    }
}

fn motion(times: &[TimelineTime], segments: Vec<SphericalEvidence>) -> SphericalMotion {
    MotionWire {
        raster: [160, 80],
        times: times.into(),
        segments: segments.into_boxed_slice(),
    }
    .try_into()
    .unwrap()
}

fn matrix(data: &SphericalMotion, t: TimelineTime, settings: SphericalSettings) -> DMat3 {
    let rows = data.correction_at(t, settings).unwrap().unwrap();
    let matrix = DMat3::from_cols_array_2d(&rows).transpose();
    assert!((matrix.determinant() - 1.).abs() < 1e-12);
    assert!((matrix * matrix.transpose()).abs_diff_eq(DMat3::IDENTITY, 1e-12));
    matrix
}

fn orientation(evidence: SphericalEvidence) -> DQuat {
    let SphericalEvidence::Measured { rotation, .. } = evidence else {
        panic!("expected measured orientation, got {evidence:?}");
    };
    DQuat::from_array(rotation.map(f64::from)).normalize()
}

fn texture(x: i32, y: i32, seed: u32) -> f32 {
    let mut v = (x as u32).wrapping_mul(0x6721_aa95) ^ (y as u32).wrapping_mul(0x7147_af75) ^ seed;
    v = (v ^ (v >> 16)).wrapping_mul(0x7feb_352d);
    v = (v ^ (v >> 15)).wrapping_mul(0x846c_a68b);
    ((v ^ (v >> 16)) & 255) as f32 / 255.
}

fn frame(dx: i32, seed: u32) -> PointTrackingFrame {
    let pixels = (0..80)
        .flat_map(|y| {
            (0..160).flat_map(move |x: i32| {
                let v = texture((x - dx).rem_euclid(160), y, seed);
                [v, 1.2 * v, -0.5 * v, 1.]
            })
        })
        .collect::<Vec<_>>();
    PointTrackingFrame::from_rgba_f32(160, 80, &pixels).unwrap()
}

#[test]
fn spherical_yaw_from_periodic_pixels_maps_destination_to_source() {
    let times = [time(0), time(1), time(2)];
    let mut decoded = vec![];
    let mut progress = vec![];
    let data = SphericalMotion::analyze::<TrackingError>(
        &times,
        |i| {
            decoded.push(i);
            Ok(frame([0, 5, 0][i], 47))
        },
        || false,
        |index, total| progress.push((index, total)),
    )
    .unwrap();
    assert_eq!(decoded, [0, 1, 2]);
    assert_eq!(progress, [(1, 3), (2, 3), (3, 3)]);
    assert_eq!(data.raster(), [160, 80]);
    assert_eq!(data.times(), times);
    let expected = 5. * TAU / 160.;
    for (i, sign) in [(0, 1.), (1, -1.)] {
        let evidence = data.evidence(i).unwrap();
        // Every sector, including templates crossing the longitude seam, agrees.
        assert!(
            matches!(evidence, SphericalEvidence::Measured { support, .. }
            if usize::from(support) == SECTORS * BANDS)
        );
        let estimate = orientation(evidence);
        assert!(estimate.angle_between(DQuat::from_rotation_y(sign * expected)) < 0.002);
    }
    let corrected = matrix(&data, time(1), SphericalSettings::default()) * DVec3::Z;
    assert!(corrected.x.atan2(corrected.z) > expected * 0.88);
    assert!(corrected.y.abs() < 0.002);
}

#[test]
fn spherical_fit_preserves_three_axes_under_independent_object_motion() {
    let q = DQuat::from_scaled_axis(DVec3::new(0.07, -0.13, 0.03));
    let make = |i: usize, range: f64| {
        let angle = range * i as f64 / 30.;
        let y = ((i % 7) as f64 - 3.) * range * 0.03;
        let from = DVec3::new(angle.sin(), y, angle.cos()).normalize();
        let to = if i.is_multiple_of(4) {
            DQuat::from_rotation_x(0.45)
        } else {
            q
        } * from;
        fit::Pair { from, to, weight: 1. }
    };
    let solve = |range| {
        let pairs = (0..30).map(|i| make(i, range)).collect::<Vec<_>>();
        fit::estimate(&pairs, 0.02, &mut || false).unwrap()
    };
    assert!(orientation(solve(TAU)).angle_between(q) < 1e-6);
    assert_eq!(solve(0.01), SphericalEvidence::Insufficient);
    assert_eq!(solve(0.), SphericalEvidence::Insufficient);
}

#[test]
fn spherical_cut_and_weak_texture_break_continuity() {
    let flat = PointTrackingFrame::from_rgba_f32(160, 80, &vec![0.; 160 * 80 * 4]).unwrap();
    let data = SphericalMotion::analyze::<TrackingError>(
        &(0..6).map(time).collect::<Vec<_>>(),
        |i| {
            Ok(match i {
                0 | 1 => frame(0, 4),
                2 => frame(0, 670),
                3 => frame(2, 670),
                _ => flat.clone(),
            })
        },
        || false,
        |_, _| {},
    )
    .unwrap();
    assert_eq!(orientation(data.evidence(0).unwrap()), DQuat::IDENTITY);
    assert_eq!(data.evidence(1), Some(SphericalEvidence::Cut));
    assert!(matches!(
        data.evidence(2),
        Some(SphericalEvidence::Measured { .. })
    ));
    assert_eq!(data.evidence(3), Some(SphericalEvidence::Cut));
    assert_eq!(data.evidence(4), Some(SphericalEvidence::Insufficient));
    assert_eq!(data.evidence(5), None);
    let settings = SphericalSettings::default();
    for stamp in [
        time(-1),
        time(0),
        time(1),
        TimelineTime::new(3, 48).unwrap(),
        time(4),
        time(5),
        time(6),
    ] {
        assert_eq!(data.correction_at(stamp, settings).unwrap(), None);
    }
    assert!(data.correction_at(time(2), settings).unwrap().is_some());
}

#[test]
fn spherical_axes_keep_level_and_exact_time_interpolation_are_independent() {
    let q = DQuat::from_scaled_axis(DVec3::new(0.16, -0.12, 0.08));
    let data = motion(
        &[time(0), time(1), time(2)],
        vec![measured(q), measured(q.conjugate())],
    );
    let options = SphericalSettings {
        smoothing: 100.,
        keep_level: false,
        ..Default::default()
    };
    let full = matrix(&data, time(1), options);
    assert!(DQuat::from_mat3(&full).angle_between(q) < 0.015);
    for (direction, axis) in [
        (SphericalDirection::Horizontal, DVec3::Y),
        (SphericalDirection::Vertical, DVec3::X),
    ] {
        let restricted = matrix(&data, time(1), SphericalSettings { direction, ..options });
        assert!((restricted * axis).abs_diff_eq(axis, 1e-12));
        assert!((restricted * DVec3::Z).distance(DVec3::Z) > 0.09);
    }
    let off = SphericalSettings { smoothing: 0., ..options };
    assert!(data.correction_at(time(1), off).unwrap().is_none());
    let level = SphericalSettings { keep_level: true, ..off };
    let output = matrix(&data, time(1), level).transpose() * (q * DVec3::Y);
    assert!(output.x.abs() < 1e-7 && output.y > 0.);
    let start = i64::MAX - 50;
    let tilt = motion(
        &[time(start), time(start + 4), time(start + 7)],
        vec![
            measured(DQuat::from_rotation_z(-0.3)),
            SphericalEvidence::Insufficient,
        ],
    );
    let corrected = matrix(&tilt, time(start + 1), level);
    assert!(corrected.abs_diff_eq(DMat3::from_rotation_z(-0.075), 1e-7));
    assert!(tilt.correction_at(time(start + 5), level).unwrap().is_none());
    assert!(tilt.correction_at(time(start + 7), level).unwrap().is_none());
}

#[test]
fn spherical_constant_speed_crossing_the_antimeridian_has_no_spurious_kink() {
    // Nonuniform time steps, including a transition through pi yaw.
    let steps = (0..91).map(|i| i + i / 2).collect::<Vec<i64>>();
    let times = steps.iter().copied().map(time).collect::<Vec<_>>();
    let segments = steps
        .windows(2)
        .map(|p| measured(DQuat::from_rotation_y((p[1] - p[0]) as f64 * 0.05)))
        .collect();
    let data = motion(&times, segments);
    for i in 61..66 {
        let settings = SphericalSettings { smoothing: 100., ..Default::default() };
        if let Some(m) = data.correction_at(time(i), settings).unwrap() {
            assert!(DMat3::from_cols_array_2d(&m).abs_diff_eq(DMat3::IDENTITY, 1e-6));
        }
    }
}

#[test]
fn spherical_archive_is_bounded_and_rebuilds_derived_path() {
    let data = motion(
        &[time(0), time(1)],
        vec![measured(DQuat::from_rotation_y(0.15))],
    );
    let wire = serde_json::to_string(&data).unwrap();
    let restored = serde_json::from_str::<SphericalMotion>(&wire).unwrap();
    assert_eq!(restored, data);
    assert!(!wire.contains("path"));
    let value = serde_json::to_value(&data).unwrap();
    let mut unordered = value.clone();
    unordered["times"][1] = value["times"][0].clone();
    assert!(serde_json::from_value::<SphericalMotion>(unordered).is_err());
    for (key, bad) in [
        ("rotation", serde_json::json!([0., 0., 0., 0.])),
        ("rotation", serde_json::json!([0., 1., 0., 0.])),
        ("rotation", serde_json::json!([0., 0., 0., -1.])),
        ("support", serde_json::json!(5)),
        ("support", serde_json::json!(17)),
        ("matched", serde_json::json!(24)),
        ("matched", serde_json::json!(49)),
        ("rms_radians", serde_json::json!(-0.1)),
        ("rms_radians", serde_json::json!(0.1)),
    ] {
        let mut changed = value.clone();
        changed["segments"][0]["measured"][key] = bad;
        assert!(
            serde_json::from_value::<SphericalMotion>(changed).is_err(),
            "{key}"
        );
    }
    let times = (0..=MAX_TRACK_FRAMES as i64).map(time).collect::<Vec<_>>();
    let longest = motion(
        &times[..MAX_TRACK_FRAMES],
        vec![SphericalEvidence::Cut; MAX_TRACK_FRAMES - 1],
    );
    assert!(longest.retained_bytes() < 1024 * 1024);
    let mut over = serde_json::to_value(longest).unwrap();
    over["times"] = serde_json::json!(times);
    over["segments"].as_array_mut().unwrap().push(serde_json::json!("cut"));
    assert!(serde_json::from_value::<SphericalMotion>(over).is_err());
    for smoothing in [-1., 101., f32::NAN, f32::INFINITY] {
        assert!(data
            .correction_at(
                time(0),
                SphericalSettings { smoothing, ..Default::default() }
            )
            .is_err());
    }
}

#[test]
fn spherical_invalid_input_and_cancellation_never_publish_partial_motion() {
    let analyze =
        |stamps: &[TimelineTime],
         load: &mut dyn FnMut(usize) -> Result<PointTrackingFrame, TrackingError>| {
            SphericalMotion::analyze(stamps, load, || false, |_, _| {})
        };
    let times = [time(0), time(1)];
    assert!(analyze(&[time(1), time(1)], &mut |_| unreachable!()).is_err());
    assert_eq!(
        analyze(&times, &mut |i| if i == 0 {
            Ok(frame(0, 4))
        } else {
            Err(TrackingError::InvalidRegion)
        }),
        Err(TrackingError::InvalidRegion)
    );
    assert_eq!(
        analyze(&times, &mut |i| if i == 0 {
            Ok(frame(0, 4))
        } else {
            PointTrackingFrame::from_rgba_f32(32, 16, &[0.; 2048])
        }),
        Err(TrackingError::FrameExtentMismatch)
    );
    assert!(matches!(
        analyze(&times, &mut |i| Ok(if i == 0 {
            frame(0, 4)
        } else {
            frame(2, 4).with_working_space(mondrian_core::WorkingColorSpace::AcesCg)
        })),
        Err(TrackingError::InvalidSettings(_))
    ));
    let mut checks = 0;
    let canceled = SphericalMotion::analyze::<TrackingError>(
        &times,
        |i| Ok(frame(i as i32, 1)),
        || {
            checks += 1;
            checks >= 100
        },
        |_, _| {},
    );
    assert_eq!(canceled, Err(TrackingError::Canceled));
}

#[test]
fn spherical_three_axis_reprojection_matches_measured_bearings() {
    use std::f64::consts::PI;
    let q = DQuat::from_scaled_axis(DVec3::new(0.04, 0.08, -0.045));
    let rotated = || {
        let mut pixels = Vec::with_capacity(160 * 80 * 4);
        for y in 0..80 {
            for x in 0..160 {
                let (sx, cx) = (TAU * ((x as f64 + 0.5) / 160. - 0.5)).sin_cos();
                let (sy, cy) = (PI * (0.5 - (y as f64 + 0.5) / 80.)).sin_cos();
                let p = q.conjugate() * DVec3::new(sx * cy, sy, cx * cy);
                let u = 160. * (p.x.atan2(p.z) / TAU + 0.5) - 0.5;
                let v = 80. * (0.5 - p.y.asin() / PI) - 0.5;
                let sample = |dx, dy| {
                    let column: i32 = u.floor() as i32 + dx;
                    let row: i32 = v.floor() as i32 + dy;
                    texture(column.rem_euclid(160), row.clamp(0, 79), 41)
                };
                let a = (u - u.floor()) as f32;
                let b = (v - v.floor()) as f32;
                let row = |dy| sample(0, dy) * (1. - a) + sample(1, dy) * a;
                let value = row(0) * (1. - b) + row(1) * b;
                pixels.extend([value, 1.2 * value, -0.5 * value, 1.]);
            }
        }
        PointTrackingFrame::from_rgba_f32(160, 80, &pixels).unwrap()
    };
    let data = SphericalMotion::analyze::<TrackingError>(
        &[time(0), time(1)],
        |i| Ok(if i == 0 { frame(0, 41) } else { rotated() }),
        || false,
        |_, _| {},
    )
    .unwrap();
    let estimate = orientation(data.evidence(0).unwrap());
    assert!(estimate.angle_between(q) < 0.008, "{estimate:?}");
}
