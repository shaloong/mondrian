//! Directional blur integrates the bilinear reconstruction of associated
//! RGBA along a centred line in pixel space. The integral is translation
//! invariant: both backends need only integer offsets and positive weights.
use crate::box_blur::{BoxBlurDirection, BoxKernel};

/// Largest authored distance, in pixels.
pub const DIRECTIONAL_BLUR_AUTHOR_MAX_LENGTH_PIXELS: f32 = 1_000.0;
/// Limit of the original midpoint sampling API. Kept for callers estimating
/// legacy workloads. Integrated kernels also resolve the gaps between taps.
pub const MAX_DIRECTIONAL_BLUR_TAPS: u32 = 128;

pub(crate) const LENGTH_EPSILON: f32 = 1e-4;
pub(crate) const MAX_HALO: u32 = (DIRECTIONAL_BLUR_AUTHOR_MAX_LENGTH_PIXELS as u32).div_ceil(2) + 2;

pub(crate) fn valid_directional_blur_length(length: f32) -> Option<f32> {
    (0.0..=DIRECTIONAL_BLUR_AUTHOR_MAX_LENGTH_PIXELS)
        .contains(&length)
        .then_some(length)
}

// Reduce before conversion to radians. Exact cardinal and diagonal steps
// avoid introducing a faint off-axis contributor into an empty pixel.
fn unit(degrees: f64) -> [f64; 2] {
    let diagonal = std::f64::consts::FRAC_1_SQRT_2;
    let d = degrees % 360.;
    let [x, y] = match d.abs() {
        0. => [1., 0.],
        45. => [diagonal, diagonal],
        90. => [0., 1.],
        135. => [-diagonal, diagonal],
        180. => [-1., 0.],
        225. => [-diagonal, -diagonal],
        270. => [0., -1.],
        315. => [diagonal, -diagonal],
        angle => {
            let (sin, cos) = angle.to_radians().sin_cos();
            [cos, sin]
        }
    };
    [x, if d < 0. { -y } else { y }]
}

/// Directed unit vector, clockwise from positive screen X.
pub fn directional_blur_step(direction_degrees: f32) -> [f32; 2] {
    unit(f64::from(direction_degrees)).map(|v| v as f32)
}

/// Number of midpoint samples in the original discretization.
pub fn directional_blur_taps(length: f32) -> u32 {
    if !length.is_finite() || length <= LENGTH_EPSILON {
        return 1;
    }
    (length.ceil() as u32).clamp(1, MAX_DIRECTIONAL_BLUR_TAPS)
}

/// Preserve the conservative two-pixel margin used for tile assembly.
pub(crate) fn directional_blur_axis_halo(length: f32) -> Option<(u32, u32)> {
    let length = valid_directional_blur_length(length)?;
    let halo = if length <= LENGTH_EPSILON {
        0
    } else {
        (length * 0.5).ceil() as u32 + 2
    };
    Some((halo, halo))
}

/// A line has no preferred end. Retain the sign of very small negative
/// angles by folding into a signed half-turn instead of adding 180.
pub(crate) fn line_angle(degrees: f32) -> f64 {
    let a = f64::from(degrees) % 180.;
    if a > 90. {
        a - 180.
    } else if a <= -90. {
        a + 180.
    } else if a == 0. {
        0.
    } else {
        a
    }
}

/// Geometry shared by admission, the host filter and the device packet.
#[derive(Clone, Copy, Debug)]
pub struct DirectionalBlurPlan {
    length: f32,
    half: [f64; 2],
}

#[derive(Clone, Copy, Debug)]
struct Pair {
    offset: [i16; 2],
    weight: f32,
}

impl DirectionalBlurPlan {
    /// Validate even when invoked directly, outside authoring.
    pub fn new(length: f32, direction_degrees: f32) -> Option<Self> {
        let length = valid_directional_blur_length(length)?;
        if !direction_degrees.is_finite() {
            return None;
        }
        let half = unit(line_angle(direction_degrees)).map(|step| step * f64::from(length) * 0.5);
        Some(Self { length, half })
    }

