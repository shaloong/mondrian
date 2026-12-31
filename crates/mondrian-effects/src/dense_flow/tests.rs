use super::*;
use Direction::{Backward, Forward};
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
const SIZE: [u32; 2] = [161, 99];

fn texture(x: i32, y: i32, seed: u32) -> Pixel {
    let mut z = (x as u32).wrapping_mul(0x9e3779b9) ^ (y as u32).wrapping_mul(0x85ebca6b) ^ seed;
    z = (z ^ (z >> 16)).wrapping_mul(0x7feb352d);
    z = (z ^ (z >> 15)).wrapping_mul(0x846ca68b);
    z ^= z >> 16;
    let v = (z & 255) as f32 / 255.;
    [v, v, v, 1.]
}
fn build(size: [u32; 2], f: impl Fn(i32, i32) -> Pixel) -> Vec<Pixel> {
    let [w, h] = size.map(|n| n as i32);
    (0..w * h).map(|n| f(n % w, n / w)).collect()
}
fn translated(dx: i32, dy: i32) -> Vec<Pixel> {
    build(SIZE, |x, y| texture(x - dx, y - dy, 23))
}
fn solve<'a>(a: &'a [Pixel], b: &'a [Pixel]) -> FlowPair<'a> {
    let plan = FlowPlan::new(SIZE, 20).unwrap();
    plan.estimate(a, b, LUMA, plan.peak_bytes(), || false).unwrap()
}

#[test]
fn integer_translations_round_trip_and_reconstruct() {
    let a = translated(0, 0);
    for (dx, dy) in [(0, 0), (3, -2), (-11, 7), (22, -8)] {
        let b = translated(dx, dy);
        let pair = solve(&a, &b);
        assert!(!pair.is_cut());
        for direction in [Forward, Backward] {
            let s = if direction == Forward { 1 } else { -1 };
            let src = if direction == Forward { &a } else { &b };
            let mut exact = 0;
            let mut n = 0;
            let mut wrong = 0;
            for y in 18..81 {
                for x in 32..129 {
                    n += 1;
                    if let Ok((m, pixel)) = pair.warp(direction, [x, y]) {
                        if m.displacement == [(dx * s) as f32, (dy * s) as f32]
                            && src[(y * SIZE[0] + x) as usize] == pixel
                        {
                            exact += 1;
                        } else {
                            wrong += 1;
                        }
                    }
                }
            }

            assert!(exact * 100 > n * 96 && wrong * 100 < n);
        }
    }
}

fn smooth(x: f32, y: f32) -> Pixel {
    let v = 0.5
        + 0.15 * (x * 0.67 + y * 0.15).sin()
        + 0.15 * (x * 0.19 - y * 0.47).sin()
        + 0.1 * (x * 0.32 + y * 0.29).cos()
        + 0.08 * (x * 0.89 - y * 0.76).cos();
    [v, v, v, 1.]
}
#[test]
fn fractional_motion_recovers_phase_and_reduces_error() {
    let a = build(SIZE, |x, y| smooth(x as f32, y as f32));
    let b = build(SIZE, |x, y| smooth(x as f32 - 2.375, y as f32 + 1.5));
    let pair = solve(&a, &b);
    let mut valid = 0;
    let mut error = 0.;
    let mut before = 0.;
    let mut after = 0.;
    for y in 15..85 {
        for x in 15..145 {
            let i = (y * SIZE[0] + x) as usize;
            if let Ok((m, pixel)) = pair.warp(Forward, [x, y]) {
                let [dx, dy] = m.displacement;
                error += (dx - 2.375).hypot(dy + 1.5);
                valid += 1;
                before += (a[i][0] - b[i][0]).abs();
                after += (a[i][0] - pixel[0]).abs();
            }
        }
    }

    assert!(valid > 7000);
    assert!(error / (valid as f32) < 0.2);
    assert!(after < 0.17 * before);
}

