//! A tapered elliptical magnifier in straight-alpha working space.
//! Taper extends the two axes before applying one continuous squared falloff.
//! Pinning limits the inverse sample to the rim, including for negative height.

mod profile;

use crate::coverage::straight_rgba_from_premultiplied;
use profile::{Axis, Profile};

/// Smallest accepted ellipse radius, in pixels.
pub const BULGE_MIN_RADIUS_PIXELS: f32 = 0.0;
/// Largest accepted ellipse radius, in pixels.
pub const BULGE_MAX_RADIUS_PIXELS: f32 = 8_000.0;
/// Smallest accepted taper radius, in pixels.
pub const BULGE_MIN_TAPER_PIXELS: f32 = 0.0;
/// Largest accepted taper radius, in pixels.
pub const BULGE_MAX_TAPER_PIXELS: f32 = 8_000.0;
/// Smallest accepted height.
pub const BULGE_MIN_HEIGHT: f32 = -4.0;
/// Largest accepted height.
pub const BULGE_MAX_HEIGHT: f32 = 4.0;

const EPSILON: f32 = 1.0e-6;

/// Reason a [`BulgeGrade`] could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BulgeError {
    /// A radius, the taper radius or the height is outside its declared range.
    Range,
    /// A radius, the centre or the taper radius is not finite.
    NonFinite,
}

impl std::fmt::Display for BulgeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Range => formatter.write_str("bulge parameter outside its declared range"),
            Self::NonFinite => formatter.write_str("bulge parameter is not finite"),
        }
    }
}

impl std::error::Error for BulgeError {}

/// Authored bulge parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BulgeGrade {
    radius: [f32; 2],
    centre: [f32; 2],
    height: f32,
    taper_radius: f32,
    antialias: bool,
    pinned: bool,
}

impl BulgeGrade {
    /// Builds a grade, rejecting values outside the declared ranges.
    pub fn new(
        radius: [f32; 2],
        centre: [f32; 2],
        height: f32,
        taper_radius: f32,
        antialias: bool,
        pinned: bool,
    ) -> Result<Self, BulgeError> {
        for value in [
            radius[0],
            radius[1],
            centre[0],
            centre[1],
            height,
            taper_radius,
        ] {
            if !value.is_finite() {
                return Err(BulgeError::NonFinite);
            }
        }
        for value in radius {
            if !(BULGE_MIN_RADIUS_PIXELS..=BULGE_MAX_RADIUS_PIXELS).contains(&value) {
                return Err(BulgeError::Range);
            }
        }
        if !(BULGE_MIN_TAPER_PIXELS..=BULGE_MAX_TAPER_PIXELS).contains(&taper_radius) {
            return Err(BulgeError::Range);
        }
        if !(BULGE_MIN_HEIGHT..=BULGE_MAX_HEIGHT).contains(&height) {
            return Err(BulgeError::Range);
        }
        Ok(Self {
            radius,
            centre,
            height,
            taper_radius,
            antialias,
            pinned,
        })
    }

    /// Ellipse semi-axes, in pixels.
    pub fn radius(&self) -> [f32; 2] {
        self.radius
    }

    /// Ellipse centre, in pixels.
    pub fn centre(&self) -> [f32; 2] {
        self.centre
    }

    /// Authored height, in powers of two.
    pub fn height(&self) -> f32 {
        self.height
    }

    /// Fade-out distance beyond the rim, in pixels.
    pub fn taper_radius(&self) -> f32 {
        self.taper_radius
    }

    /// Whether sub-pixel averaging is enabled.
    pub fn antialias(&self) -> bool {
        self.antialias
    }

    /// Whether samples are pinned to the rim.
    pub fn pinned(&self) -> bool {
        self.pinned
    }

    /// Whether the grade leaves the frame untouched.
    pub const fn is_identity(&self) -> bool {
        self.height.abs() <= EPSILON
            || self.radius[0].abs() <= EPSILON
            || self.radius[1].abs() <= EPSILON
    }

    /// Filter one pixel of a straight-alpha snapshot using the frame kernel.
    pub fn apply(
        &self,
        frame: &[[f32; 4]],
        width: usize,
        height: usize,
        column: usize,
        row: usize,
    ) -> [f32; 4] {
        if self.is_identity() {
            return frame[row * width + column];
        }
        let image = Image::<false>::new(frame, width, height, *self);
        image.pixel(
            column,
            frame[row * width + column],
            image.profile.axes(1, row),
        )
    }

