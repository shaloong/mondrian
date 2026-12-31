use super::*;
use crate::stabilization::{
    stabilize_frame_f32, Pose, StabilizationAnalysis, StabilizationError, StabilizationFraming,
    StabilizationMethod, StabilizationMotion, StabilizationReplay, StabilizationWarp,
};
use crate::tracking::TrackingQuality;
use mondrian_core::TimelineTime;

fn time(i: i64) -> TimelineTime {
    TimelineTime::new(i, 30).unwrap()
}
fn sample(i: i64, x: f64, y: f64) -> StabilizationSample {
    StabilizationSample {
        residual: Default::default(),
        time: time(i),
        pose: Pose([x, y, 0., 0., 0., 0., 0., 0.]),
        link: if i == 0 {
            StabilizationLink::FirstFrame
        } else {
            StabilizationLink::Measured(TrackingQuality {
                inlier_features: 24,
                matched_features: 24,
                inlier_ratio: 1.,
                feature_coverage: 0.8,
                rms_error_px: 0.05,
            })
        },
    }
}
fn replay() -> StabilizationReplay {
    StabilizationReplay {
        motion: StabilizationMotion::Smooth { radius_seconds: 0. },
        framing: StabilizationFraming::ExposeEdges,
        preserve_scale: false,
        additional_scale: 1.,
        readout: 1.,
        direction: ScanDirection::TopToBottom,
    }
}
const RASTER: [u32; 2] = [192, 96];

#[test]
fn stabilization_scan_uses_observed_row_and_source_time_on_both_axes() {
    let samples = [
        sample(0, 0., 0.),
        sample(1, 0.04, 0.02),
        sample(2, 0.12, 0.06),
    ];
    let targets = [0, 1, 3].map(|t| SourceSampleTarget::covering(time(t)));
    let reversed = [3, 2, 0].map(|t| SourceSampleTarget::strict_predecessor(time(t)));
    let field = |times: &[_], direction| estimate(&samples, times, 1, RASTER, 0.75, direction);
    let down = field(&targets, ScanDirection::TopToBottom);
    // Local harmonic period is 4/3 ticks. 75% readout is precisely one tick.
    assert!((down.velocity[0] - 0.04).abs() < 1.0e-12);
    let z = [0.23, -0.33];
    let q = down.observed(z).unwrap();
    assert!((q[0] - z[0] - 0.04 * q[1]).abs() < 1.0e-12);
    assert!((q[1] - z[1] - 0.02 * q[1]).abs() < 1.0e-12);
    assert_eq!(down, field(&reversed, ScanDirection::BottomToTop));
    let left = field(&targets, ScanDirection::RightToLeft);
    assert_eq!(left, field(&reversed, ScanDirection::LeftToRight));
    let q = left.observed(z).unwrap();
    assert!((q[0] - z[0] + 0.04 * q[0]).abs() < 1.0e-12);
    assert!((q[1] - z[1] + 0.02 * q[0]).abs() < 1.0e-12);
    for e in [down, left] {
        let cpu = observe(z.map(|v| v as f32), e.controls()).unwrap();
        let expected = e.observed(z).unwrap();
        for i in 0..2 {
            assert!((expected[i] - f64::from(cpu[i])).abs() < 1.0e-7);
        }
    }
}

#[test]
fn stabilization_scan_suppresses_unobservable_and_degenerate_motion() {
    let times = [0, 1, 2].map(|t| SourceSampleTarget::covering(time(t)));
    let times2 = [0, 1, 1].map(|t| SourceSampleTarget::covering(time(t)));
    let times3 = [0, 1, 0].map(|t| SourceSampleTarget::covering(time(t)));
    let samples = [sample(0, 0., 0.), sample(1, 0.04, 0.), sample(2, 0.08, 0.)];
    let at = |s: &[_], t: &[_]| estimate(s, t, 1, RASTER, 1., ScanDirection::TopToBottom);
    assert_ne!(at(&samples, &times), Exposure::OFF);
    assert_eq!(at(&samples, &times2), Exposure::OFF);
    assert_eq!(at(&samples, &times3), Exposure::OFF);
    for link in [
        StabilizationLink::ShotBoundary,
        StabilizationLink::IdenticalFrame,
        StabilizationLink::InsufficientTexture,
        StabilizationLink::UnreliableMotion,
    ] {
        let mut s = samples;
        s[2].link = link;
        assert_eq!(at(&s, &times), Exposure::OFF);
    }
    let StabilizationLink::Measured(good) = samples[1].link else {
        unreachable!()
    };
    for q in [
        TrackingQuality { inlier_features: 7, ..good },
        TrackingQuality { inlier_ratio: 0.5, ..good },
        TrackingQuality { feature_coverage: 0.01, ..good },
        TrackingQuality { rms_error_px: 1.5, ..good },
    ] {
        let mut s = samples;
        s[1].link = StabilizationLink::Measured(q);
        assert_eq!(at(&s, &times), Exposure::OFF);
    }
    let mut s = samples;
    s[2].pose = Pose::IDENTITY;
    assert_eq!(at(&s, &times), Exposure::OFF);
    let fast = [sample(0, 0., 0.), sample(1, 0., 0.4), sample(2, 0., 0.8)];
    assert_eq!(at(&fast, &times), Exposure::OFF);
    let mut perspective = samples;
    perspective[2].pose.0[6] = 0.7;
    assert_eq!(at(&perspective, &times), Exposure::OFF);
}