#[test]
fn crossing_foreground_does_not_borrow_newly_exposed_background() {
    let layer = |d: i32| {
        build(SIZE, |x, y| {
            if (45..103).contains(&(x - d)) && (16..82).contains(&y) {
                let [v, ..] = texture(x - d, y, 90);
                [1. + v, 0.1, v, 1.]
            } else {
                texture(x, y, 3)
            }
        })
    };
    let a = layer(0);
    let b = layer(12);
    let pair = solve(&a, &b);
    let mut foreground = 0;
    let mut background = 0;
    let mut occluded = 0;
    for y in 24..74 {
        for x in 0..8 {
            let ok = |x, dx| pair.motion(Forward, [x, y]).is_ok_and(|m| m.displacement == [dx, 0.]);
            foreground += usize::from(ok(73 + x, 12.));
            background += usize::from(ok(20 + x, 0.));
            occluded += usize::from(pair.motion(Forward, [105 + x, y]).is_err());
            occluded += usize::from(pair.motion(Backward, [47 + x, y]).is_err());
        }
    }

    assert!(foreground >= 390 && background >= 390);
    assert!(occluded >= 740);
}

#[test]
fn no_matches_across_cuts_or_flat_areas() {
    let a = translated(0, 0);
    let b = build(SIZE, |x, y| texture(x, y, 12));
    let pair = solve(&a, &b);
    assert!(pair.is_cut());
    assert_eq!(pair.motion(Forward, [79, 48]), Err(Unavailable::Cut));
    let flat = vec![[0.3; 4]; a.len()];
    assert!(solve(&flat, &a).is_cut());
    let still = solve(&flat, &flat);
    assert!(!still.is_cut());
    assert_eq!(still.motion(Forward, [80, 49]), Err(Unavailable::Ambiguous));
    let hidden = build(SIZE, |x, y| {
        let [r, g, b, _] = texture(x, y, 4);
        [r, g, b, 0.]
    });
    let empty = solve(&hidden, &hidden);
    assert_eq!(
        empty.motion(Backward, [20, 20]),
        Err(Unavailable::Ambiguous)
    );
}

#[test]
fn coverage_is_filtered_once_on_the_real_grid() {
    let p = FlowPlan::new([2, 1], 100).unwrap();
    let a = [[2., -4., 8., 0.25], [16., 10., -16., 0.75]];
    let b = [[999., -1., 2., 0.], [-3., 0., 4., 0.5]];
    let pair = p.estimate(&a, &b, LUMA, p.peak_bytes(), || false).unwrap();
    assert_eq!(pair.sample(Forward, [0.5, 0.]), Ok([-3., 0., 4., 0.25]));
    assert_eq!(pair.sample(Backward, [0.5, 0.]), Ok([12.5, 6.5, -10., 0.5]));
    assert_eq!(pair.sample(Forward, [1., 0.]), Ok(b[1]));
    for x in [-0.01, f32::NAN, 1.01] {
        assert_eq!(pair.sample(Forward, [x, 0.]), Err(Unavailable::Outside));
    }
}

#[test]
fn budgets_and_invalid_inputs_fail_closed() {
    assert!(FlowPlan::new([0, 1], 20).is_err());
    assert!(FlowPlan::new([1, 1], 4).is_err());
    assert!(FlowPlan::new([1, u32::MAX], 100).is_err());
    assert_eq!(size_of::<Guide>(), 4);
    assert_eq!(size_of::<Node>(), 8);
    let one = FlowPlan::new([1, 1], 20).unwrap();
    let a = [[1.; 4]];
    let b = [[f32::NAN; 4]];
    assert_eq!(one.peak_bytes(), 2 * 7 * 7 * 4 + 2 * 8);
    assert_eq!(one.retained_bytes(), 16);
    let budget = one.peak_bytes();
    assert_eq!(
        one.estimate(&a, &a, LUMA, budget - 1, || false).unwrap_err(),
        FlowError::Budget { required: budget, available: budget - 1 }
    );
    assert_eq!(
        one.estimate(&a, &a, [1.; 3], budget, || false).unwrap_err(),
        FlowError::InvalidCoefficients
    );
    assert_eq!(
        one.estimate(&a, &b, LUMA, budget, || false).unwrap_err(),
        FlowError::InvalidFrame
    );
    assert_eq!(
        one.estimate(&a, &[], LUMA, budget, || false).unwrap_err(),
        FlowError::InvalidFrame
    );
    let single = one.estimate(&a, &a, LUMA, budget, || false).unwrap();
    assert!(single.motion(Forward, [0, 0]).is_err());
    let normal = FlowPlan::new([4096, 2160], 20).unwrap();
    let detailed = FlowPlan::new([4096, 2160], 100).unwrap();
    assert_eq!(
        (
            normal.peak_bytes(),
            normal.retained_bytes(),
            normal.work_units()
        ),
        (100_073_184, 2_906_560, 370_088_128)
    );
    assert_eq!(
        (
            detailed.peak_bytes(),
            detailed.retained_bytes(),
            detailed.work_units()
        ),
        (139_254_160, 35_439_504, 2_962_410_228)
    );
    assert!(
        normal.peak_bytes() < detailed.peak_bytes() && detailed.peak_bytes() < 144 * 1024 * 1024
    );
    assert!(normal.work_units() < detailed.work_units());
}

