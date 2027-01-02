//! Fixed-radius, coverage-aware sharpening in scene-linear RGB.
//!
//! At radius one each Gaussian iteration is the three-tap filter `[e, 1, e]`.
//! With a repeated endpoint this is equivalent to a symmetric extension
//! about the half-pixel boundary. That extension stays symmetric after each
//! pass, so we can cube the filter once and run just two separable axes.

/// Largest author-facing sharpening amount, in percent.
pub const SHARPEN_MAX_PERCENT: f32 = 4000.;
/// The three fractional box passes each reach one pixel per axis.
pub const SHARPEN_HALO: u32 = 3;

/// Validated dimensionless gain. The authoring layer resolves display units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SharpenGrade(f32);

impl SharpenGrade {
    pub fn new(gain: f32) -> Option<Self> {
        (0.0..=SHARPEN_MAX_PERCENT / 100.).contains(&gain).then_some(Self(gain))
    }

    pub fn gain(self) -> f32 {
        self.0
    }

    /// Common normalization cancels when RGB is divided by the filtered
    /// coverage. Keeping the centre near one avoids premature underflow.
    pub fn weights() -> [f32; 4] {
        let kernel = crate::adjustment::gaussian_fractional_box_kernel(
            crate::effect::SHARPEN_BLUR_RADIUS_PIXELS,
        );
        debug_assert_eq!(kernel.whole_radius, 0);
        debug_assert_eq!(crate::adjustment::GAUSSIAN_BOX_PASS_COUNT, 3);
        let e = f64::from(kernel.edge_weight);
        [
            1. + 6. * e * e,
            3. * e * (1. + e * e),
            3. * e * e,
            e * e * e,
        ]
        .map(|v| v as f32)
    }

    pub fn gpu_controls(self) -> [[f32; 4]; 2] {
        [Self::weights(), [self.gain(), 0., 0., 0.]]
    }
}

#[inline]
fn fold(index: isize, size: usize) -> usize {
    // Symmetry about -0.5 and n-0.5, including repeated reflections on
    // singleton and two-pixel axes.
    if index >= 0 && (index as usize) < size {
        return index as usize;
    }
    let n = size as isize;
    let i = index.rem_euclid(n * 2);
    i.min(n * 2 - 1 - i) as usize
}

#[inline]
fn filter(weights: [f32; 4], mut load: impl FnMut(isize) -> [f32; 4]) -> [f32; 4] {
    let mut sum = load(0).map(|c| c * weights[0]);
    for (i, w) in weights.into_iter().enumerate().skip(1) {
        let a = load(-(i as isize));
        let b = load(i as isize);
        for c in 0..4 {
            sum[c] += (a[c] + b[c]) * w;
        }
    }
    sum
}

/// Apply a validated gain to straight RGBA, keeping the original coverage.
pub fn sharpen_frame_f32(
    frame: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: SharpenGrade,
) -> bool {
    apply_controlled(frame, width, height, grade, &mut || {
        Ok::<(), std::convert::Infallible>(())
    })
    .unwrap_or(false)
}