    /// Packs the grade for the GPU spatial uniforms.
    pub fn gpu_controls(&self) -> ([f32; 4], [f32; 4]) {
        (
            [
                self.centre[0],
                self.centre[1],
                self.radius[0],
                self.radius[1],
            ],
            [
                self.height,
                self.taper_radius,
                f32::from(u8::from(self.antialias)),
                f32::from(u8::from(self.pinned)),
            ],
        )
    }
}

// Add the signed centre and offset in Q24, just like the shader. A single
// f32 sum can round away small bilinear weights on large canvases.
#[derive(Clone, Copy)]
struct Origin(i64);

impl Origin {
    const UNIT: f32 = 16_777_216.;

    fn new(centre: f32) -> Self {
        // Leave one bit of headroom for the offset. Even before pinning
        // its magnitude is bounded by 2^32 grid units times a gain of 16.
        Self(((centre * Self::UNIT) as i64).clamp(i64::MIN / 2, i64::MAX / 2))
    }

    fn coordinate(self, offset: f32, limit: usize) -> (usize, usize, f32) {
        let q = (self.0 + (offset * Self::UNIT) as i64).max(0);
        let first = (q >> 24) as usize;
        if first >= limit {
            return (limit, limit, 0.);
        }
        (first, first + 1, (q & 0xff_ffff) as f32 / Self::UNIT)
    }
}

fn associated([r, g, b, a]: [f32; 4]) -> [f32; 4] {
    let a = a.clamp(0., 1.);
    [r * a, g * a, b * a, a]
}

struct Image<'a, const PREMULTIPLIED: bool> {
    data: &'a [[f32; 4]],
    width: usize,
    height: usize,
    centre: [Origin; 2],
    profile: Profile,
}

impl<'a, const PREMULTIPLIED: bool> Image<'a, PREMULTIPLIED> {
    fn new(data: &'a [[f32; 4]], width: usize, height: usize, grade: BulgeGrade) -> Self {
        Self {
            data,
            width,
            height,
            centre: grade.centre.map(Origin::new),
            profile: Profile::new(grade),
        }
    }

    fn sample(&self, offset: [f32; 2]) -> [f32; 4] {
        let (x0, x1, fx) = self.centre[0].coordinate(offset[0], self.width - 1);
        let (y0, y1, fy) = self.centre[1].coordinate(offset[1], self.height - 1);
        let load = |x: usize, y: usize| {
            let pixel = self.data[y * self.width + x];
            if PREMULTIPLIED {
                pixel
            } else {
                associated(pixel)
            }
        };
        let mix =
            |a: [f32; 4], b: [f32; 4], f: f32| std::array::from_fn(|i| a[i] * (1. - f) + b[i] * f);
        mix(
            mix(load(x0, y0), load(x1, y0), fx),
            mix(load(x0, y1), load(x1, y1), fx),
            fy,
        )
    }

    fn pixel(&self, column: usize, original: [f32; 4], ys: [Axis; 2]) -> [f32; 4] {
        let xs = self.profile.axes(0, column);
        if !self.profile.antialias {
            return self.profile.position(xs[0], ys[0]).map_or(original, |p| {
                straight_rgba_from_premultiplied(self.sample(p))
            });
        }
        let mut sum = [0.; 4];
        let mut active = false;
        for y in ys {
            for x in xs {
                let sample = if let Some(p) = self.profile.position(x, y) {
                    active = true;
                    self.sample(p)
                } else {
                    associated(original)
                };
                for c in 0..4 {
                    sum[c] += sample[c];
                }
            }
        }
        if active {
            straight_rgba_from_premultiplied(sum.map(|v| v * 0.25))
        } else {
            original
        }
    }
}

/// Applies the bulge to a whole frame, returning whether anything changed.
pub fn bulge_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: BulgeGrade,
) -> bool {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    apply_bulge_f32_controlled(pixels, width, height, grade, &mut checkpoint).unwrap_or(false)
}