    /// Axis-aligned integrals have a flat interior and up to two
    /// fractional pairs. Use the separable window machinery for those.
    pub fn axial_kernel(self) -> Option<(BoxBlurDirection, BoxKernel)> {
        let direction = if self.half[1] == 0. || self.length <= LENGTH_EPSILON {
            BoxBlurDirection::Horizontal
        } else if self.half[0] == 0. {
            BoxBlurDirection::Vertical
        } else {
            return None;
        };
        let kernel = if self.length <= LENGTH_EPSILON {
            BoxKernel::new(0.)
        } else {
            BoxKernel::integrated(self.length)
        };
        Some((direction, kernel))
    }

    // In major-axis coordinates each column meets at most four rows:
    // two pixels of tent support times a slope no larger than one.
    fn pair_capacity(self) -> usize {
        1 + 4 * (self.half[0].abs().max(self.half[1].abs()).ceil() as usize)
    }

    /// Upper bound on storage for an oblique kernel, including its header.
    pub fn gpu_packet_byte_limit(self) -> u64 {
        8 + 8 * self.pair_capacity() as u64
    }

    pub(crate) fn scratch_bytes(self, width: u32, height: u32) -> usize {
        if let Some((direction, kernel)) = self.axial_kernel() {
            kernel.suffix_bytes(direction, width, height)
        } else {
            self.pair_capacity() * std::mem::size_of::<Pair>()
        }
    }

    /// Emit one representative of each pair of symmetric lattice points.
    /// The centre has no counterpart. Integrating the basis instead of
    /// sampling a grid makes the weights independent of absolute position.
    fn visit(self, mut emit: impl FnMut(Pair)) -> f32 {
        let [x, y] = self.half.map(f64::abs);
        let (major, minor) = (x.max(y), x.min(y));
        let slope = minor / major;
        let sign = if self.half[1] < 0. { -1 } else { 1 };
        for i in 0..=major.ceil() as i16 {
            let low = if i == 0 {
                1
            } else {
                (f64::from(i - 1) * slope).floor() as i16
            };
            let high = (f64::from(i + 1) * slope).min(minor).ceil() as i16;
            for j in low..=high {
                let weight = basis_integral(major, minor, i, j);
                if weight > 0. {
                    let offset = if x >= y { [i, j * sign] } else { [j, i * sign] };
                    emit(Pair { offset, weight });
                }
            }
        }
        basis_integral(major, minor, 0, 0)
    }

    /// Two header words (pair count and centre weight), then signed i16
    /// offsets packed into one word and the f32 weight of each endpoint.
    pub fn gpu_words(self) -> Option<Vec<u32>> {
        if self.axial_kernel().is_some() {
            return None;
        }
        let mut words = Vec::with_capacity(2 + 2 * self.pair_capacity());
        words.extend([0, 0]);
        let centre = self.visit(|pair| {
            let [x, y] = pair.offset;
            words.push(u32::from(x as u16) | (u32::from(y as u16) << 16));
            words.push(pair.weight.to_bits());
        });
        words[0] = (words.len() / 2 - 1) as u32;
        words[1] = centre.to_bits();
        Some(words)
    }
}

// Pull back a bilinear lattice basis onto u in [-1,1]. Each tent has one
// kink. Between consecutive kinks the product is quadratic, so the three
// point rule on each interval gives its exact integral (up to roundoff).
fn basis_integral(a: f64, b: f64, i: i16, j: i16) -> f32 {
    let (i, j) = (f64::from(i), f64::from(j));
    let lo = ((i - 1.) / a).max((j - 1.) / b).max(-1.);
    let hi = ((i + 1.) / a).min((j + 1.) / b).min(1.);
    if lo >= hi {
        return 0.;
    }
    let u = (i / a).clamp(lo, hi);
    let v = (j / b).clamp(lo, hi);
    let value = |t: f64| (1. - (a * t - i).abs()).max(0.) * (1. - (b * t - j).abs()).max(0.);
    let segment = |p: f64, q: f64| (q - p) * (value(p) + 4. * value((p + q) * 0.5) + value(q));
    let (p, q) = (u.min(v), u.max(v));
    ((segment(lo, p) + segment(p, q) + segment(q, hi)) / 12.) as f32
}

