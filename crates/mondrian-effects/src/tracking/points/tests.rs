use super::*;

fn frame(size: [u32; 2], pixel: impl Fn(i32, i32) -> [f32; 4]) -> PointTrackingFrame {
    let [w, h] = size;
    let data: Vec<_> = (0..w * h).map(|i| pixel((i % w) as i32, (i / w) as i32)).collect();
    PointTrackingFrame::from_rgba_f32(w, h, data.as_flattened()).unwrap()
}

fn texture(x: i32, y: i32) -> f32 {
    let mut n = (x as u32).wrapping_mul(0x85eb_ca6b) ^ (y as u32).wrapping_mul(0xc2b2_ae35);
    n = (n ^ (n >> 16)).wrapping_mul(0x7feb_352d);
    ((n ^ (n >> 15)) & 65535) as f32 / 65535.
}

fn point(x: i32, y: i32, size: [u32; 2]) -> [f32; 2] {
    [
        (x as f32 + 0.5) / size[0] as f32,
        (y as f32 + 0.5) / size[1] as f32,
    ]
}
fn observe(
    a: &PointTrackingFrame,
    b: &PointTrackingFrame,
    mode: PointMatchMode,
    radius: u16,
) -> PointMatch {
    track_points(
        a,
        b,
        &[[0.5; 2]],
        PointTrackingSettings { mode, search_radius: radius },
        || false,
    )
    .unwrap()[0]
}

#[test]
fn point_tracking_searches_both_signed_extremes_without_displacing_the_seed_phase() {
    let size = [451, 36];
    let make = |dx, dy| {
        frame(size, |x, y| {
            let v = texture(x - dx, y - dy);
            [v * 2. - 1., v * 4., -v, 1.]
        })
    };
    let first = make(0, 0);
    for radius in [4, 40, 200] {
        for sign in [-1, 1] {
            let dx = sign * radius;
            let dy = sign * 3;
            let seed = [0.5003, 0.477];
            let settings =
                PointTrackingSettings { search_radius: radius as u16, ..Default::default() };
            let found = track_points(&first, &make(dx, dy), &[seed], settings, || false).unwrap();
            let PointMatch::Tracked { position, confidence, round_trip_error_px } = found[0] else {
                panic!("{dx} {found:?}")
            };
            assert!(confidence > 0.99);
            assert_eq!(round_trip_error_px, 0.);
            assert!(((position[0] - seed[0]) * 451. - dx as f32).abs() < 0.0001);
            assert!(((position[1] - seed[1]) * 36. - dy as f32).abs() < 0.0001);
        }
    }
}

#[test]
fn point_tracking_matching_channels_respect_working_luminance_and_chroma() {
    for space in [
        WorkingColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg,
    ] {
        let [r, g, _] = space.luminance_coefficients();
        let hdr = frame([80, 60], |x, y| {
            let v = texture(x, y) * 1e5;
            [v, v, v, 1.]
        })
        .with_working_space(space);
        assert_eq!(
            observe(&hdr, &hdr, PointMatchMode::Chroma, 4),
            PointMatch::Lost(PointLoss::InsufficientTexture)
        );
        let make = |dx, gray| {
            frame([80, 60], |x, y| {
                let t = texture(x - dx, y) - 0.5;
                if gray {
                    [t, t, t, 1.]
                } else {
                    [0.5 + t, 0.5 - r * t / g, 0.5, 1.]
                }
            })
            .with_working_space(space)
        };
        for (gray, visible, blind) in [
            (true, PointMatchMode::Luminance, PointMatchMode::Chroma),
            (false, PointMatchMode::Chroma, PointMatchMode::Luminance),
        ] {
            let a = make(0, gray);
            let b = make(-3, gray);
            for mode in [visible, PointMatchMode::FullPixel] {
                let PointMatch::Tracked { position, .. } = observe(&a, &b, mode, 4) else {
                    panic!("{space:?} {mode:?}")
                };
                assert!((position[0] - (0.5 - 3. / 80.)).abs() < 1e-6);
            }
            assert_eq!(
                observe(&a, &b, blind, 4),
                PointMatch::Lost(PointLoss::InsufficientTexture)
            );
        }
    }
}

#[test]
fn point_tracking_refuses_unrelated_content_and_invalid_coordinates() {
    let a = frame([64, 64], |x, y| [texture(x, y), 0., 1., 1.]);
    let b = frame([64, 64], |x, y| [texture(x + 128, y + 512), 0., 1., 1.]);
    assert_eq!(
        observe(&a, &b, PointMatchMode::FullPixel, 4),
        PointMatch::Lost(PointLoss::LowConfidence)
    );
    let settings = PointTrackingSettings::default();
    assert_eq!(
        track_points(&a, &b, &[[f32::NAN, 0.5]], settings, || false),
        Err(TrackingError::InvalidRegion)
    );
    assert_eq!(
        track_points(&a, &b, &[[f32::MAX, 0.5]], settings, || false).unwrap(),
        [PointMatch::Lost(PointLoss::OutOfBounds)]
    );
}