pub(crate) fn apply_controlled<E>(
    frame: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: SharpenGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    if width == 0 || height == 0 || width.checked_mul(height) != Some(frame.len()) {
        return Ok(false);
    }
    if grade.gain() == 0. {
        return Ok(true);
    }
    checkpoint()?;
    let mut horizontal = Vec::new();
    if horizontal.try_reserve_exact(frame.len()).is_err() {
        return Ok(false);
    }
    horizontal.resize(frame.len(), [0.; 4]);
    let weights = SharpenGrade::weights();
    let workers = crate::parallel::worker_count(height);
    let band = width * (4096 / width).max(1).min(height);
    crate::parallel::render_strides_controlled(
        &mut horizontal,
        band,
        workers,
        |start, block| {
            for (out, row) in block.chunks_exact_mut(width).zip(frame[start..].chunks_exact(width))
            {
                for (x, dst) in out.iter_mut().enumerate() {
                    *dst = filter(weights, |d| {
                        let [r, g, b, a] = row[fold(x as isize + d, width)];
                        let a = a.clamp(0., 1.);
                        [r * a, g * a, b * a, a]
                    });
                }
            }
            Ok::<(), std::convert::Infallible>(())
        },
        |never| match never {},
        &mut *checkpoint,
    )?;
    checkpoint()?;
    crate::parallel::render_strides_controlled(
        frame,
        band,
        workers,
        |start, block| {
            for (i, row) in block.chunks_exact_mut(width).enumerate() {
                let y = (start / width + i) as isize;
                let offsets: [usize; 7] =
                    std::array::from_fn(|k| fold(y + k as isize - 3, height) * width);
                for (x, p) in row.iter_mut().enumerate() {
                    if p[3] <= 0. {
                        continue;
                    }
                    let sum = filter(weights, |d| horizontal[offsets[(d + 3) as usize] + x]);
                    if sum[3] > 0. {
                        for c in 0..3 {
                            p[c] += (p[c] - sum[c] / sum[3]) * grade.gain();
                        }
                    }
                }
            }
            Ok::<(), std::convert::Infallible>(())
        },
        |never| match never {},
        &mut *checkpoint,
    )?;
    checkpoint()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folded_sharpen_matches_six_independent_edge_repeating_passes() {
        let edge = f64::from(crate::adjustment::gaussian_fractional_box_kernel(1.).edge_weight);
        for (w, h) in [(1, 1), (1, 2), (2, 3), (7, 1), (33, 21), (5, 11)] {
            let source: Vec<_> = (0..w * h)
                .map(|i| {
                    [
                        (i * 17 % 31) as f32 / 9. - 1.,
                        1.5,
                        -0.5,
                        [0., 1e-24, 1., 0.2, 0.01][i % 5],
                    ]
                })
                .collect();
            let mut expected: Vec<_> = source
                .iter()
                .map(|p| {
                    let [r, g, b, a] = p.map(f64::from);
                    [r * a, g * a, b * a, a]
                })
                .collect();
            for vertical in [false, true].into_iter().cycle().take(6) {
                let old = expected.clone();
                for (i, out) in expected.iter_mut().enumerate() {
                    let (step, k, n) = if vertical {
                        (w, i / w, h)
                    } else {
                        (1, i % w, w)
                    };
                    let a = old[if k == 0 { i } else { i - step }];
                    let b = old[if k + 1 == n { i } else { i + step }];
                    for c in 0..4 {
                        out[c] = (old[i][c] + (a[c] + b[c]) * edge) / (1. + 2. * edge);
                    }
                }
            }
            for gain in [0., 0.25, 2., 4., 40.] {
                let mut output = source.clone();
                assert!(sharpen_frame_f32(
                    &mut output,
                    w,
                    h,
                    SharpenGrade::new(gain).unwrap()
                ));
                for ((p, base), v) in output.iter().zip(&source).zip(&expected) {
                    assert_eq!(p[3], base[3]);
                    if base[3] == 0. || gain == 0. {
                        assert_eq!(p, base);
                        continue;
                    }
                    for c in 0..3 {
                        let x = f64::from(base[c]);
                        let reference = x + (x - v[c] / v[3]) * f64::from(gain);
                        assert!(
                            (f64::from(p[c]) - reference).abs() < 1e-4,
                            "{w}x{h} {p:?} {reference}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn sharpen_preserves_hidden_colour_and_does_not_import_it() {
        let mut image = [[-9., 31., 8., 0.]; 15];
        image[7] = [3., -2., 0.5, 1e-25];
        let before = image;
        assert!(sharpen_frame_f32(
            &mut image,
            5,
            3,
            SharpenGrade::new(40.).unwrap()
        ));
        for (a, b) in image.iter().flatten().zip(before.iter().flatten()) {
            assert!((a - b).abs() <= 1e-4);
        }
        assert!(!sharpen_frame_f32(
            &mut image,
            5,
            4,
            SharpenGrade::new(1.).unwrap()
        ));
        for gain in [-1., 40.1, f32::NAN, f32::INFINITY] {
            assert!(SharpenGrade::new(gain).is_none());
        }
    }

    #[test]
    fn sharpen_can_cancel_before_the_second_axis() {
        let mut image = vec![[1.; 4]; 128 * 128];
        let mut calls = 0;
        let result = apply_controlled(
            &mut image,
            128,
            128,
            SharpenGrade::new(4.).unwrap(),
            &mut || {
                calls += 1;
                if calls == 3 {
                    Err("cancel")
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(result, Err("cancel"));
        assert_eq!(calls, 3);
    }
}