#[test]
fn canceled_pyramids_and_search_are_never_published() {
    let p = FlowPlan::new(SIZE, 20).unwrap();
    let a = translated(0, 0);
    let b = translated(-1, 0);
    let mut count = 0;
    let first = p
        .estimate(&a, &b, LUMA, p.peak_bytes(), || {
            count += 1;
            false
        })
        .unwrap();
    for n in [1, 20, count / 2, count - 4, count] {
        let mut calls = 0;
        let result = p.estimate(&a, &b, LUMA, p.peak_bytes(), || {
            calls += 1;
            calls == n
        });
        assert_eq!(result.unwrap_err(), FlowError::Canceled);
    }
    let second = solve(&b, &a);
    assert_eq!(
        first.motion(Forward, [84, 30]),
        second.motion(Backward, [84, 30])
    );
}
#[test]
fn affine_rotation_and_zoom_follow_the_projected_location() {
    let a = build(SIZE, |x, y| smooth(x as f32, y as f32));
    let angle = 0.04f32;
    let (sin, cos) = angle.sin_cos();
    let scale = 1.04;
    let b = build(SIZE, |x, y| {
        let u = x as f32 - 80. - 1.;
        let v = y as f32 - 49. + 1.;
        smooth(
            80. + (cos * u + sin * v) / scale,
            49. + (cos * v - sin * u) / scale,
        )
    });
    let plan = FlowPlan::new(SIZE, 90).unwrap();
    let pair = plan.estimate(&a, &b, LUMA, plan.peak_bytes(), || false).unwrap();
    let mut n = 0;
    let mut err = 0.;
    let mut good = 0;
    for y in 10..89 {
        for x in 10..151 {
            if let Ok(m) = pair.motion(Forward, [x, y]) {
                let [dx, dy] = m.displacement;
                let u = x as f32 - 80.;
                let v = y as f32 - 49.;
                let e = (dx - 1. + u - scale * (cos * u - sin * v))
                    .hypot(dy + 1. + v - scale * (sin * u + cos * v));
                n += 1;
                err += e;
                good += usize::from(e < 0.5);
            }
        }
    }

    assert!(n > 7500 && good * 10 > n * 9);
    assert!(err / (n as f32) < 0.3);
}

#[test]
fn static_periodic_content_is_not_a_scene_cut() {
    let checker = build(SIZE, |x, y| {
        let v = ((x / 2 + y / 2) & 1) as f32;
        [v, v, v, 1.]
    });
    let pair = solve(&checker, &checker);
    assert!(!pair.is_cut());
    for y in 20..60 {
        for x in 40..100 {
            if let Ok(m) = pair.motion(Forward, [x, y]) {
                assert_eq!(m.displacement, [0., 0.]);
            }
        }
    }
}

#[test]
fn chromatic_motion_is_not_discarded_with_constant_luminance() {
    let layer = |dx| {
        build(SIZE, |x, y| {
            let t = texture(x - dx, y, 80)[0];
            [t, 0.5 - t * LUMA[0] / LUMA[1], 0.25, 1.]
        })
    };
    let a = layer(0);
    let b = layer(5);
    let pair = solve(&a, &b);
    let mut moved = 0;
    for y in 20..60 {
        for x in 40..100 {
            moved +=
                usize::from(pair.motion(Forward, [x, y]).is_ok_and(|m| m.displacement == [5., 0.]));
        }
    }
    assert!(moved > 2200);
}

