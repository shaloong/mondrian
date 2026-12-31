use super::*;
use crate::{
    AuxiliaryPolicy, AuxiliaryResolution, EffectColorDomain, EffectFloatFrameView,
    EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling};

#[test]
fn stencil_preserves_low_coverage_at_full_and_partial_strength() {
    let base = [2., -0.25, 0., 0.5];
    for mode in [
        CalculationsMode::StencilAlpha,
        CalculationsMode::StencilLuma,
    ] {
        for coverage in [0., 1e-12, 1e-8, 1e-6, 0.25, 1.] {
            for strength in [1., 0.75, 0.5, f32::from_bits(1f32.to_bits() - 1)] {
                let grade = CalculationsGrade::new(CalculationsParameters {
                    second_opacity: strength,
                    mode,
                    ..Default::default()
                })
                .unwrap();
                let result = grade.apply_pixel(base, Some([2., 2., 2., coverage]));
                let expected = 0.5 * ((1. - strength as f64) + strength as f64 * coverage as f64);
                assert_eq!(&result[..3], &base[..3]);
                assert!((result[3] as f64 - expected).abs() <= expected * 2e-7,
                    "{mode:?} coverage {coverage} strength {strength} result {result:?} expected {expected}");
            }
        }
    }
}

#[test]
fn partial_overlap_distinguishes_straight_color_and_emitted_energy() {
    use CalculationsMode::*;
    let base = [0.25, 2., -1., 0.5];
    let second = [0.75, -0.5, 1.5, 0.25];
    // At half strength the foreground covers 2/16, backdrop-only 7/16
    // and intersection 1/16. Reference coefficients are exact integers.
    for (mode, alpha) in [
        (Normal, 9. / 16.),
        (Copy, 6. / 16.),
        (Difference, 9. / 16.),
        (ClassicDifference, 9. / 16.),
        (Add, 9. / 16.),
        (AlphaAdd, 10. / 16.),
        (LuminescentAdd, 9. / 16.),
        (StencilAlpha, 5. / 16.),
        (SilhouetteAlpha, 7. / 16.),
    ] {
        for preserve in [false, true] {
            let grade = CalculationsGrade::new(CalculationsParameters {
                mode,
                second_opacity: 0.5,
                preserve_transparency: preserve,
                ..Default::default()
            })
            .unwrap();
            let out = grade.apply_pixel(base, Some(second));
            assert_eq!(out[3], if preserve { base[3] } else { alpha });
            for i in 0..3 {
                let b = f64::from(base[i]);
                let s = f64::from(second[i]);
                let expected = match mode {
                    Normal => (7. * b + 2. * s) / 9.,
                    Copy => (2. * b + s) / 3.,
                    Difference => (7. * b + s + (b - s).abs()) / 9.,
                    ClassicDifference => (7. * b + 2. * (b - s).abs()) / 9.,
                    Add => (8. * b + 2. * s) / 9.,
                    AlphaAdd => (4. * b + s) / 5.,
                    LuminescentAdd => (7. * b + 8. * s) / 9.,
                    StencilAlpha | SilhouetteAlpha => b,
                    _ => unreachable!(),
                };
                assert!(
                    (f64::from(out[i]) - expected).abs() < 2e-7,
                    "{mode:?} {out:?}"
                );
            }
        }
    }
    let glow = CalculationsGrade::new(CalculationsParameters {
        mode: LuminescentAdd,
        second_opacity: 1.,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(glow.apply_pixel([0.; 4], Some([1., 2., 3., 0.])), [0.; 4]);
    assert_eq!(
        glow.apply_pixel(base, Some([1., 2., 3., 0.])),
        [2.25, 6., 5., 0.5]
    );
    let low = glow.apply_pixel([0.; 4], Some([2., -0.5, 0.25, 1e-8]));
    assert_eq!(low, [2e8, -5e7, 2.5e7, 1e-8]);
}

#[test]
fn exact_grid_copy_does_not_import_coverage_or_hidden_color_from_neighbors() {
    for (width, x, neighbor) in [(11, 6, 5), (1920, 962, 961), (3840, 1920, 1921)] {
        let mut raster = vec![[0.; 4]; width as usize];
        raster[neighbor] = [8., -2., 0.25, 1.];
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        for alpha in [0., 1e-8, 1.] {
            raster[x as usize] = [-0.5, 2., 0.125, alpha];
            let frame = AuxiliaryFloatFrame::new(
                EffectFloatFrameView::new(
                    EffectFrameExtent::new(width, 1),
                    format,
                    ImageSampling::UNIT_SQUARE,
                    &raster,
                ),
                AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
            );
            for (stretch, padding) in [(false, 0), (false, 2), (true, 0)] {
                let grade = CalculationsGrade::new(CalculationsParameters {
                    mode: CalculationsMode::Copy,
                    second_opacity: 1.,
                    stretch,
                    ..Default::default()
                })
                .unwrap();
                let region = EffectRasterRegion::new(width + 2 * padding, 1, x + padding, 0, 1, 1);
                let mut pixel = [[1.; 4]];
                assert!(apply_calculations_auxiliary_controlled(
                    &mut pixel,
                    region,
                    frame,
                    grade,
                    CalculationsGrade::SAMPLING,
                    &mut || Ok::<_, ()>(())
                )
                .unwrap());
                assert_eq!(
                    pixel[0],
                    if alpha > 0. {
                        raster[x as usize]
                    } else {
                        [0.; 4]
                    },
                    "width {width}, x {x}, padding {padding}, alpha {alpha}"
                );
            }
        }
    }
}

#[test]
fn channel_extraction_matches_for_primary_and_secondary_with_or_without_inversion() {
    use CalculationsChannel::*;
    let input = [-0.125, 0.5, 2., 0.25];
    for invert in [false, true] {
        let p = if invert {
            [1.125, 0.5, -1., 0.75]
        } else {
            input
        };
        for (key, expected) in [
            (Rgba, p),
            (Red, [p[0], p[0], p[0], p[3]]),
            (Green, [p[1], p[1], p[1], p[3]]),
            (Blue, [p[2], p[2], p[2], p[3]]),
            (Gray, {
                let l = 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
                [l, l, l, p[3]]
            }),
            (Alpha, [p[3]; 4]),
        ] {
            let unary = CalculationsGrade::new(CalculationsParameters {
                input_channel: key,
                invert_input: invert,
                ..Default::default()
            })
            .unwrap();
            assert_eq!(unary.apply_pixel(input, None), expected);
            let copy = CalculationsGrade::new(CalculationsParameters {
                mode: CalculationsMode::Copy,
                second_opacity: 1.,
                second_channel: key,
                invert_second: invert,
                ..Default::default()
            })
            .unwrap();
            let pixel = copy.apply_pixel([1.; 4], Some(input));
            for i in 0..4 {
                assert!((pixel[i] - expected[i]).abs() < 2e-7);
            }
        }
    }
}
