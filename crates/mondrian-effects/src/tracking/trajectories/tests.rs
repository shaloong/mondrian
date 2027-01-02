use super::*;
use crate::tracking::PointLoss;
fn time(n: i64) -> TimelineTime {
    TimelineTime::new(n, 100).unwrap()
}

fn request(reference: usize, positions: &[[f32; 2]]) -> TrackRequest {
    TrackRequest {
        reference,
        seeds: PointSeeds::Positions(positions.into()),
        matching: Default::default(),
    }
}

fn tracked(position: [f32; 2]) -> PointMatch {
    PointMatch::Tracked { position, confidence: 1., round_trip_error_px: 0. }
}

fn sequence(observations: &[(i64, PointMatch)]) -> PointTracks {
    TrackWire {
        request: request(0, &[[0.25, 0.5]]),
        raster: [100, 80],
        samples: observations
            .iter()
            .map(|&(n, m)| PointSample { time: time(n), observations: Box::new([m]) })
            .collect(),
    }
    .try_into()
    .unwrap()
}

#[test]
fn point_tracking_smoothing_uses_exact_intervals_and_stops_on_loss() {
    let lost = PointMatch::Lost(PointLoss::Occluded);
    let rows = sequence(&[
        (0, tracked([0.25, 0.5])),
        (1, tracked([0.26, 0.5])),
        (5, tracked([0.30, 0.5])),
        (8, lost),
        (9, lost),
    ]);
    let p = rows.smoothed_position(1, 0, 100).unwrap();
    assert!((p[0] - 0.26).abs() < 1e-6 && (p[1] - 0.5).abs() < 1e-6);
    let motion = rows.motion(2, 2., 100).unwrap();
    assert!((motion.translation[0] - 8.).abs() < 1e-5);
    assert_eq!((motion.angle, motion.scale, motion.support), (0., 1., 1));
    assert!(rows.motion(3, 2., 100).is_none());
    assert!((rows.motion_at(time(2), 2., 0).unwrap().translation[0] - 3.2).abs() < 1e-5);
    assert!(rows.position_at(time(6), 0, 0).is_none());
    assert!(rows.position_at(time(-1), 0, 0).is_none());
    assert!(rows.position_at(time(10), 0, 0).is_none());
    assert!(rows.motion(1, 2., 101).is_none());
    assert!(rows.motion(1, f64::NAN, 1).is_none());
    let noisy = sequence(&[
        (0, tracked([0.25, 0.5])),
        (1, tracked([0.65, 0.5])),
        (2, tracked([0.25, 0.5])),
    ]);
    assert!((noisy.smoothed_position(1, 0, 1).unwrap()[0] - 0.45).abs() < 1e-6);
}

#[test]
fn point_tracking_similarity_fits_display_geometry_and_rejects_outliers() {
    let before = [[0.1, 0.2], [0.2, 0.3], [0.1, 0.3], [0.15, 0.35]];
    // On a 200 x 100 physical grid: x' = 100 - 1.5*y, y' = 10 + 1.5*x.
    let after = [[0.35, 0.4], [0.275, 0.7], [0.275, 0.4], [0.95, 0.1]];
    let rows: PointTracks = TrackWire {
        request: request(0, &before),
        raster: [100, 100],
        samples: [before, after]
            .into_iter()
            .enumerate()
            .map(|(n, positions)| PointSample {
                time: time(n as i64),
                observations: positions.into_iter().map(tracked).collect(),
            })
            .collect(),
    }
    .try_into()
    .unwrap();
    let motion = rows.motion(1, 2., 0).unwrap();
    assert_eq!(motion.support, 3);
    assert!((motion.scale - 1.5).abs() < 1e-6);
    assert!((motion.angle - std::f64::consts::FRAC_PI_2).abs() < 1e-6);
    assert!(
        (motion.translation[0] - 100.).abs() < 1e-4 && (motion.translation[1] - 10.).abs() < 1e-4
    );
    let mut lost = rows;
    lost.samples[1].observations[2] = PointMatch::Lost(PointLoss::Ambiguous);
    assert!(lost.motion(1, 2., 0).is_none());
    lost.samples[1].observations[1..].fill(PointMatch::Lost(PointLoss::Ambiguous));
    assert!(lost.motion(1, 2., 0).is_none());
}

#[test]
fn point_tracking_wire_rejects_resurrection_and_invalid_evidence() {
    let lost = PointMatch::Lost(PointLoss::Ambiguous);
    let rows = sequence(&[(0, tracked([0.25, 0.5])), (1, lost), (2, lost)]);
    let value = serde_json::to_value(&rows).unwrap();
    assert_eq!(
        serde_json::from_value::<PointTracks>(value.clone()).unwrap(),
        rows
    );
    for (index, replacement) in [
        (2, serde_json::json!([tracked([0.3, 0.5])])),
        (0, serde_json::json!([lost])),
        (1, serde_json::json!([])),
    ] {
        let mut bad = value.clone();
        bad["samples"][index]["observations"] = replacement;
        assert!(serde_json::from_value::<PointTracks>(bad).is_err());
    }
    let mut bad = value;
    bad["samples"][1]["time"] = bad["samples"][0]["time"].clone();
    assert!(serde_json::from_value::<PointTracks>(bad).is_err());
}

#[test]
fn point_tracking_rejects_invalid_seeds_and_cancellation_before_decode() {
    let analyze = |request, cancel| {
        PointTracks::analyze::<TrackingError>(
            request,
            &[time(0)],
            |_| panic!("decode must not run"),
            || cancel,
            |_, _| panic!("no progress"),
        )
    };
    assert_eq!(
        analyze(request(0, &[[0.5; 2]]), true),
        Err(TrackingError::Canceled)
    );
    for spec in [
        request(0, &[]),
        request(0, &[[0.3; 2]; 2]),
        request(0, &[[f32::NAN; 2]]),
        request(1, &[[0.5; 2]]),
    ] {
        assert!(analyze(spec, false).is_err());
    }
}
