//! Spherize distortion (DST-05 in the effect list).
//!
//! The effect bulges a circular region of the frame into a sphere: content is
//! magnified where the sphere faces the viewer and compressed towards the rim,
//! so the region reads as a lens rather than as a plain zoom.
//!
//! The mapping is a pure inverse resampling — destination pixel in, source
//! pixel out — so the kernel holds no state and its result is independent of
//! the processing order. For a pixel at distance `d` from the centre and a
//! sphere of radius `r`, the sample distance is
//!
//! ```text
//! d' = r * asin(clamp(d / r, 0, 1)) / (pi / 2)
//! ```
//!
//! which is monotone, fixes `d = 0` (the pole stays the pole) and fixes
//! `d = r` (the rim stays the rim). The inverse scale starts at 2/π;
//! its derivative grows without bound at the rim.
//!
//! The kernel works on premultiplied colour in the working scene-linear space
//! and never clamps colour; coverage is capped at one by the shared
//! unpremultiply helper.

use crate::coverage::straight_rgba_from_premultiplied;

mod profile;

/// Largest authored radius, in frame pixels.
pub const SPHERIZE_MAX_RADIUS_PIXELS: f32 = 2_500.0;

/// Smallest authored radius.
pub const SPHERIZE_MIN_RADIUS_PIXELS: f32 = 0.0;

/// Errors raised when author values cannot describe an executable spherize.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpherizeError {
    /// The radius is not finite or is outside the declared range.
    Radius,
    /// The centre is not a finite point.
    Centre,
}

impl std::fmt::Display for SpherizeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Radius => write!(
                formatter,
                "spherize radius must be within {SPHERIZE_MIN_RADIUS_PIXELS}..{SPHERIZE_MAX_RADIUS_PIXELS} pixels"
            ),
            Self::Centre => formatter.write_str("spherize centre must be a finite point"),
        }
    }
}

impl std::error::Error for SpherizeError {}

/// Authored spherize state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpherizeGrade {
    radius_pixels: f32,
    centre: [f32; 2],
    reference_grid: Option<[u32; 2]>,
}

impl SpherizeGrade {
    /// Builds a grade, rejecting state the declared ranges cannot express.
    pub fn new(radius_pixels: f32, centre: [f32; 2]) -> Result<Self, SpherizeError> {
        if !radius_pixels.is_finite()
            || !(SPHERIZE_MIN_RADIUS_PIXELS..=SPHERIZE_MAX_RADIUS_PIXELS).contains(&radius_pixels)
        {
            return Err(SpherizeError::Radius);
        }
        if !centre[0].is_finite() || !centre[1].is_finite() {
            return Err(SpherizeError::Centre);
        }
        Ok(Self { radius_pixels, centre, reference_grid: None })
    }

    pub(crate) fn with_reference_grid(mut self, grid: [u32; 2]) -> Result<Self, SpherizeError> {
        if grid.contains(&0) {
            return Err(SpherizeError::Centre);
        }
        self.reference_grid = Some(grid);
        Ok(self)
    }

    pub(crate) fn reference_grid(self) -> Option<[u32; 2]> {
        self.reference_grid
    }

    /// Radius of the sphere in frame pixels.
    pub fn radius_pixels(&self) -> f32 {
        self.radius_pixels
    }

    /// Centre of the sphere in frame pixels.
    pub fn centre(&self) -> [f32; 2] {
        self.centre
    }

    /// `true` when the effect cannot change any pixel.
    pub const fn is_identity(&self) -> bool {
        self.radius_pixels <= 1.0e-6
    }

    /// Authored scalar controls for signatures and tooling. The GPU
    /// receives the projected axis terms from [`Self::gpu_words`].
    pub fn gpu_controls(&self) -> [f32; 4] {
        [self.centre[0], self.centre[1], self.radius_pixels, 0.0]
    }
}

struct Snapshot {
    width: usize,
    height: usize,
    pixels: Vec<[f32; 4]>,
}

impl Snapshot {
    fn coordinate(p: usize, delta: f32, len: usize) -> (usize, usize, f32) {
        let end = len - 1;
        let base = p.saturating_add_signed(delta as isize).min(end);
        let q = if delta < 0. {
            base.saturating_sub(1)
        } else {
            (base + 1).min(end)
        };
        (base, q, delta.abs().fract())
    }

    fn sample(&self, x: usize, y: usize, delta: [f32; 2]) -> [f32; 4] {
        let (left, right, fx) = Self::coordinate(x, delta[0], self.width);
        let (top, bottom, fy) = Self::coordinate(y, delta[1], self.height);
        let [a, b, c, d] = [
            top * self.width + left,
            top * self.width + right,
            bottom * self.width + left,
            bottom * self.width + right,
        ]
        .map(|i| self.pixels[i]);
        straight_rgba_from_premultiplied(std::array::from_fn(|i| {
            let upper = (1. - fx) * a[i] + fx * b[i];
            let lower = (1. - fx) * c[i] + fx * d[i];
            (1. - fy) * upper + fy * lower
        }))
    }
}