#[test]
fn same_hue_scanline_edge_does_not_imply_an_along_edge_velocity() {
    let bars = build(SIZE, |x, _| {
        let v = (x & 3) as f32 / 3.;
        [v, v, v, 1.]
    });
    let pair = solve(&bars, &bars);
    assert!(!pair.is_cut());
    assert_eq!(pair.motion(Forward, [80, 40]), Err(Unavailable::Ambiguous));
}
#[test]
fn broad_repeating_pan_has_consistent_global_hypothesis() {
    let size = [640, 360];
    let image = |d| {
        build(size, |x, y| {
            let x = (x - d) as f32;
            let y = y as f32;
            let v = 0.5
                + 0.2 * (x * 0.33 + y * 0.14).cos()
                + 0.12 * (x * 0.26 - y * 0.33).sin()
                + 0.07 * ((x * 0.06) * (y * 0.07)).sin();
            [v, v, v, 1.]
        })
    };
    let a = image(0);
    let b = image(11);
    let plan = FlowPlan::new(size, 20).unwrap();
    let pair = plan.estimate(&a, &b, LUMA, plan.peak_bytes(), || false).unwrap();
    let mut count = 0;
    let mut exact = 0;
    for y in (10..350).step_by(4) {
        for x in (10..610).step_by(4) {
            count += 1;
            exact += usize::from(
                pair.motion(Forward, [x, y]).is_ok_and(|m| m.displacement == [11., 0.]),
            );
        }
    }
    assert!(exact * 100 > count * 99);
}

#[test]
fn translation_refinement_retains_pan_and_skips_intermediate_grids() {
    let p = FlowPlan::with_algorithm(SIZE, 75, FlowAlgorithm::TranslationLucasKanade).unwrap();
    let local = FlowPlan::new(SIZE, 75).unwrap();
    assert!(p.peak_bytes() < local.peak_bytes());
    assert!(p.work_units() < local.work_units());
    assert_eq!(p.retained_bytes(), local.retained_bytes());
    assert_eq!(p.levels().filter(|l| l.search.produces_grid()).count(), 1);
    let a = translated(0, 0);
    let b = translated(7, -4);
    assert!(matches!(
        p.estimate(&a, &b, LUMA, p.peak_bytes() - 1, || false),
        Err(FlowError::Budget { .. })
    ));
    let pair = p.estimate(&a, &b, LUMA, p.peak_bytes(), || false).unwrap();
    for (dir, d) in [(Forward, [7., -4.]), (Backward, [-7., 4.])] {
        assert_eq!(pair.motion(dir, [80, 50]).unwrap().displacement, d);
    }
}

#[test]
fn timewarp_midpoint_reconstructs_a_pan_and_cuts_to_the_nearest_frame() {
    use crate::motion_window::{InterpolationGrade, MotionFilter};
    use mondrian_core::TimelineTime;
    let a = translated(0, 0);
    let b = translated(4, -2);
    let expected = translated(2, -1);
    let blank = vec![[0.; 4]; a.len()];
    for algorithm in [
        FlowAlgorithm::PyramidalBlock,
        FlowAlgorithm::TranslationLucasKanade,
    ] {
        let g = InterpolationGrade::new(
            [TimelineTime::ZERO, TimelineTime::ONE],
            0.5,
            algorithm,
            75,
            mondrian_core::WorkingColorSpace::LinearRec709,
            LUMA,
        );
        let op = MotionFilter::Interpolate(&g);
        let budget = op.scratch_bytes(SIZE).unwrap();
        let pixels = op.frame(SIZE, &[&a, &b], budget, || Ok::<_, ()>(())).unwrap();
        let mut exact = 0;
        for y in 20..80 {
            for x in 30..130 {
                let i = y * SIZE[0] as usize + x;
                if (pixels[i][0] - expected[i][0]).abs() < 1e-5 {
                    exact += 1;
                }
            }
        }
        assert!(exact > 5700, "{algorithm:?}: {exact} of 6000");
        assert_eq!(
            op.frame(SIZE, &[&a, &blank], budget, || Ok::<_, ()>(())).unwrap(),
            blank
        );
        assert!(op.frame(SIZE, &[&a, &b], budget - 1, || Ok::<_, ()>(())).is_err());
    }
}