#[test]
fn stabilization_scan_corrects_a_known_sensor_ramp_without_global_correction() {
    let samples = [sample(0, 0., 0.), sample(1, 0.1, 0.)];
    let times = [0, 1].map(|t| SourceSampleTarget::covering(time(t)));
    let analysis = StabilizationAnalysis::from_samples(
        StabilizationMethod::Translation,
        RASTER,
        Box::new(samples),
        time(2),
    )
    .unwrap();
    let path = analysis.prepare_replay(replay(), Some(&times), || false).unwrap();
    let view = path.view_at(time(1)).unwrap();
    let warp = StabilizationWarp::new(view).unwrap();
    assert!(!warp.is_identity());
    assert_eq!(
        warp.sampling().gpu_controls(),
        [1., 0., 0., 0., 1., 0., 0., 0., 1.]
    );
    let (width, height) = (101, 61);
    let mut ramp = (0..width * height)
        .map(|i| {
            let u = ((i % width) as f32 + 0.5) / width as f32;
            let v = ((i / width) as f32 + 0.5) / height as f32;
            [u - 0.1 * (v - 0.5), -0.3, 1.25, 0.65]
        })
        .collect::<Vec<_>>();
    assert!(stabilize_frame_f32(&mut ramp, width, height, warp));
    assert_eq!(ramp[0], [0.; 4]);
    let mut limited = replay();
    limited.framing = StabilizationFraming::AutoZoom {
        max_scale: 1.04,
        action_safe_margin: 0.,
        crop_balance: 1.,
    };
    let cropped = analysis
        .prepare_replay(limited, Some(&times), || false)
        .unwrap()
        .view_at(time(1))
        .unwrap();
    assert_eq!(cropped.zoom, 1.04);
    assert!((cropped.scan.velocity[0] - (1. - 1. / 1.04)).abs() < 1.0e-12);
    assert!(!cropped.exposes_edges());
    assert!(matches!(
        analysis.prepare_replay(replay(), Some(&times[..1]), || false),
        Err(StabilizationError::InvalidAnalysis)
    ));
    for row in ramp.chunks_exact(width) {
        for (x, pixel) in row.iter().enumerate().take(width - 7).skip(7) {
            assert!((pixel[0] - (x as f32 + 0.5) / width as f32).abs() < 1.0e-6);
            assert!((pixel[3] - 0.65).abs() < 1.0e-6);
        }
    }
    for readout in [f64::INFINITY, f64::NAN, -0.001, 1.01] {
        assert!(matches!(
            analysis.prepare_replay(
                StabilizationReplay { readout, ..replay() },
                Some(&times),
                || false
            ),
            Err(StabilizationError::InvalidControls)
        ));
    }
}

#[test]
fn stabilization_scan_preserves_crop_constraints_during_roll_and_resets_at_cut() {
    let mut samples = [
        sample(0, 0., 0.),
        sample(1, 0.025, -0.01),
        sample(2, 0.05, -0.02),
        sample(3, 0., 0.),
    ];
    samples[1].pose.0[2] = 0.04;
    samples[2].pose.0[2] = 0.08;
    samples[3].link = StabilizationLink::ShotBoundary;
    let times = [0, 1, 2, 3].map(|t| SourceSampleTarget::covering(time(t)));
    let analysis = StabilizationAnalysis::from_samples(
        StabilizationMethod::Similarity,
        RASTER,
        Box::new(samples),
        time(4),
    )
    .unwrap();
    let plan = analysis
        .prepare_replay(
            StabilizationReplay {
                motion: StabilizationMotion::Lock,
                framing: StabilizationFraming::AutoZoom {
                    max_scale: 1.5,
                    action_safe_margin: 0.,
                    crop_balance: 0.5,
                },
                ..replay()
            },
            Some(&times),
            || false,
        )
        .unwrap();
    let mid = plan.view_at(time(1)).unwrap();
    assert!(mid.zoom > 1.);
    assert!(mid.scan.velocity[3].abs() > 0.01 && mid.scan.velocity[4].abs() > 0.05);
    for t in 0..30 {
        let v = plan.view_at(TimelineTime::new(t, 300).unwrap()).unwrap();
        assert_eq!(v.zoom, mid.zoom);
        assert!(!v.exposes_edges());
    }
    assert_eq!(plan.view_at(time(3)).unwrap(), StabilizedView::IDENTITY);
}