/// Applies the spherize to a whole frame, returning `false` when the frame
/// cannot be processed.
pub fn spherize_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: SpherizeGrade,
) -> bool {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    apply_spherize_f32_controlled(pixels, width, height, grade, &mut checkpoint).unwrap_or(false)
}

/// Applies the spherize in place with an explicit cancellation checkpoint.
pub(crate) fn apply_spherize_f32_controlled<E>(
    working: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: SpherizeGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(pixel_count) = width.checked_mul(height) else {
        return Ok(false);
    };
    if pixel_count == 0 || working.len() < pixel_count || width == 0 || height == 0 {
        return Ok(false);
    }
    if grade.is_identity() {
        return Ok(true);
    }

    checkpoint()?;
    let geometry = grade.projection(width, height);
    let columns = geometry.span(0, width);
    let rows = geometry.span(1, height);
    if columns.is_empty() || rows.is_empty() {
        return Ok(true);
    }

    // The inverse projection only moves towards the pole. Its interpolation
    // taps are confined to the enclosing integer rectangle, even when the
    // centre is outside the image. Keep the destination straight throughout.
    let mut source = Snapshot {
        width: columns.len(),
        height: rows.len(),
        pixels: Vec::new(),
    };
    if source.pixels.try_reserve_exact(source.width * source.height).is_err() {
        return Ok(false);
    }
    let frame = &mut working[rows.start * width..rows.end * width];
    let band_height = (8192 / source.width).max(1).min(source.height);
    for (j, row) in frame.chunks_exact(width).enumerate() {
        if j % band_height == 0 {
            checkpoint()?;
        }
        source.pixels.extend(row[columns.clone()].iter().map(|&[r, g, b, a]| {
            let a = a.clamp(0., 1.);
            [r * a, g * a, b * a, a]
        }));
    }
    checkpoint()?;
    crate::parallel::render_strides_controlled(
        frame,
        width * band_height,
        crate::parallel::worker_count(source.height),
        |first, band| {
            for (i, row) in band.chunks_exact_mut(width).enumerate() {
                let y = first / width + i;
                let v = geometry.axis(1, rows.start + y);
                for (x, dst) in row[columns.clone()].iter_mut().enumerate() {
                    let u = geometry.axis(0, columns.start + x);
                    if let Some(delta) = profile::displacement(u, v) {
                        *dst = source.sample(x, y, delta);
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
    fn rim_pole_and_outside_keep_hidden_rgb_and_low_coverage_is_filtered_once() {
        let hidden = [12., -7., 6., 0.];
        let mut pixels = vec![hidden; 13 * 11];
        let centre = 5 * 13 + 6;
        pixels[centre + 2] = [2., -0.5, 1., 1e-21];
        assert!(spherize_frame_f32(&mut pixels, 13, 11, grade(5., [6., 5.])));
        for (i, p) in pixels.iter().enumerate() {
            let x = (i % 13).abs_diff(6);
            let y = (i / 13).abs_diff(5);
            if i == centre || x * x + y * y >= 25 {
                assert_eq!(*p, hidden);
            }
        }
        let p = pixels[centre + 3];
        assert!(p[3] > 0. && p[3] <= 1e-21);
        for (a, b) in p[..3].iter().zip([2., -0.5, 1.]) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn maximum_radius_matches_analytic_coordinates_up_to_the_rim() {
        for centre in [[4096.75, 2159.5], [-2000.125, 32.625], [2500., 2500.]] {
            let sphere = grade(2500., centre);
            let projection = sphere.projection(8192, 4320);
            let [cx, cy] = centre.map(f64::from);
            for x in (0..8192).step_by(7) {
                let dx = x as f64 - cx;
                if dx.abs() > 2500. {
                    continue;
                }
                let rim = (cy + (2500f64.powi(2) - dx * dx).sqrt()) as usize;
                for y in (0..4320).step_by(71).chain(rim.saturating_sub(1)..=rim + 1) {
                    let dy = y as f64 - cy;
                    let d = dx.hypot(dy);
                    let gain = if d > 0. && d < 2500. {
                        (d / 2500.).asin() * 2500. * std::f64::consts::FRAC_2_PI / d - 1.
                    } else {
                        0.
                    };
                    let offset =
                        profile::displacement(projection.axis(0, x), projection.axis(1, y))
                            .unwrap_or([0.; 2]);
                    for (actual, expected) in offset.into_iter().zip([dx * gain, dy * gain]) {
                        assert!(
                            (f64::from(actual) - expected).abs() <= 1e-4,
                            "{x},{y} {actual} vs {expected}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn cancellation_during_snapshot_keeps_the_destination_straight() {
        let mut pixels = vec![[2., -1., 1., 0.125]; 257 * 193];
        let mut calls = 0;
        let result = apply_spherize_f32_controlled(
            &mut pixels,
            257,
            193,
            grade(2500., [0., 0.]),
            &mut || {
                calls += 1;
                if calls == 3 {
                    Err("stop")
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(result, Err("stop"));
        assert!(pixels.iter().all(|p| *p == [2., -1., 1., 0.125]));
    }

    #[test]
    fn profile_packets_cover_both_axes_and_ignore_out_of_view_lenses() {
        let outside = grade(2500., [f32::MAX, -f32::MAX]);
        let mut pixels = vec![[1., 0., 2., 0.]; 100];
        assert!(spherize_frame_f32(&mut pixels, 10, 10, outside));
        assert!(pixels.iter().all(|p| *p == [1., 0., 2., 0.]));
        for (width, height) in [(1, 1), (4096, 2160), (1, 8192)] {
            assert_eq!(
                (outside.gpu_words(width, height).len() * 4) as u64,
                SpherizeGrade::gpu_upload_bytes(width, height)
            );
        }
    }

    fn grade(radius: f32, centre: [f32; 2]) -> SpherizeGrade {
        SpherizeGrade::new(radius, centre).expect("valid spherize grade")
    }

    fn frame(width: usize, height: usize) -> Vec<[f32; 4]> {
        let mut pixels = vec![[0.0_f32; 4]; width * height];
        for y in 0..height {
            for x in 0..width {
                let value = 0.04 * (x + 2 * y) as f32;
                pixels[y * width + x] = [value, 0.5 - value * 0.2, value * 1.4, 1.0];
            }
        }
        pixels
    }

    /// An independent implementation of the documented mapping.
    fn reference_sample(
        source: &[[f32; 4]],
        width: usize,
        height: usize,
        column: usize,
        row: usize,
        grade: SpherizeGrade,
    ) -> [f32; 4] {
        let centre_x = f64::from(grade.centre()[0]);
        let centre_y = f64::from(grade.centre()[1]);
        let radius = f64::from(grade.radius_pixels());
        let delta_x = column as f64 - centre_x;
        let delta_y = row as f64 - centre_y;
        let distance = delta_x.hypot(delta_y);
        if radius <= 0.0 || distance >= radius || distance <= f64::EPSILON {
            return source[row * width + column];
        }
        let sample_distance = radius * (distance / radius).asin() / std::f64::consts::FRAC_PI_2;
        let scale = sample_distance / distance;
        let x = (centre_x + delta_x * scale).clamp(0.0, (width - 1) as f64);
        let y = (centre_y + delta_y * scale).clamp(0.0, (height - 1) as f64);
        let x0 = x.floor();
        let y0 = y.floor();
        let x1 = (x0 as usize + 1).min(width - 1);
        let y1 = (y0 as usize + 1).min(height - 1);
        let fx = (x - x0) as f32;
        let fy = (y - y0) as f32;
        let mut sampled = [0.0_f32; 4];
        for channel in 0..4 {
            let a = source[y0 as usize * width + x0 as usize][channel];
            let b = source[y0 as usize * width + x1][channel];
            let c = source[y1 * width + x0 as usize][channel];
            let d = source[y1 * width + x1][channel];
            let top = a + (b - a) * fx;
            let bottom = c + (d - c) * fx;
            sampled[channel] = top + (bottom - top) * fy;
        }
        sampled
    }

    #[test]
    fn rejects_author_state_outside_the_declared_ranges() {
        assert_eq!(
            SpherizeGrade::new(f32::NAN, [1.0, 1.0]),
            Err(SpherizeError::Radius)
        );
        assert_eq!(
            SpherizeGrade::new(2_501.0, [1.0, 1.0]),
            Err(SpherizeError::Radius)
        );
        assert_eq!(
            SpherizeGrade::new(-1.0, [1.0, 1.0]),
            Err(SpherizeError::Radius)
        );
        assert_eq!(
            SpherizeGrade::new(10.0, [f32::INFINITY, 1.0]),
            Err(SpherizeError::Centre)
        );
    }

    #[test]
    fn zero_radius_is_identity() {
        assert!(grade(0.0, [4.0, 4.0]).is_identity());
        let mut pixels = frame(5, 5);
        let original = pixels.clone();
        assert!(spherize_frame_f32(
            &mut pixels,
            5,
            5,
            grade(0.0, [2.0, 2.0])
        ));
        assert_eq!(pixels, original);
    }

    #[test]
    fn the_centre_pixel_is_untouched() {
        let mut pixels = frame(9, 9);
        let original = pixels.clone();
        assert!(spherize_frame_f32(
            &mut pixels,
            9,
            9,
            grade(4.0, [4.0, 4.0])
        ));
        assert_eq!(pixels[4 * 9 + 4], original[4 * 9 + 4]);
    }

    #[test]
    fn pixels_at_and_beyond_the_rim_are_untouched() {
        let mut pixels = frame(11, 11);
        let original = pixels.clone();
        assert!(spherize_frame_f32(
            &mut pixels,
            11,
            11,
            grade(4.0, [5.0, 5.0])
        ));
        for y in 0..11 {
            for x in 0..11 {
                let distance = ((x as f64 - 5.0).powi(2) + (y as f64 - 5.0).powi(2)).sqrt();
                if distance >= 4.0 {
                    assert_eq!(pixels[y * 11 + x], original[y * 11 + x]);
                }
            }
        }
    }

    #[test]
    fn the_mapping_matches_an_independent_evaluation() {
        let mut pixels = frame(13, 11);
        let original = pixels.clone();
        let applied = grade(4.5, [5.5, 6.25]);
        assert!(spherize_frame_f32(&mut pixels, 13, 11, applied));
        for row in 0..11 {
            for column in 0..13 {
                let expected = reference_sample(&original, 13, 11, column, row, applied);
                let actual = pixels[row * 13 + column];
                for channel in 0..4 {
                    let difference = (expected[channel] - actual[channel]).abs();
                    assert!(
                        difference <= 2.0e-6,
                        "pixel ({column},{row}) channel {channel}: expected {expected:?} actual {actual:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_bulge_magnifies_the_centre() {
        // A single bright pixel one texel right of the centre must spread into
        // a wider footprint after the bulge magnifies that area.
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; 11 * 11];
        pixels[5 * 11 + 6] = [1.0, 1.0, 1.0, 1.0];
        assert!(spherize_frame_f32(
            &mut pixels,
            11,
            11,
            grade(4.0, [5.0, 5.0])
        ));
        let lit = pixels.iter().filter(|pixel| pixel[0] > 0.01 && pixel[3] > 0.0).count();
        assert!(lit > 1, "the bulge must spread the impulse, lit {lit}");
    }

    #[test]
    fn transparent_neighbours_do_not_stain_visible_pixels() {
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 0.0]; 9 * 9];
        for y in 3..6 {
            for x in 3..6 {
                pixels[y * 9 + x] = [0.4, 0.4, 0.4, 1.0];
            }
        }
        assert!(spherize_frame_f32(
            &mut pixels,
            9,
            9,
            grade(3.5, [4.0, 4.0])
        ));
        let centre = pixels[4 * 9 + 4];
        assert!((centre[0] - 0.4).abs() < 1.0e-5, "centre {centre:?}");
        assert!((centre[3] - 1.0).abs() < 1.0e-5, "centre {centre:?}");
    }

    #[test]
    fn extended_range_colour_is_not_clamped() {
        let mut pixels = vec![[0.0_f32; 4]; 9 * 9];
        for pixel in pixels.iter_mut() {
            *pixel = [4.0, -0.5, 2.5, 1.0];
        }
        assert!(spherize_frame_f32(
            &mut pixels,
            9,
            9,
            grade(3.0, [4.0, 4.0])
        ));
        for pixel in &pixels {
            assert!((pixel[0] - 4.0).abs() < 1.0e-5, "pixel {pixel:?}");
            assert!((pixel[1] + 0.5).abs() < 1.0e-5, "pixel {pixel:?}");
        }
    }

    #[test]
    fn the_effect_is_deterministic() {
        let applied = grade(3.0, [4.5, 4.0]);
        let mut first = frame(10, 10);
        let mut second = first.clone();
        assert!(spherize_frame_f32(&mut first, 10, 10, applied));
        assert!(spherize_frame_f32(&mut second, 10, 10, applied));
        assert_eq!(first, second);
    }

    #[test]
    fn frames_that_do_not_match_the_declared_size_fail() {
        let mut pixels = frame(4, 4);
        assert!(!spherize_frame_f32(
            &mut pixels,
            5,
            4,
            grade(2.0, [2.0, 2.0])
        ));
        assert!(!spherize_frame_f32(
            &mut pixels[..15],
            4,
            4,
            grade(2.0, [2.0, 2.0])
        ));
    }

    #[test]
    fn gpu_controls_carry_the_centre_and_the_radius() {
        let controls = grade(7.5, [12.0, -3.0]).gpu_controls();
        assert_eq!(controls, [12.0, -3.0, 7.5, 0.0]);
    }
}