/// Apply a centred exposure, in place on a straight RGBA Float32 frame.
pub fn directional_blur_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    length: f32,
    direction_degrees: f32,
) -> bool {
    apply_directional_blur_f32_controlled(
        pixels,
        width,
        height,
        length,
        direction_degrees,
        &mut || Ok::<(), std::convert::Infallible>(()),
    )
    .is_ok_and(|applied| applied)
}

pub(crate) fn apply_directional_blur_f32_controlled<E>(
    working: &mut [[f32; 4]],
    width: usize,
    height: usize,
    length: f32,
    direction_degrees: f32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(plan) = DirectionalBlurPlan::new(length, direction_degrees) else {
        return Ok(false);
    };
    let Some(count) = width.checked_mul(height).filter(|&n| n > 0 && n <= working.len()) else {
        return Ok(false);
    };
    if let Some((direction, kernel)) = plan.axial_kernel() {
        return kernel.apply(working, [width, height], 1, direction, true, checkpoint);
    }
    checkpoint()?;
    let mut pairs = Vec::with_capacity(plan.pair_capacity());
    let centre = plan.visit(|pair| pairs.push(pair));
    let frame = &mut working[..count];
    let mut source = frame.to_vec();
    crate::straight_alpha::premultiply_rgba_controlled(&mut source, checkpoint)?;
    let rows = (4096 / width).max(1).min(height);
    crate::parallel::render_strides_controlled(
        frame,
        rows * width,
        crate::parallel::worker_count(height),
        |start, band| {
            for (dy, row) in band.chunks_exact_mut(width).enumerate() {
                let y = start / width + dy;
                filter_row(&source, y, row, centre, &pairs);
            }
            Ok::<(), std::convert::Infallible>(())
        },
        |never| match never {},
        &mut *checkpoint,
    )?;
    checkpoint()?;
    Ok(true)
}

