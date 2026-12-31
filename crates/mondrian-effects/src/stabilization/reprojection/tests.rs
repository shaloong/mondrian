use super::*;
use crate::stabilization::{
    tests::{freeze, observed},
    StabilizationFraming, StabilizationMotion, StabilizationSample,
};
use crate::tracking::Match;

fn t(i: i64) -> TimelineTime {
    TimelineTime::new(i, 30).unwrap()
}
fn path(samples: Vec<StabilizationSample>) -> StabilizationPath {
    freeze(samples, t(8))
        .prepare_path(
            StabilizationMotion::Lock,
            StabilizationFraming::ExposeEdges,
            1.,
            || false,
        )
        .unwrap()
}
fn warp(p: &StabilizationPath, index: i64) -> StabilizationWarp {
    StabilizationWarp::new(p.view_at(t(index)).unwrap()).unwrap()
}
fn quality() -> TrackingQuality {
    let StabilizationLink::Measured(q) = observed(t(1), 0., 0.).link else {
        unreachable!()
    };
    q
}

#[test]
fn residuals_require_dense_reliable_inliers_and_ignore_spurious_motion() {
    let matrix = crate::tracking::TrackingTransform::IDENTITY.matrix();
    let estimate = |pairs: &[Match], q| ResidualGrid::measure(pairs, matrix, [160, 120], q);
    let mut pairs = (0..12)
        .map(|i| {
            let x = 0.22 + f64::from(i % 4) * 0.05;
            let y = 0.22 + f64::from(i / 4) * 0.06;
            Match { from: [x, y], to: [x + 0.75 / 160., y] }
        })
        .collect::<Vec<_>>();
    let empty = ResidualGrid::default();
    assert_eq!(estimate(&pairs[..2], quality()), empty);
    assert_eq!(
        estimate(&pairs, TrackingQuality { rms_error_px: 2., ..quality() }),
        empty
    );
    let supported = estimate(&pairs, quality());
    assert_eq!(supported.0[5], [1536, 0]);
    assert_eq!(supported.0[15], [0; 2]);
    pairs.push(Match { from: [0.2, 0.2], to: [0.3, 0.2] });
    assert_eq!(estimate(&pairs, quality()), supported);
    assert!(!supported.valid(StabilizationLink::ShotBoundary));
    assert!(!ResidualGrid([[i16::MIN, 0]; N]).valid(StabilizationLink::Measured(quality())));
}

#[test]
fn local_warp_removes_jitter_without_penalizing_constant_velocity_or_creating_new_holes() {
    let first = observed(t(0), 0., 0.);
    let mut center = observed(t(1), 0., 0.);
    center.residual = ResidualGrid([[1024, 0]; N]);
    let mut last = observed(t(3), 0., 0.);
    last.residual = ResidualGrid([[2048, 0]; N]);
    let project = |last| {
        let p = path(vec![first, center, last]);
        p.reproject(&warp(&p, 1), t(1), t(0), t(0), 1., 0.)
    };
    let constant = project(last);
    assert!(constant.as_ref().is_none_or(|g| g.deform([0., 0.])[0].abs() < 1e-7));
    last.residual = ResidualGrid([[-1024, 0]; N]);
    let g = project(last).unwrap();
    assert_eq!(g.history_offset(), None);
    let displacement = g.deform([0., 0.]);
    assert!((displacement[0] - 0.5 / 160.).abs() < 1e-7);
    assert_eq!(displacement[1], 0.);
    assert_eq!(g.deform([0.5, 0.]), [0.5, 0.]);
    assert_eq!(g.deform([0.2, -0.5]), [0.2, -0.5]);
    last.link = StabilizationLink::ShotBoundary;
    last.residual = ResidualGrid::default();
    assert!(project(last).is_none());
}

#[test]
fn history_never_crosses_an_untrusted_interval_trim_or_shot() {
    let mut samples = vec![
        observed(t(0), 0., 0.),
        observed(t(1), 0.125, 0.),
        observed(t(2), 0.25, 0.),
    ];
    let select = |samples: &[StabilizationSample], i, earliest, limit| {
        let p = path(samples.to_vec());
        p.reproject(&warp(&p, i), t(i), t(earliest), t(limit), 0., 0.)
            .and_then(|g| g.history_offset())
    };
    assert_eq!(select(&samples, 0, 0, -3), None);
    assert_eq!(select(&samples, 1, 0, -3), Some(t(-1)));
    assert_eq!(select(&samples, 1, 1, -3), None);
    assert_eq!(select(&samples, 2, 0, -3), Some(t(-2)));
    assert_eq!(select(&samples, 2, 0, -1), Some(t(-1)));
    samples[1].link =
        StabilizationLink::Measured(TrackingQuality { feature_coverage: 0.01, ..quality() });
    assert_eq!(select(&samples, 1, 0, -3), None);
    assert_ne!(select(&samples, 2, 0, -3), Some(t(-2)));
    samples[1].pose = Pose::IDENTITY;
    samples[1].link = StabilizationLink::ShotBoundary;
    assert_eq!(select(&samples, 2, 0, -3), Some(t(-1)));
}

#[test]
fn temporal_fill_uses_registered_coverage_and_preserves_transparent_interiors() {
    let p = path(vec![observed(t(0), 0., 0.), observed(t(1), 0.25, 0.)]);
    let grade = p.reproject(&warp(&p, 1), t(1), t(0), t(-1), 0., 0.).unwrap();
    let extent = crate::EffectFrameExtent::new(4, 1);
    let format = crate::EffectValueFormat::new(
        crate::EffectWorkingPrecision::Float32,
        crate::EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightCoverage,
    );
    let pixels = [
        [1., 0., 0., 1.],
        [3., 0., 0., 0.],
        [0., 2., 0., 1.],
        [0., 0., 1., 0.5],
    ];
    let primary = EffectFloatFrameView::new(
        extent,
        format,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        &pixels,
    );
    let previous = [
        [3., 0., 0., 1.],
        [4., 1., 0., 1.],
        [200., 0., 0., 0.],
        [1., -1., 2., 0.5],
    ];
    let old = EffectFloatFrameView::new(
        extent,
        format,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        &previous,
    );
    let mut history = AuxiliaryFloatFrame::new(old, AuxiliaryPolicy::MATCH_PRIMARY);
    let run = |frame| {
        grade
            .apply(primary, Some(frame), &mut || {
                Ok::<_, EffectFloatFrameError>(())
            })
            .unwrap()
    };
    let result = run(history);
    assert_eq!(result, [[0.; 4], pixels[2], pixels[3], previous[3]]);
    history.transform[2] = -0.125;
    assert_eq!(run(history)[3], [1., -1., 2., 0.25]);
    history.transform[2] = 0.25;
    assert_eq!(run(history)[3], [0.; 4]);
    let mut visits = 0;
    assert!(grade
        .apply(primary, Some(history), &mut || {
            visits += 1;
            if visits == 2 {
                Err(EffectFloatFrameError::AllocationUnavailable { required_bytes: 0 })
            } else {
                Ok(())
            }
        })
        .is_err());
    assert_eq!(visits, 2);
}
