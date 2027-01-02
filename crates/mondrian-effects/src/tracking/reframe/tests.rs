use super::super::{PointTrackingFrame, TrackingError};
use super::*;
use mondrian_core::{
    PictureOrientation, PictureStreamMetadata, Resolution, ResolvedPictureGeometry,
    SampleAspectRatio,
};

fn t(n: i64) -> TimelineTime {
    TimelineTime::new(n, 30).unwrap()
}
fn image(w: u32, h: u32, pixel: impl Fn(i32, i32) -> [f32; 4]) -> PointTrackingFrame {
    PointTrackingFrame::from_working_frame(
        mondrian_core::WorkingRgbaF32Frame {
            width: w,
            height: h,
            color_space: WorkingColorSpace::LinearRec709,
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            data: (0..w * h).map(|i| pixel((i % w) as i32, (i / w) as i32)).collect(),
        },
        || false,
    )
    .unwrap()
}
fn picture(orientation: PictureOrientation, sar: u32) -> ResolvedPictureGeometry {
    ResolvedPictureGeometry::resolve(
        Resolution { width: 160, height: 80 },
        PictureStreamMetadata {
            orientation,
            sample_aspect_ratio: SampleAspectRatio::new(sar, 1),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap()
}
fn analyze(
    length: usize,
    request: ReframeRequest,
    frame: impl FnMut(usize) -> PointTrackingFrame,
) -> ReframeAnalysis {
    let times = (0..length as i64).map(t).collect::<Vec<_>>();
    let mut frame = frame;
    ReframeAnalysis::analyze(
        request,
        &times,
        |i| Ok::<_, TrackingError>(frame(i)),
        || false,
        |_, _| {},
    )
    .unwrap()
}
#[test]
fn reframe_tracks_dark_and_isoluminant_foregrounds_in_both_directions() {
    for (bg, fg) in [
        ([1., 1., 1., 1.], [0., 0., 0., 1.]),
        (
            [0.5, 0.5, 0.5, 1.],
            [1., 0.5 - 0.5 * 0.2126 / 0.7152, 0.5, 1.],
        ),
    ] {
        let request = ReframeRequest { reference: 3, ..Default::default() };
        let run = analyze(7, request, |i| {
            image(160, 80, |x, y| {
                if (x - 25 - i as i32 * 12).abs() <= 9 && (y - 37).abs() <= 14 {
                    fg
                } else {
                    bg
                }
            })
        });
        for (i, s) in run.samples().iter().enumerate() {
            assert!(
                (s.center[0] * 160. - (25.5 + i as f32 * 12.)).abs() < 2.,
                "{s:?}"
            );
            assert!((s.center[1] * 80. - 37.5).abs() < 2.);
            assert!(!s.cut_before && s.confidence > 0.3);
        }
    }
}
#[test]
fn reframe_action_prefers_a_moving_subject_over_a_larger_static_region() {
    let compute = |preference| {
        analyze(
            6,
            ReframeRequest { preference, reference: 2, ..Default::default() },
            |i| {
                image(160, 80, |x, y| {
                    if (x - 35).abs() < 21 && (y - 38).abs() < 23 {
                        [1., 0.2, 0.1, 1.]
                    } else if (x - 91 - i as i32 * 8).abs() < 8 && (y - 42).abs() < 10 {
                        [0.12, 0.65, 0.25, 1.]
                    } else {
                        [0., 0., 0., 1.]
                    }
                })
            },
        )
    };
    let subject = compute(ReframePreference::Subject);
    let action = compute(ReframePreference::Action);
    for (i, (a, b)) in subject.samples().iter().zip(action.samples()).enumerate() {
        assert!((a.center[0] * 160. - 35.5).abs() < 3., "{a:?}");
        assert!(
            (b.center[0] * 160. - (91.5 + i as f32 * 8.)).abs() < 3.,
            "{b:?}"
        );
    }
}
#[test]
fn reframe_cuts_survive_reverse_walk_and_never_blend() {
    let run = analyze(
        8,
        ReframeRequest { reference: 6, ..Default::default() },
        |i| {
            image(160, 80, |x, y| {
                let center = if i < 4 { 20 } else { 140 };
                if (x - center).abs() < 10 && (y - 40).abs() < 20 {
                    [0.5; 4]
                } else if i < 4 {
                    [0., 0., 0., 1.]
                } else {
                    [1.; 4]
                }
            })
        },
    );
    assert_eq!(
        run.samples()
            .iter()
            .filter(|s| s.cut_before)
            .map(|s| s.time)
            .collect::<Vec<_>>(),
        [t(4)]
    );
    let layout = ReframeLayout {
        aspect: ReframeAspect::Portrait9x16,
        smoothing: 100.,
        ..Default::default()
    };
    let crop =
        |time| run.crop_at(time, picture(PictureOrientation::Identity, 1), 1., layout).unwrap();
    assert_eq!(crop(t(3)), crop(TimelineTime::new(7, 60).unwrap()));
    assert!(crop(t(3)).center[0] < 0.2 && crop(t(4)).center[0] > 0.8);
}

#[test]
fn reframe_layout_honors_cardinal_orientation_non_square_pixels_and_zoom_limits() {
    let run = analyze(1, ReframeRequest::default(), |_| {
        image(160, 80, |x, y| {
            if (x - 25).abs() < 5 && (y - 50).abs() < 6 {
                [2., 0.1, 0., 1.]
            } else {
                [0., 0., 0., 1.]
            }
        })
    });
    let picture = picture(PictureOrientation::RotateClockwise90, 2);
    for (aspect, expected) in [
        (ReframeAspect::Sequence, 1.5),
        (ReframeAspect::Square, 1.),
        (ReframeAspect::Portrait4x5, 0.8),
        (ReframeAspect::Portrait9x16, 9. / 16.),
        (ReframeAspect::Landscape16x9, 16. / 9.),
        (ReframeAspect::Custom(2.4), 2.4),
    ] {
        for max_zoom_percent in [100., 150., 300.] {
            let layout = ReframeLayout { aspect, smoothing: 0., max_zoom_percent };
            let crop = run.crop_at(t(0), picture, 1.5, layout).unwrap();
            assert!(
                (crop.extent[0] / crop.extent[1] * picture.display_aspect_ratio() - expected).abs()
                    < 1e-8
            );
            assert!((1.0..=f64::from(max_zoom_percent) / 100.).contains(&crop.zoom));
            assert!(crop.center[1] < 0.3);
            for (c, e) in crop.center.into_iter().zip(crop.extent) {
                assert!(c >= e * 0.5 - 1e-9 && c + e * 0.5 <= 1. + 1e-9);
            }
        }
    }
}

#[test]
fn reframe_transparent_highlights_have_no_salience_and_empty_frames_stay_centered() {
    let run = analyze(3, ReframeRequest::default(), |i| {
        image(120, 80, |x, y| {
            [x as f32 * 1e12, y as f32 * 1e12, i as f32, 0.]
        })
    });
    assert!(run.samples().iter().all(|s| s.center == [0.5; 2]
        && s.extent == [1.; 2]
        && s.confidence == 0.
        && !s.cut_before));
    let crop = run
        .crop_at(
            t(2),
            picture(PictureOrientation::Identity, 1),
            1.,
            Default::default(),
        )
        .unwrap();
    assert_eq!((crop.center, crop.zoom), ([0.5; 2], 1.));
}

#[test]
fn reframe_wire_rejects_invalid_chronology_geometry_and_settings() {
    let run = analyze(2, ReframeRequest::default(), |_| {
        image(100, 50, |_, _| [1.; 4])
    });
    let json = serde_json::to_value(&run).unwrap();
    assert_eq!(
        serde_json::from_value::<ReframeAnalysis>(json.clone()).unwrap(),
        run
    );
    for (key, value) in [
        ("time", serde_json::json!(t(1))),
        ("cut_before", true.into()),
        ("center", serde_json::json!([1., 0.])),
        ("extent", serde_json::json!([0., 1.])),
        ("confidence", (-0.1).into()),
    ] {
        let mut invalid = json.clone();
        invalid["samples"][0][key] = value;
        assert!(
            serde_json::from_value::<ReframeAnalysis>(invalid).is_err(),
            "{key}"
        );
    }
    for aspect in [ReframeAspect::Custom(0.), ReframeAspect::Custom(f64::NAN)] {
        assert!(run
            .crop_at(
                t(0),
                picture(PictureOrientation::Identity, 1),
                1.,
                ReframeLayout { aspect, ..Default::default() }
            )
            .is_err());
    }
}
#[test]
fn reframe_smoothing_uses_true_intervals_preserving_steady_pans_and_filtering_jitter() {
    let times = [0, 1, 7, 9, 15, 16, 18];
    let path = |jitter: f32| {
        let rows = times.map(|n| ReframeSample {
            time: t(n),
            cut_before: false,
            center: [
                0.3 + n as f32 * 0.017 + if n == 9 { jitter } else { 0. },
                0.5,
            ],
            extent: [0.1, 0.3],
            confidence: 1.,
        });
        ReframeAnalysis::try_from(Wire {
            request: Default::default(),
            raster: [64, 32],
            space: WorkingColorSpace::LinearRec709,
            samples: rows.into(),
        })
        .unwrap()
    };
    let picture = picture(PictureOrientation::Identity, 1);
    let at = |run: &ReframeAnalysis, n, smoothing| {
        run.crop_at(
            t(n),
            picture,
            1.,
            ReframeLayout {
                aspect: ReframeAspect::Portrait9x16,
                smoothing,
                ..Default::default()
            },
        )
        .unwrap()
        .center[0]
    };
    let regular = path(0.);
    for n in 0..=18 {
        assert!((at(&regular, n, 100.) - (0.3 + n as f64 * 0.017)).abs() < 1e-6);
    }
    let noisy = path(0.2);
    assert!(at(&noisy, 9, 0.) - at(&noisy, 9, 100.) > 0.1);
}

#[test]
fn reframe_reference_loads_once_and_matching_rejects_color_space_drift() {
    let mut visits = Vec::new();
    let mut progress = Vec::new();
    let order = [t(0), t(1), t(2), t(3), t(4)];
    let request = ReframeRequest { reference: 2, ..Default::default() };
    ReframeAnalysis::analyze(
        request,
        &order,
        |i| {
            visits.push(i);
            Ok::<_, TrackingError>(image(64, 32, |_, _| [0.5; 4]))
        },
        || false,
        |done, total| progress.push((done, total)),
    )
    .unwrap();
    assert_eq!(visits, [2, 1, 0, 3, 4]);
    assert_eq!(progress, [(1, 5), (2, 5), (3, 5), (4, 5), (5, 5)]);
    let error = ReframeAnalysis::analyze(
        request,
        &order,
        |i| {
            Ok::<_, TrackingError>(
                image(64, 32, |_, _| [0.5; 4]).with_working_space(if i == 2 {
                    WorkingColorSpace::LinearRec709
                } else {
                    WorkingColorSpace::AcesCg
                }),
            )
        },
        || false,
        |_, _| {},
    )
    .unwrap_err();
    assert!(matches!(error, TrackingError::InvalidSettings(_)));
}

#[test]
fn reframe_separates_independent_action_from_global_camera_motion() {
    let request = ReframeRequest {
        preference: ReframePreference::Action,
        ..Default::default()
    };
    let run = analyze(4, request, |i| {
        image(160, 80, |x, y| {
            let u = x - 4 * i as i32;
            let hash = (u as u32).wrapping_mul(0xdead_beef) ^ (y as u32).wrapping_mul(0x9e37_79b9);
            let base = ((hash ^ (hash >> 15)) & 255) as f32 * 0.0004;
            if (u - 30).abs() < 18 && (y - 40).abs() < 22 {
                [base + 1., 0.1, 0., 1.]
            } else if (u - 95 - 8 * i as i32).abs() < 7 && (y - 40).abs() < 12 {
                [0., 0.65 + base, 0., 1.]
            } else {
                [base, base, base, 1.]
            }
        })
    });
    for (i, sample) in run.samples().iter().enumerate() {
        assert!(!sample.cut_before);
        let expected = 95.5 + i as f32 * 12.;
        assert!(
            (sample.center[0] * 160. - expected).abs() < 3.,
            "{sample:?}"
        );
    }
}

#[test]
fn reframe_rejects_drift_and_cancels_during_reduction() {
    let load = |i: usize| Ok::<_, TrackingError>(image(160 + i as u32, 80, |_, _| [1.; 4]));
    assert_eq!(
        ReframeAnalysis::analyze(Default::default(), &[t(0), t(1)], load, || false, |_, _| {}),
        Err(TrackingError::FrameExtentMismatch)
    );
    let mut n = 0;
    let mut progress = 0;
    assert_eq!(
        ReframeAnalysis::analyze(
            Default::default(),
            &[t(0), t(1)],
            load,
            || {
                n += 1;
                n == 27
            },
            |_, _| progress += 1
        ),
        Err(TrackingError::Canceled)
    );
    assert_eq!(progress, 0);
}