#[test]
fn wider_support_follows_translated_detail_across_a_guide_exposure_shift() {
    // Invert the guide shoulder to synthesize an exactly additive offset in
    // that space. Analysis may remove the bias, final color must retain it.
    let image = |shift: i32, lift: f32| {
        build(SIZE, |x, y| {
            let level = 24.0 + (texture(x - shift, y, 42)[0] * 70.0).round() + lift;
            let gray = 0.5 * level / (191.0 - level);
            [gray, gray, gray, 1.0]
        })
    };
    let a = image(0, 0.);
    let b = image(3, 14.);
    let base = FlowPlan::new(SIZE, 35).unwrap();
    let plan = base.with_match_support(MatchSupport::new(17, true).unwrap());
    assert_eq!(plan.peak_bytes(), base.peak_bytes());
    assert!(plan.work_units() > base.work_units());
    assert_eq!(plan.levels().next().unwrap().support.radii(), [4, 8]);
    assert_eq!(base.levels().next().unwrap().support.radii(), [1, 2]);
    assert!(MatchSupport::new(3, false).is_none());
    assert!(MatchSupport::new(1001, false).is_none());
    let pair = plan.estimate(&a, &b, LUMA, plan.peak_bytes(), || false).unwrap();
    assert!(!pair.is_cut());
    let mut exact = 0;
    for y in 25..75 {
        for x in 32..132 {
            if let Ok((motion, pixel)) = pair.warp(Forward, [x, y])
                && motion.displacement == [3., 0.]
            {
                assert_eq!(pixel, b[(y * SIZE[0] + x + 3) as usize]);
                exact += 1;
            }
        }
    }
    assert_eq!(
        exact, 5000,
        "every visible interior correspondence is exact"
    );
}

#[test]
fn retime_display_encodes_both_directions_and_zeroes_cut_confidence() {
    use crate::motion_window::{FlowView, InterpolationGrade, MotionFilter, WarpPolicy};
    use mondrian_core::TimelineTime;
    let a = translated(0, 0);
    let b = translated(4, -2);
    let black = vec![[0., 0., 0., 1.]; a.len()];
    for (view, dx, dy) in [
        (FlowView::Forward, 4., -2.),
        (FlowView::Backward, -4., 2.),
        (FlowView::Confidence, 0., 0.),
    ] {
        let g = InterpolationGrade::new(
            [TimelineTime::ZERO, TimelineTime::ONE],
            0.5,
            FlowAlgorithm::PyramidalBlock,
            75,
            mondrian_core::WorkingColorSpace::LinearRec709,
            LUMA,
        )
        .with_warp(WarpPolicy { view, ..Default::default() });
        let op = MotionFilter::Interpolate(&g);
        let render = |endpoint: &[Pixel]| {
            op.frame(
                SIZE,
                &[&a, endpoint],
                op.scratch_bytes(SIZE).unwrap(),
                || Ok::<_, ()>(()),
            )
            .unwrap()
        };
        let result = render(&b);
        let mut exact = 0;
        for y in 25..75 {
            for x in 32..132 {
                let [r, g, b, alpha] = result[y * SIZE[0] as usize + x];
                assert_eq!(alpha, 1.);
                assert!((0.0..=1.).contains(&b));
                let expected = if view == FlowView::Confidence {
                    [b, b]
                } else {
                    [0.5 + dx / 64., 0.5 + dy / 64.]
                };
                exact += usize::from(b > 0. && [r, g] == expected);
            }
        }
        assert!(exact > 4500, "{view:?} {exact}");
        let empty = if view == FlowView::Confidence {
            [0., 0., 0., 1.]
        } else {
            [0.5, 0.5, 0., 1.]
        };
        assert!(render(&black).iter().all(|&pixel| pixel == empty));
    }
}