pub(crate) fn apply_bulge_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: BulgeGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    if width == 0
        || height == 0
        || width.checked_mul(height) != Some(pixels.len())
        || grade.is_identity()
    {
        return Ok(false);
    }
    checkpoint()?;
    let profile = Profile::new(grade);
    let columns = profile.span(0, width);
    let rows = profile.span(1, height);
    if rows.is_empty() || columns.is_empty() {
        return Ok(true);
    }
    // Associate once per source texel. The destination still holds its
    // straight original for unaffected taps and for cancellation.
    let mut source = Vec::with_capacity(pixels.len());
    for chunk in pixels.chunks(65_536) {
        source.extend(chunk.iter().copied().map(associated));
        checkpoint()?;
    }
    let image = Image::<true>::new(&source, width, height, grade);
    // Give parallel workers up to a megapixel per band. Split unusually
    // wide rows separately to keep cancellation responsive on a single row.
    const BATCH: usize = 262_144;
    let row_count = (4 * BATCH / columns.len()).max(1);
    for start in (rows.start..rows.end).step_by(row_count) {
        let end = (start + row_count).min(rows.end);
        for left in (columns.start..columns.end).step_by(BATCH) {
            let right = (left + BATCH).min(columns.end);
            crate::parallel::for_each_row_band(pixels, width, start..end, |first, band| {
                for (i, line) in band.chunks_exact_mut(width).enumerate() {
                    let y = first + i;
                    let ys = image.profile.axes(1, y);
                    for (j, pixel) in line[left..right].iter_mut().enumerate() {
                        *pixel = image.pixel(left + j, *pixel, ys);
                    }
                }
            });
            checkpoint()?;
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORKING: [f32; 3] = [0.2126, 0.7152, 0.0722];

    fn grade(radius: [f32; 2], height: f32) -> BulgeGrade {
        BulgeGrade::new(radius, [4.0, 4.0], height, 0.0, false, false).expect("grade")
    }

    fn frame(width: usize, height: usize) -> Vec<[f32; 4]> {
        let mut pixels = vec![[0.0_f32; 4]; width * height];
        for row in 0..height {
            for column in 0..width {
                pixels[row * width + column] = [column as f32, row as f32, 1.0, 1.0];
            }
        }
        pixels
    }

    #[test]
    fn parameters_outside_the_declared_ranges_are_rejected() {
        assert_eq!(
            BulgeGrade::new([8_001.0, 10.0], [0.0, 0.0], 0.0, 0.0, false, false),
            Err(BulgeError::Range)
        );
        assert_eq!(
            BulgeGrade::new([10.0, 10.0], [0.0, 0.0], 4.5, 0.0, false, false),
            Err(BulgeError::Range)
        );
        assert_eq!(
            BulgeGrade::new([10.0, 10.0], [0.0, 0.0], 0.0, -1.0, false, false),
            Err(BulgeError::Range)
        );
        assert_eq!(
            BulgeGrade::new([f32::NAN, 10.0], [0.0, 0.0], 0.0, 0.0, false, false),
            Err(BulgeError::NonFinite)
        );
    }

    #[test]
    fn zero_height_is_the_identity() {
        assert!(grade([4.0, 4.0], 0.0).is_identity());
        let mut pixels = frame(9, 9);
        let original = pixels.clone();
        assert!(!bulge_frame_f32(&mut pixels, 9, 9, grade([4.0, 4.0], 0.0)));
        assert_eq!(pixels, original);
    }

    #[test]
    fn the_centre_pixel_keeps_its_value() {
        let pixels = frame(9, 9);
        let sampled = grade([3.0, 3.0], 2.0).apply(&pixels, 9, 9, 4, 4);
        assert_eq!(sampled, pixels[4 * 9 + 4]);
    }

    #[test]
    fn the_rim_and_beyond_are_untouched_without_a_taper() {
        let pixels = frame(11, 11);
        let bulge = grade([3.0, 3.0], 2.0);
        assert_eq!(bulge.apply(&pixels, 11, 11, 8, 5), pixels[5 * 11 + 8]);
        assert_eq!(bulge.apply(&pixels, 11, 11, 0, 0), pixels[0]);
    }

    #[test]
    fn magnifying_pulls_the_sample_towards_the_centre() {
        let pixels = frame(9, 9);
        let sampled = grade([4.0, 4.0], 1.0).apply(&pixels, 9, 9, 6, 4);
        // Positive height magnifies, so the sample sits closer to the centre
        // than the destination column does.
        assert!(sampled[0] > 4.0 && sampled[0] < 6.0, "sampled {sampled:?}");
    }

    #[test]
    fn minifying_pushes_the_sample_away_from_the_centre() {
        let pixels = frame(9, 9);
        let sampled = grade([4.0, 4.0], -1.0).apply(&pixels, 9, 9, 6, 4);
        assert!(sampled[0] > 6.0, "sampled {sampled:?}");
    }

    #[test]
    fn the_taper_extends_the_reach_beyond_the_rim() {
        let pixels = frame(11, 11);
        let plain = grade([3.0, 3.0], 2.0);
        let tapered =
            BulgeGrade::new([3.0, 3.0], [5.0, 5.0], 2.0, 3.0, false, false).expect("grade");
        assert_eq!(tapered.centre(), [5.0, 5.0]);
        // Two pixels outside the rim the taper still moves the sample.
        let plain_sample = plain.apply(&pixels, 11, 11, 10, 5);
        let tapered_sample = tapered.apply(&pixels, 11, 11, 10, 5);
        let untouched = pixels[5 * 11 + 10];
        assert_eq!(plain_sample, untouched);
        assert_ne!(tapered_sample, untouched);
    }

    #[test]
    fn pinning_keeps_samples_inside_the_ellipse() {
        let pixels = frame(13, 13);
        let unpinned =
            BulgeGrade::new([3.0, 3.0], [6.5, 6.5], -2.0, 0.0, false, false).expect("grade");
        let pinned =
            BulgeGrade::new([3.0, 3.0], [6.5, 6.5], -2.0, 0.0, false, true).expect("grade");
        // Just outside the rim in a diagonal direction, where an unpinned
        // minification samples the surrounding content.
        let free = unpinned.apply(&pixels, 13, 13, 9, 9);
        let held = pinned.apply(&pixels, 13, 13, 9, 9);
        assert_ne!(free, held, "free {free:?} held {held:?}");
        assert!(held[0] > 6.5 && held[0] <= 9.0, "held {held:?}");
    }

    #[test]
    fn antialias_averages_four_samples() {
        let pixels = frame(9, 9);
        let single =
            BulgeGrade::new([4.0, 4.0], [4.0, 4.0], 2.0, 0.0, false, false).expect("grade");
        let averaged =
            BulgeGrade::new([4.0, 4.0], [4.0, 4.0], 2.0, 0.0, true, false).expect("grade");
        let one = single.apply(&pixels, 9, 9, 5, 5);
        let four = averaged.apply(&pixels, 9, 9, 5, 5);
        assert_ne!(one, four);
        assert!(four[0] > 4.0 && four[0] < 5.0, "averaged {four:?}");
    }

    #[test]
    fn transparent_neighbours_do_not_stain_visible_pixels() {
        let mut pixels = frame(9, 9);
        for pixel in &mut pixels {
            pixel[3] = 0.0;
        }
        pixels[4 * 9 + 4] = [1.0, 0.5, 0.25, 1.0];
        let mut processed = pixels.clone();
        assert!(bulge_frame_f32(
            &mut processed,
            9,
            9,
            grade([4.0, 4.0], 1.0)
        ));
        let sampled = processed[4 * 9 + 5];
        // Coverage is partial, but the premultiplied sample keeps the visible
        // colour instead of darkening it towards the transparent neighbours.
        assert!(sampled[3] > 0.0 && sampled[3] < 1.0, "sampled {sampled:?}");
        assert!((sampled[0] - 1.0).abs() <= 1.0e-5, "sampled {sampled:?}");
        assert!((sampled[1] - 0.5).abs() <= 1.0e-5, "sampled {sampled:?}");
    }

    #[test]
    fn extended_range_values_are_not_clamped() {
        let mut pixels = frame(9, 9);
        pixels[4 * 9 + 4] = [2.5, -0.75, 1.25, 1.0];
        let sampled = grade([4.0, 4.0], 1.0).apply(&pixels, 9, 9, 4, 4);
        assert_eq!(sampled, pixels[4 * 9 + 4]);
        assert!(sampled[1] < 0.0);
    }

    #[test]
    fn frames_with_the_wrong_length_are_rejected() {
        let mut pixels = vec![[0.0_f32; 4]; 5];
        assert!(!bulge_frame_f32(&mut pixels, 4, 4, grade([2.0, 2.0], 1.0)));
    }

    #[test]
    fn the_frame_entry_point_is_deterministic() {
        let mut first = frame(9, 9);
        let mut second = frame(9, 9);
        assert!(bulge_frame_f32(&mut first, 9, 9, grade([4.0, 4.0], 1.5)));
        assert!(bulge_frame_f32(&mut second, 9, 9, grade([4.0, 4.0], 1.5)));
        assert_eq!(first, second);
    }

    #[test]
    fn the_taper_is_continuous_at_both_the_original_and_the_extended_rim() {
        let grade = BulgeGrade::new([8., 5.], [16., 3.], 2., 4., false, false).unwrap();
        let frame = frame(40, 7);
        let sample = |x| grade.apply(&frame, 40, 7, x, 3)[0];
        for x in 16..=30 {
            let d = (x as f64 - 16.) / 12.;
            let scale = 1. / (1. + 3. * (1. - d * d).max(0.).powi(2));
            let expected = 16. + (x as f64 - 16.) * scale;
            assert!((f64::from(sample(x)) - expected).abs() < 1e-5);
            if x > 16 {
                assert!(sample(x) > sample(x - 1));
            }
        }
        assert_eq!(sample(28), 28.);
        assert!(sample(24) < 24.);
    }

    #[test]
    fn pinning_limits_minified_samples_on_both_sides_of_the_rim() {
        let pixels = frame(65, 3);
        let grade = BulgeGrade::new([10., 2.], [32., 1.], -4., 0., false, true).unwrap();
        for x in 0..65 {
            let sample = grade.apply(&pixels, 65, 3, x, 1)[0];
            assert!((22. - 1e-5..=42. + 1e-5).contains(&sample));
        }
        // At a fifth of the radius, unrestricted inverse magnification
        // would already read beyond the rim.
        assert!((grade.apply(&pixels, 65, 3, 34, 1)[0] - 42.).abs() < 1e-5);
    }

    #[test]
    fn antialias_leaves_unaffected_impulses_and_hidden_colors_bit_exact() {
        let mut pixels = vec![[0.; 4]; 33 * 17];
        pixels[6] = [3., -1., 0., 1.];
        pixels[7] = [42., 0., 0., 0.];
        pixels[8 * 33 + 17] = [1., -2., 4., 1. / 65535.];
        let original = pixels.clone();
        let grade = BulgeGrade::new([5., 4.], [16., 8.], 2., 0., true, false).unwrap();
        assert!(bulge_frame_f32(&mut pixels, 33, 17, grade));
        assert_eq!(&pixels[..33], &original[..33]);
        let p = pixels[8 * 33 + 18];
        assert!(p[3] > 0. && p[3] < 1. / 65535.);
        assert_eq!(&p[..3], &[1., -2., 4.]);
        for (i, pixel) in pixels.iter().enumerate() {
            assert_eq!(*pixel, grade.apply(&original, 33, 17, i % 33, i / 33));
        }
    }

    #[test]
    fn cancellation_never_leaves_an_associated_snapshot_in_the_output() {
        let grade = BulgeGrade::new([2., 2.], [0., 0.], 1., 0., false, true).unwrap();
        let width = 262145;
        let input = [1., 0., -1., 0.25];
        for stop in [2, 7] {
            let mut pixels = vec![input; width];
            pixels[2] = [2., 1., 0., 1.];
            let held = grade.apply(&pixels, width, 1, width - 2, 0);
            assert!(held[0] > 1.99);
            let mut calls = 0;
            let result = apply_bulge_f32_controlled(&mut pixels, width, 1, grade, &mut || {
                calls += 1;
                if calls == stop {
                    Err("cancel")
                } else {
                    Ok(())
                }
            });
            assert_eq!(result, Err("cancel"));
            assert_eq!(pixels[width - 1], input);
            assert_eq!(pixels[width - 2], if stop == 2 { input } else { held });
        }
    }

    #[test]
    fn extreme_centres_and_subpixel_axes_keep_finite_clamped_coordinates() {
        let pixels = frame(11, 7);
        for centre in [[f32::MAX, -f32::MAX], [-1e30, 0.5], [1., 2.]] {
            for pinned in [false, true] {
                let grade = BulgeGrade::new([2e-6, 8000.], centre, -4., 0., true, pinned).unwrap();
                let mut output = pixels.clone();
                assert!(bulge_frame_f32(&mut output, 11, 7, grade));
                assert!(output.iter().flatten().all(|v| v.is_finite()));
                assert_eq!(
                    grade.gpu_words(11, 7).len() * 4,
                    BulgeGrade::gpu_upload_bytes(11, 7) as usize
                );
            }
        }
    }

    #[test]
    fn gpu_controls_carry_the_authored_parameters() {
        let bulge = BulgeGrade::new([3.0, 2.0], [1.5, 2.5], 1.25, 4.0, true, true).expect("grade");
        let (params, extra) = bulge.gpu_controls();
        assert_eq!(params, [1.5, 2.5, 3.0, 2.0]);
        assert_eq!(extra, [1.25, 4.0, 1.0, 1.0]);
        let _ = WORKING;
    }
}