#[test]
fn point_tracking_refines_fractional_motion_under_an_exposure_change() {
    let size = [128, 96];
    let image = |dx: f32, dy: f32, gain: f32| {
        frame(size, |x, y| {
            let a = x as f32 - dx;
            let b = y as f32 - dy;
            let t =
                (a * 0.71 + b * 0.19).sin() + (a * 0.23 - b * 0.95).cos() + ((a * b) * 0.019).sin();
            // Keep every local frequency below Nyquist around both windows.
            [
                t * gain + 0.3,
                gain * (a * 0.0001 * b * b).cos(),
                (b * 0.82).sin() * gain,
                1.,
            ]
        })
    };
    let a = image(0., 0., 1.);
    for (dx, dy) in [(2.31, -1.24), (-3.43, 1.45)] {
        let b = image(dx, dy, 1.2);
        let PointMatch::Tracked { position, round_trip_error_px, .. } =
            observe(&a, &b, PointMatchMode::FullPixel, 6)
        else {
            panic!("lost subpixel point")
        };
        let delta = (Vec2::from_array(position) - Vec2::splat(0.5)) * Vec2::new(128., 96.);
        assert!(
            delta.distance(Vec2::new(dx, dy)) < 0.20,
            "{delta:?} vs {dx},{dy}"
        );
        assert!(round_trip_error_px < 0.5);
    }
}

#[test]
fn point_tracking_reports_ambiguous_repeat_occlusion_and_frame_boundary_per_slot() {
    let size = [96, 64];
    let repeated = frame(size, |x, y| [texture(x % 8, y % 8), 0., 0., 1.]);
    assert_eq!(
        observe(&repeated, &repeated, PointMatchMode::FullPixel, 16),
        PointMatch::Lost(PointLoss::Ambiguous)
    );
    let first = frame(size, |x, y| [texture(x, y), 1., 0., 1.]);
    let second = frame(size, |x, y| {
        [texture(x - 2, y), 1., 0., if x < 38 { 0. } else { 0.00001 }]
    });
    let seeds = [
        point(1, 32, size),
        point(18, 32, size),
        point(68, 32, size),
        [1., 1.],
    ];
    let result = track_points(
        &first,
        &second,
        &seeds,
        PointTrackingSettings { search_radius: 8, ..Default::default() },
        || false,
    )
    .unwrap();
    assert_eq!(result[0], PointMatch::Lost(PointLoss::OutOfBounds));
    assert_eq!(result[1], PointMatch::Lost(PointLoss::Occluded));
    assert!(
        matches!(result[2],PointMatch::Tracked{position,..}if (position[0]-70.5/96.).abs()<1e-6)
    );
    assert_eq!(result[3], PointMatch::Lost(PointLoss::OutOfBounds));
}

#[test]
fn point_tracking_reverse_search_rejects_a_better_match_at_a_different_origin() {
    let source = |amplitude| {
        frame([100, 80], |x, y| {
            let (x, noise) = if x >= 61 {
                (x - 20, 0.)
            } else {
                (x, texture(x + 9, y) * amplitude)
            };
            [texture(x, y) + noise, 0., 0., 1.]
        })
    };
    let target = frame([100, 80], |x, y| [texture(x, y), 0., 0., 1.]);
    assert_eq!(
        observe(&source(0.15), &target, PointMatchMode::FullPixel, 24),
        PointMatch::Lost(PointLoss::Ambiguous)
    );
    assert_eq!(
        observe(&source(0.40), &target, PointMatchMode::FullPixel, 24),
        PointMatch::Lost(PointLoss::Inconsistent)
    );
}

#[test]
fn automatic_point_keeps_search_support_on_translated_texture() {
    let size = [160, 96];
    let make = |shift: i32| {
        frame(size, |x, y| {
            let h = ((x - shift) as u32).wrapping_mul(0x9e37_79b9)
                ^ (y as u32).wrapping_mul(0x85eb_ca6b);
            let h = (h ^ (h >> 16)).wrapping_mul(0x7feb_352d);
            let v = (f32::from(h as u8) / 255.).powi(2);
            [v, v, v, 1.]
        })
    };
    let reference = make(6);
    let settings = PointTrackingSettings { search_radius: 10, ..Default::default() };
    let seed = select_for_motion(&reference, 1, settings, || false).unwrap();
    for shift in [0, 9] {
        let result = track_points(&reference, &make(shift), &seed, settings, || false).unwrap();
        let PointMatch::Tracked { position, .. } = result[0] else {
            panic!("lost {seed:?} at {shift}: {result:?}")
        };
        assert!(((position[0] - seed[0][0]) * 160. - (shift - 6) as f32).abs() < 0.25);
    }
    let edge = frame(size, |x, y| {
        let v = if x < 9 { texture(x, y) } else { 0. };
        [v, v, v, 1.]
    });
    let fallback = select_for_motion(&edge, 1, settings, || false).unwrap();
    assert!(fallback[0][0] * 160. < 12.);
}