// Traverse horizontal strips so each offset reads contiguous source runs.
// Bound the length of a Float32 reduction on both backends. This keeps
// extended-range colour stable over thousands of contributions.
fn filter_row(source: &[[f32; 4]], y: usize, row: &mut [[f32; 4]], centre: f32, pairs: &[Pair]) {
    const LANES: usize = 128;
    let width = row.len();
    let height = source.len() / width;
    for (block, out) in row.chunks_mut(LANES).enumerate() {
        let first = block * LANES;
        let end = first + out.len();
        for (dst, src) in out.iter_mut().zip(&source[y * width + first..]) {
            *dst = src.map(|c| c * centre);
        }
        for group in pairs.chunks(32) {
            let mut partial = [[0f32; 4]; LANES];
            let partial = &mut partial[..out.len()];
            for &Pair { offset: [dx, dy], weight } in group {
                let x = dx as usize;
                let top = y.saturating_add_signed(-isize::from(dy)).min(height - 1);
                let bottom = y.saturating_add_signed(isize::from(dy)).min(height - 1);
                let a = &source[top * width..][..width];
                let b = &source[bottom * width..][..width];
                if first >= x && end + x <= width {
                    let left = &a[first - x..end - x];
                    let right = &b[first + x..end + x];
                    for ((sum, l), r) in partial.iter_mut().zip(left).zip(right) {
                        for c in 0..4 {
                            sum[c] += (l[c] + r[c]) * weight;
                        }
                    }
                } else {
                    for (i, sum) in partial.iter_mut().enumerate() {
                        let l = a[(first + i).saturating_sub(x)];
                        let r = b[(first + i + x).min(width - 1)];
                        for c in 0..4 {
                            sum[c] += (l[c] + r[c]) * weight;
                        }
                    }
                }
            }
            for (dst, sum) in out.iter_mut().zip(partial) {
                for c in 0..4 {
                    dst[c] += sum[c];
                }
            }
        }
        for pixel in out {
            *pixel = crate::coverage::straight_rgba_from_premultiplied(*pixel);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHECKPOINT_LIMIT: usize = 1_000_000;

    fn blur(
        pixels: &mut [[f32; 4]],
        width: usize,
        height: usize,
        length: f32,
        direction: f32,
    ) -> bool {
        let mut counter = 0;
        apply_directional_blur_f32_controlled(pixels, width, height, length, direction, &mut || {
            counter += 1;
            (counter <= CHECKPOINT_LIMIT).then_some(()).ok_or(())
        })
        .expect("checkpoint limit is generous")
    }

    #[test]
    fn directional_blur_resolves_subpixels_and_does_not_skip_periodic_lines() {
        let mut impulse = [[0., 0., 0., 1.]; 5];
        impulse[2][0] = 1.;
        assert!(blur(&mut impulse, 5, 1, 0.5, 0.));
        assert_eq!(impulse.map(|p| p[0]), [0., 0.0625, 0.875, 0.0625, 0.]);
        let mut stripes: Vec<_> = (0..1024).map(|i| [f32::from(i % 4 == 0), 0., 0., 1.]).collect();
        assert!(blur(&mut stripes, 1024, 1, 512., 0.));
        for p in &stripes[256..768] {
            assert_eq!(p[0], 0.25);
        }
        let mut line = vec![[0., 0., 0., 1.]; 1001];
        line[500][0] = 1.;
        assert!(blur(&mut line, 1001, 1, 1000., 0.));
        assert!(line.iter().all(|p| p[0] > 0.));
        assert_eq!(line[0][0], 0.0005);
        assert_eq!(line[500][0], 0.001);
    }

    #[test]
    fn directional_blur_preserves_identity_and_observes_cancellation() {
        let mut pixels = vec![[4., 1., -1., 0.]; 65 * 113];
        let original = pixels.clone();
        assert!(blur(&mut pixels, 65, 113, LENGTH_EPSILON, 90.));
        assert_eq!(pixels, original);
        assert!(!blur(&mut pixels, 65, 114, 100., 92.));
        let mut calls = 0;
        let result =
            apply_directional_blur_f32_controlled(&mut pixels, 65, 113, 12., 20., &mut || {
                calls += 1;
                if calls == 5 {
                    Err("cancelled")
                } else {
                    Ok(())
                }
            });
        assert_eq!(result, Err("cancelled"));
        assert_eq!(calls, 5);
    }

    #[test]
    fn directional_blur_packet_is_periodic_positive_and_normalized() {
        for angle in [-89.999f32, 0.0001, 23.5, 45., 89., 125., f32::MAX] {
            for length in [0.001, 1., 2., 3.125, 128., 999.75, 1000.] {
                let plan = DirectionalBlurPlan::new(length, angle).unwrap();
                let reduced = DirectionalBlurPlan::new(length, angle % 180.).unwrap();
                assert_eq!(plan.gpu_words(), reduced.gpu_words());
                if let Some(words) = plan.gpu_words() {
                    assert!((words.len() * 4) as u64 <= plan.gpu_packet_byte_limit());
                    assert_eq!(words[0] as usize * 2 + 2, words.len());
                    let mut total = f64::from(f32::from_bits(words[1]));
                    for pair in words[2..].chunks_exact(2) {
                        let w = f32::from_bits(pair[1]);
                        assert!(w > 0.);
                        total += 2. * f64::from(w);
                    }
                    assert!((total - 1.).abs() < 1e-7, "{length} {angle}: {total}");
                }
            }
        }
    }

    #[test]
    fn directional_blur_matches_independent_dense_exposure_integrals() {
        // Midpoint quadrature on a much denser grid than the image, using
        // literal coordinates instead of the production kernel generator.
        let (width, height) = (13, 9);
        let input: Vec<_> = (0..width * height)
            .map(|i| {
                let t = (i * 41 % 79) as f32 / 78.;
                [2.5 * t - 1., 1. - t, 4. * t, [0., 0.5, 1., 0.001][i % 4]]
            })
            .collect();
        for (length, angle) in [
            (0.4f32, 20f32),
            (1.75, 90.),
            (3.75, 0.),
            (4.125, 90.),
            (10.25, -57.),
            (19., 45.),
            (139.5, 29.),
            (1000., 132.5),
        ] {
            let mut actual = input.clone();
            assert!(blur(&mut actual, width, height, length, angle));
            let (sin, cos) = f64::from(angle).to_radians().sin_cos();
            for (x, y) in [(0, 0), (2, 7), (6, 4), (12, 8), (10, 3)] {
                let mut sum = [0.; 4];
                let count = 131072;
                for k in 0..count {
                    let t = ((f64::from(k) + 0.5) / f64::from(count) - 0.5) * f64::from(length);
                    let u = (x as f64 + cos * t).clamp(0., (width - 1) as f64);
                    let v = (y as f64 + sin * t).clamp(0., (height - 1) as f64);
                    for i in [u.floor(), u.floor() + 1.] {
                        for j in [v.floor(), v.floor() + 1.] {
                            let p = input[(j as usize).min(height - 1) * width
                                + (i as usize).min(width - 1)];
                            let w = (1. - (u - i).abs()) * (1. - (v - j).abs()) * f64::from(p[3]);
                            sum[3] += w;
                            for c in 0..3 {
                                sum[c] += w * f64::from(p[c]);
                            }
                        }
                    }
                }
                let actual = actual[y * width + x];
                for c in 0..4 {
                    let expected = if c == 3 {
                        sum[3] / f64::from(count)
                    } else {
                        sum[c] / sum[3]
                    };
                    assert!(
                        (f64::from(actual[c]) - expected).abs() < 2e-6,
                        "{length} {angle} {x},{y} {c}: {actual:?} {expected}"
                    );
                }
            }
        }
    }

    #[test]
    fn direction_step_uses_screen_coordinates() {
        let right = directional_blur_step(0.0);
        assert!((right[0] - 1.0).abs() < 1.0e-6);
        assert!(right[1].abs() < 1.0e-6);
        let down = directional_blur_step(90.0);
        assert!(down[0].abs() < 1.0e-6);
        assert!((down[1] - 1.0).abs() < 1.0e-6);
        let up = directional_blur_step(270.0);
        assert!(up[0].abs() < 1.0e-6);
        assert!((up[1] + 1.0).abs() < 1.0e-6);
    }

    #[test]
    fn halo_covers_half_the_blur_length() {
        assert_eq!(directional_blur_axis_halo(0.0), Some((0, 0)));
        assert_eq!(directional_blur_axis_halo(4.0), Some((4, 4)));
        assert_eq!(directional_blur_axis_halo(5.0), Some((5, 5)));
        assert_eq!(directional_blur_axis_halo(f32::NAN), None);
        assert_eq!(
            directional_blur_axis_halo(DIRECTIONAL_BLUR_AUTHOR_MAX_LENGTH_PIXELS + 1.0),
            None
        );
    }

    #[test]
    fn taps_grow_with_length_and_stop_at_the_cap() {
        assert_eq!(directional_blur_taps(0.0), 1);
        assert_eq!(directional_blur_taps(1.0), 1);
        assert_eq!(directional_blur_taps(2.5), 3);
        assert_eq!(directional_blur_taps(10_000.0), MAX_DIRECTIONAL_BLUR_TAPS);
    }

    #[test]
    fn zero_length_is_an_identity() {
        let original = vec![[0.25, 0.5, 0.75, 1.0], [0.0, 0.0, 0.0, 0.0]];
        let mut pixels = original.clone();
        assert!(blur(&mut pixels, 2, 1, 0.0, 33.0));
        assert_eq!(pixels, original);
    }

    #[test]
    fn invalid_parameters_are_reported_as_unsupported() {
        let mut pixels = vec![[0.5, 0.5, 0.5, 1.0]];
        assert!(!blur(&mut pixels, 1, 1, f32::NAN, 0.0));
        assert!(!blur(&mut pixels, 1, 1, -4.0, 0.0));
        assert!(!blur(
            &mut pixels,
            1,
            1,
            DIRECTIONAL_BLUR_AUTHOR_MAX_LENGTH_PIXELS + 1.0,
            0.0
        ));
        assert!(!blur(&mut pixels, 1, 1, 4.0, f32::INFINITY));
    }

    #[test]
    fn constant_frames_survive_any_direction() {
        let mut pixels = vec![[0.25, 0.5, 0.75, 1.0]; 7 * 5];
        assert!(blur(&mut pixels, 7, 5, 5.0, 30.0));
        for pixel in &pixels {
            assert!((pixel[0] - 0.25).abs() < 1.0e-6, "{pixel:?}");
            assert!((pixel[1] - 0.5).abs() < 1.0e-6, "{pixel:?}");
            assert!((pixel[2] - 0.75).abs() < 1.0e-6, "{pixel:?}");
            assert!((pixel[3] - 1.0).abs() < 1.0e-6, "{pixel:?}");
        }
    }

    #[test]
    fn horizontal_blur_spreads_the_bright_pixel_along_its_row() {
        let mut pixels = vec![[0.0, 0.0, 0.0, 1.0]; 9];
        pixels[4] = [1.0, 1.0, 1.0, 1.0];
        assert!(blur(&mut pixels, 9, 1, 3.0, 0.0));
        assert!(pixels[4][0] > 0.0);
        assert!((pixels[3][0] - pixels[5][0]).abs() < 1.0e-6);
        assert!(pixels[3][0] > 0.0);
        assert_eq!(pixels[0][0], 0.0);
        assert_eq!(pixels[8][0], 0.0);
        let total: f32 = pixels.iter().map(|pixel| pixel[0]).sum();
        assert!((total - 1.0).abs() < 1.0e-4, "mass {total}");
    }

    #[test]
    fn vertical_direction_only_affects_its_column() {
        let mut pixels = vec![[0.0, 0.0, 0.0, 1.0]; 9];
        pixels[4] = [1.0, 1.0, 1.0, 1.0];
        assert!(blur(&mut pixels, 1, 9, 3.0, 90.0));
        assert!(pixels[4][0] > 0.0);
        assert!((pixels[3][0] - pixels[5][0]).abs() < 1.0e-6);
        assert!(pixels[3][0] > 0.0);
        assert_eq!(pixels[0][0], 0.0);
        assert_eq!(pixels[8][0], 0.0);
    }

    #[test]
    fn diagonal_direction_reaches_diagonal_neighbours() {
        let mut pixels = vec![[0.0, 0.0, 0.0, 1.0]; 49];
        pixels[3 * 7 + 3] = [1.0, 1.0, 1.0, 1.0];
        assert!(blur(&mut pixels, 7, 7, 3.0, 45.0));
        assert!(pixels[2 * 7 + 2][0] > 0.0, "up-left sample");
        assert!(pixels[4 * 7 + 4][0] > 0.0, "down-right sample");
        assert_eq!(pixels[2 * 7 + 4][0], 0.0, "up-right must stay untouched");
    }

    #[test]
    fn transparent_neighbours_do_not_tint_an_opaque_pixel() {
        let mut pixels = vec![
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        assert!(blur(&mut pixels, 3, 1, 3.0, 0.0));
        let centre = pixels[1];
        assert!(centre[0].abs() < 1.0e-6, "red leaked in: {centre:?}");
        assert!(centre[2].abs() < 1.0e-6, "blue leaked in: {centre:?}");
        assert!((centre[1] - 1.0).abs() < 1.0e-6, "green lost: {centre:?}");
        assert!(centre[3] < 1.0, "coverage should be diluted: {centre:?}");
    }

    #[test]
    fn hdr_values_are_not_clamped() {
        let mut pixels = vec![
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 8.0, 0.0, 1.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        assert!(blur(&mut pixels, 3, 1, 4.0, 0.0));
        assert!(pixels[1][1] > 1.0, "HDR value was clamped: {pixels:?}");
    }

    #[test]
    fn fractional_lengths_stay_symmetric_and_conservative() {
        let mut pixels = vec![[0.0, 0.0, 0.0, 1.0]; 11];
        pixels[5] = [1.0, 1.0, 1.0, 1.0];
        assert!(blur(&mut pixels, 11, 1, 2.5, 0.0));
        assert!((pixels[4][0] - pixels[6][0]).abs() < 1.0e-6);
        let total: f32 = pixels.iter().map(|pixel| pixel[0]).sum();
        assert!((total - 1.0).abs() < 1.0e-4, "mass {total}");
    }
}