#[test]
fn point_tracking_selector_initializes_ten_independent_repeatable_positions() {
    let a = frame([160, 100], |x, y| [texture(x, y), texture(y, x), -1., 1.]);
    let seeds = select_tracking_points(&a, 10, PointMatchMode::FullPixel, || false).unwrap();
    assert_eq!(seeds.len(), 10);
    assert_eq!(
        seeds,
        select_tracking_points(&a, 10, PointMatchMode::FullPixel, || false).unwrap()
    );
    let matches = track_points(&a, &a, &seeds, PointTrackingSettings::default(), || false).unwrap();
    for (i, hit) in matches.into_iter().enumerate() {
        assert!(!seeds[..i].contains(&seeds[i]));
        assert!(matches!(hit,PointMatch::Tracked{position,..}if position==seeds[i]));
    }
    let flat = frame([64, 64], |_, _| [1., 0., -3., 1.]);
    assert_eq!(
        select_tracking_points(&flat, 1, PointMatchMode::FullPixel, || false),
        Err(TrackingError::InsufficientTexture)
    );
}

#[test]
fn point_tracking_consumes_associated_working_data_in_place_and_checks_the_contract() {
    let make = || WorkingRgbaF32Frame {
        sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
        alpha: ColorFrameAlpha::PremultipliedCoverage,
        width: 128,
        height: 80,
        data: vec![[0.25, -0.5, 1., 0.25]; 128 * 80],
        color_space: WorkingColorSpace::AcesCg,
    };
    let mut image = make();
    image.data[0] = [0.; 4];
    let allocation = image.data.as_ptr();
    let frame = PointTrackingFrame::from_working_frame(image, || false).unwrap();
    assert_eq!(frame.pixels().as_ptr(), allocation);
    assert_eq!([frame.width(), frame.height()], [128, 80]);
    assert_eq!(frame.working_space(), WorkingColorSpace::AcesCg);
    assert_eq!(frame.pixels()[0], [0.; 4]);
    assert!(frame.pixels()[1..].iter().all(|p| *p == [1., -2., 4., 0.25]));
    let mut image = make();
    image.width += 1;
    assert_eq!(
        PointTrackingFrame::from_working_frame(image, || false),
        Err(TrackingError::InvalidFrameExtent)
    );
    let mut image = make();
    image.data[0][3] = 0.;
    assert!(matches!(
        PointTrackingFrame::from_working_frame(image, || false),
        Err(TrackingError::InvalidFrameAlpha(_))
    ));
    let mut image = make();
    image.alpha = ColorFrameAlpha::StraightCoverage;
    image.data[8193][2] = f32::NAN;
    assert_eq!(
        PointTrackingFrame::from_working_frame(image, || false),
        Err(TrackingError::NonFiniteFrame)
    );
    let mut polls = 0;
    assert_eq!(
        PointTrackingFrame::from_working_frame(make(), || {
            polls += 1;
            polls == 3
        }),
        Err(TrackingError::Canceled)
    );
}

#[test]
fn point_tracking_formats_validation_and_cancellation_reject_the_entire_batch() {
    assert_eq!(
        PointTrackingFrame::from_rgba8(16, 16, &[0; 15]),
        Err(TrackingError::InvalidFrameExtent)
    );
    let mut pixels = vec![0.; 64 * 64 * 4];
    pixels[0] = f32::INFINITY;
    assert_eq!(
        PointTrackingFrame::from_rgba_f32(64, 64, &pixels),
        Err(TrackingError::NonFiniteFrame)
    );
    assert_eq!(
        PointTrackingFrame::from_rgba_f32_controlled(64, 64, &pixels, || true),
        Err(TrackingError::Canceled)
    );
    let image = frame([128, 96], |x, y| [texture(x, y), 0., 0., 1.]);
    let other = image.clone().with_working_space(WorkingColorSpace::LinearRec2020);
    let settings = PointTrackingSettings::default();
    assert!(track_points(&image, &other, &[[0.5; 2]], settings, || false).is_err());
    for radius in [3, 201] {
        assert!(PointTrackingSettings { search_radius: radius, ..settings }.validate().is_err())
    }
    for n in [0, 11] {
        assert!(track_points(&image, &image, &vec![[0.5; 2]; n], settings, || false).is_err())
    }
    let mut polls = 0;
    let result = track_points(&image, &image, &[[0.5, 0.5]; 2], settings, || {
        polls += 1;
        polls == 135
    });
    assert_eq!(result, Err(TrackingError::Canceled));
    assert_eq!(polls, 135);
    assert_eq!(
        select_tracking_points(&image, 1, settings.mode, || true),
        Err(TrackingError::Canceled)
    );
    assert_eq!(
        serde_json::from_str::<PointTrackingSettings>(&serde_json::to_string(&settings).unwrap())
            .unwrap(),
        settings
    );
}
