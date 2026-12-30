//! Offset (translate with wrap-around) effect kernel.
//!
//! The effect translates the frame by an authored pixel shift and wraps the
//! pixels that fall off one edge back onto the opposite edge. That makes the
//! result seamless for tiling workflows and keeps the operation exact: an
//! integer shift only moves existing samples, it never invents colour.
//!
//! Pure integer translations permute straight samples in place. Fractional
//! translations and dissolves work in associated scene-linear colour so that
//! transparent pixels cannot stain the opposite border. Resolve the phase once
//! per raster on the host, including the subpixel weights used by the shader.

use crate::coverage::straight_rgba_from_premultiplied;
use crate::straight_alpha::premultiply_rgba_controlled;

/// Author ceiling for the blend back to the original image, in percent.
pub const OFFSET_MAX_BLEND_PERCENT: f32 = 100.0;

/// Authoring range of one component of the relative centre shift.
pub const OFFSET_MAX_SHIFT_PIXELS: f32 = 1_000_000.0;

/// Errors raised when author values cannot describe an executable offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffsetError {
    /// The shift is not finite or is beyond the declared author range.
    Shift,
    /// The blend is not finite or is outside `[0, 1]`.
    Blend,
}

impl std::fmt::Display for OffsetError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Shift => write!(
                formatter,
                "offset shift must be finite and within +/-{OFFSET_MAX_SHIFT_PIXELS} pixels"
            ),
            Self::Blend => write!(formatter, "offset blend must be within [0, 1]"),
        }
    }
}

impl std::error::Error for OffsetError {}

/// Immutable offset description shared by the CPU kernel and the GPU pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OffsetGrade {
    reference_grid: Option<[u32; 2]>,
    shift: [f32; 2],
    blend_with_original: f32,
}

impl OffsetGrade {
    /// Builds a grade, rejecting values the effect contract cannot execute.
    ///
    /// # Errors
    ///
    /// Returns [`OffsetError::Shift`] when either shift component is not finite
    /// or is beyond [`OFFSET_MAX_SHIFT_PIXELS`], and [`OffsetError::Blend`] when
    /// the blend is not finite or is outside `[0, 1]`.
    pub fn new(shift: [f32; 2], blend_with_original: f32) -> Result<Self, OffsetError> {
        for component in shift {
            if !component.is_finite() || component.abs() > OFFSET_MAX_SHIFT_PIXELS {
                return Err(OffsetError::Shift);
            }
        }
        if !blend_with_original.is_finite() || !(0.0..=1.0).contains(&blend_with_original) {
            return Err(OffsetError::Blend);
        }
        Ok(Self { reference_grid: None, shift, blend_with_original })
    }

    /// The authored shift, in pixels.
    #[must_use]
    pub fn shift(self) -> [f32; 2] {
        self.shift
    }

    /// The blend back to the original image, in `[0, 1]`.
    #[must_use]
    pub fn blend_with_original(self) -> f32 {
        self.blend_with_original
    }

    pub(crate) fn with_reference_grid(mut self, grid: [u32; 2]) -> Result<Self, OffsetError> {
        if grid.contains(&0) {
            return Err(OffsetError::Shift);
        }
        self.reference_grid = Some(grid);
        Ok(self)
    }

    pub(crate) fn reference_grid(self) -> Option<[u32; 2]> {
        self.reference_grid
    }

    /// True only when the grade cannot change a pixel on any raster.
    #[must_use]
    pub fn is_identity(self) -> bool {
        self.blend_with_original == 1.
            || self.shift == [0.; 2]
            || self.reference_grid.is_some_and(|grid| {
                self.shift.into_iter().zip(grid).all(|(s, d)| f64::from(s) % f64::from(d) == 0.)
            })
    }

    /// Whether the grade can require interpolation or a dissolve on any
    /// target grid. A project-relative integer shift may still land between
    /// pixels on a proxy. False guarantees a permutation of straight samples.
    #[must_use]
    pub fn may_require_filtering(self) -> bool {
        !self.is_identity()
            && (self.reference_grid.is_some()
                || self.blend_with_original != 0.
                || self.shift.iter().any(|s| s.fract() != 0.))
    }

    /// Forward displacement in actual-grid pixels, for callers that need
    /// the geometric shift rather than the inverse filter footprint.
    #[must_use]
    pub fn wrapped_shift(self, width: usize, height: usize) -> (f64, f64) {
        let project = |axis: usize, length: usize| {
            let actual = length.max(1) as f64;
            let authored = self.reference_grid.map_or(actual, |g| f64::from(g[axis]));
            f64::from(self.shift[axis]).rem_euclid(authored) * actual / authored
        };
        (project(0, width), project(1, height))
    }

    /// Stable authored controls retained for operation identity.
    #[must_use]
    pub fn gpu_controls(self) -> [f32; 4] {
        [self.shift[0], self.shift[1], self.blend_with_original, 0.0]
    }

    /// Actual-grid source origin, blend, exact-copy flag and four weights.
    /// All texture coordinates are integers in the device shader.
    #[must_use]
    pub fn gpu_controls_for_grid(self, width: u32, height: u32) -> [[f32; 4]; 2] {
        let plan = self.projection(width.max(1) as usize, height.max(1) as usize);
        [
            [
                plan.origin[0] as f32,
                plan.origin[1] as f32,
                self.blend_with_original,
                if plan.is_copy() { 1. } else { 0. },
            ],
            plan.weights,
        ]
    }

    fn projection(self, width: usize, height: usize) -> Projection {
        if self.is_identity() {
            return Projection {
                origin: [0; 2],
                weights: [1., 0., 0., 0.],
                blend: 1.,
            };
        }
        let axis = |index: usize, len: usize| {
            if len == 1 {
                return (0, [1., 0.]);
            }
            let period = self.reference_grid.map_or(len as f64, |g| f64::from(g[index]));
            let shift = f64::from(self.shift[index]);
            let scaled = (shift.abs() % period) * len as f64;
            let whole = (scaled / period).floor() as usize;
            let remainder = scaled % period;
            // Compute both weights directly. Forming 1-f32(1-e) loses
            // narrow seams next to an uncovered pixel even at modest sizes.
            let fraction = (remainder / period) as f32;
            let complement = ((period - remainder) / period) as f32;
            if shift <= 0. {
                (whole, [complement, fraction])
            } else if remainder == 0. {
                ((len - whole) % len, [1., 0.])
            } else {
                (len - whole - 1, [fraction, complement])
            }
        };
        let (x, [l, r]) = axis(0, width);
        let (y, [t, b]) = axis(1, height);
        Projection {
            origin: [x, y],
            weights: [l * t, r * t, l * b, r * b],
            blend: self.blend_with_original,
        }
    }
}

#[derive(Clone, Copy)]
struct Projection {
    origin: [usize; 2],
    weights: [f32; 4],
    blend: f32,
}

impl Projection {
    fn is_copy(self) -> bool {
        self.weights[1..] == [0.; 3] && (self.origin == [0; 2] || self.blend == 0.)
    }

    #[inline]
    fn sample(
        self,
        top: &[[f32; 4]],
        bottom: &[[f32; 4]],
        x: usize,
        original: [f32; 4],
    ) -> [f32; 4] {
        let next = if x + 1 == top.len() { 0 } else { x + 1 };
        let [a, b, c, d] = self.weights;
        let mut result = [0.; 4];
        for channel in 0..4 {
            let filtered = top[x][channel] * a
                + top[next][channel] * b
                + bottom[x][channel] * c
                + bottom[next][channel] * d;
            result[channel] = filtered * (1. - self.blend) + original[channel] * self.blend;
        }
        straight_rgba_from_premultiplied(result)
    }
}

/// Applies the offset to one frame in place.
///
/// Returns `false` when the frame cannot be processed, which the caller reports
/// as an unsupported operation.
#[must_use]
pub fn offset_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: OffsetGrade,
) -> bool {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    apply_offset_f32_controlled(pixels, width, height, grade, &mut checkpoint).unwrap_or(false)
}

/// Applies the offset in place with an explicit cancellation checkpoint.
pub(crate) fn apply_offset_f32_controlled<E>(
    working: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: OffsetGrade,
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

    let frame = &mut working[..pixel_count];
    let plan = grade.projection(width, height);
    let [dx, dy] = plan.origin;
    let copy = plan.is_copy();
    if copy && [dx, dy] == [0, 0] {
        return Ok(true);
    }

    checkpoint()?;
    let mut source = Vec::new();
    if copy {
        if dy != 0 {
            frame.rotate_left(dy * width);
            checkpoint()?;
        }
        if dx == 0 {
            return Ok(true);
        }
    } else {
        if source.try_reserve_exact(pixel_count).is_err() {
            return Ok(false);
        }
        source.extend_from_slice(frame);
        premultiply_rgba_controlled(&mut source, checkpoint)?;
    }

    let stride = width * (4096 / width).max(1).min(height);
    crate::parallel::render_strides_controlled(
        frame,
        stride,
        crate::parallel::worker_count(height),
        |start, block| {
            for (offset, line) in block.chunks_exact_mut(width).enumerate() {
                if copy {
                    line.rotate_left(dx);
                    continue;
                }
                let y = start / width + offset;
                let top = (y + dy) % height;
                let bottom = (top + 1) % height;
                let top = &source[top * width..][..width];
                let bottom = &source[bottom * width..][..width];
                let original = &source[y * width..][..width];
                // Split at the wrap seam. The inner loop only advances
                // contiguous indices, with a single edge case for x+1.
                let (first, second) = line.split_at_mut(width - dx);
                for (i, p) in first.iter_mut().enumerate() {
                    *p = plan.sample(top, bottom, i + dx, original[i]);
                }
                for (i, p) in second.iter_mut().enumerate() {
                    *p = plan.sample(top, bottom, i, original[width - dx + i]);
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
    fn exact_permutation_preserves_hidden_colour_and_the_tail() {
        let mut pixels = frame(7, 5, 0);
        pixels[0] = [42., -9., 1., 0.];
        pixels[8] = [1.7, -0.9, 2.2, 1. / 65535.];
        pixels.push([99.; 4]);
        let before = pixels.clone();
        let grade = OffsetGrade::new([-999999., 999998.], 0.).unwrap();
        assert!(!grade.may_require_filtering());
        assert!(offset_frame_f32(&mut pixels, 7, 5, grade));
        for y in 0..5_i64 {
            for x in 0..7_i64 {
                let src = (y - 999998).rem_euclid(5) * 7 + (x + 999999).rem_euclid(7);
                assert_eq!(pixels[(y * 7 + x) as usize], before[src as usize]);
            }
        }
        assert_eq!(pixels[35], before[35]);
        let translated = pixels.clone();
        let cycle = OffsetGrade::new([21., -10.], 0.56).unwrap();
        assert!(offset_frame_f32(&mut pixels, 7, 5, cycle));
        assert_eq!(pixels, translated);
    }

    #[test]
    fn tiny_phase_and_nearly_full_blend_keep_faint_coverage() {
        let mut pixels = vec![[45., 1., 0., 0.]; 8192];
        pixels[8191] = [1.75, -0.5, 0.3, 1.];
        let shift = OffsetGrade::new([1e-8, 0.375], 0.).unwrap();
        assert!(offset_frame_f32(&mut pixels, 8192, 1, shift));
        assert!((pixels[0][3] - 1e-8).abs() < 1e-14);
        assert!((pixels[0][0] - 1.75).abs() < 1e-6);
        let blend = OffsetGrade::new([-1., 0.], 1. - f32::EPSILON).unwrap();
        let mut pair = [[0.; 4], [1.5, -0.5, 0., 1.]];
        assert!(offset_frame_f32(&mut pair, 2, 1, blend));
        assert_eq!(pair[0], [1.5, -0.5, 0., f32::EPSILON]);
    }

    #[test]
    fn fractional_wrap_matches_a_direct_f64_reference_across_both_seams() {
        let (w, h) = (13, 7);
        let mut source = frame(w, h, 0);
        for (i, p) in source.iter_mut().enumerate() {
            p[3] = [0., 1. / 65535., 0.2, 1.][i % 4];
            if p[3] == 0. {
                p[1] = 300.;
            }
        }
        for shift in [
            [1_000_000_f32 - 0.0625, -1_000_000. + 0.125],
            [-0.125, 2.625],
            [3., -4.],
        ] {
            let grade =
                OffsetGrade::new(shift, 0.375).unwrap().with_reference_grid([19, 11]).unwrap();
            let mut result = source.clone();
            assert!(offset_frame_f32(&mut result, w, h, grade));
            for (i, p) in result.iter().enumerate() {
                let u = (i % w) as f64 - f64::from(shift[0]) * w as f64 / 19.;
                let v = (i / w) as f64 - f64::from(shift[1]) * h as f64 / 11.;
                let mut sum = [0_f64; 4];
                let mut add = |value: [f32; 4], weight: f64| {
                    let alpha = f64::from(value[3]) * weight;
                    sum[3] += alpha;
                    for c in 0..3 {
                        sum[c] += f64::from(value[c]) * alpha;
                    }
                };
                add(source[i], 0.375);
                for y in [v.floor(), v.floor() + 1.] {
                    for x in [u.floor(), u.floor() + 1.] {
                        let j = (y as i64).rem_euclid(h as i64) as usize * w
                            + (x as i64).rem_euclid(w as i64) as usize;
                        add(
                            source[j],
                            0.625 * (1. - (x - u).abs()) * (1. - (y - v).abs()),
                        );
                    }
                }
                assert!((f64::from(p[3]) - sum[3]).abs() < 1e-6);
                for c in 0..3 {
                    let expected = if sum[3] > 0. { sum[c] / sum[3] } else { 0. };
                    assert!(
                        (f64::from(p[c]) - expected).abs() <= 1e-5,
                        "{i} {shift:?} {p:?} {sum:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn cancellation_while_associating_preserves_straight_input() {
        let mut pixels = vec![[0.7, 0.4, -0.1, 0.25]; 8192];
        let before = pixels.clone();
        let grade = OffsetGrade::new([-0.5, 2.], 0.).unwrap();
        let mut calls = 0;
        let result = apply_offset_f32_controlled(&mut pixels, 128, 64, grade, &mut || {
            calls += 1;
            if calls == 3 {
                Err("cancelled")
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err("cancelled"));
        assert_eq!(pixels, before);
    }

    fn frame(width: usize, height: usize, counter: usize) -> Vec<[f32; 4]> {
        (0..width * height)
            .map(|index| {
                let value = (index + counter) as f32 / 32.0;
                [value, value * 0.5, value * 0.25, 1.0]
            })
            .collect()
    }

    #[test]
    fn new_rejects_values_the_schema_cannot_author() {
        assert_eq!(
            OffsetGrade::new([f32::NAN, 0.0], 0.0),
            Err(OffsetError::Shift)
        );
        assert_eq!(
            OffsetGrade::new([0.0, OFFSET_MAX_SHIFT_PIXELS + 1.0], 0.0),
            Err(OffsetError::Shift)
        );
        assert_eq!(OffsetGrade::new([0.0, 0.0], 1.5), Err(OffsetError::Blend));
        assert_eq!(
            OffsetGrade::new([0.0, 0.0], f32::INFINITY),
            Err(OffsetError::Blend)
        );
    }

    #[test]
    fn a_zero_shift_is_the_identity() {
        let grade = OffsetGrade::new([0.0, 0.0], 0.0).expect("grade");
        assert!(grade.is_identity());
        let mut pixels = frame(4, 3, 0);
        let original = pixels.clone();
        assert!(offset_frame_f32(&mut pixels, 4, 3, grade));
        assert_eq!(pixels, original);
    }

    #[test]
    fn a_full_blend_is_the_identity() {
        let grade = OffsetGrade::new([3.0, 2.0], 1.0).expect("grade");
        assert!(grade.is_identity());
        let mut pixels = frame(4, 3, 0);
        let original = pixels.clone();
        assert!(offset_frame_f32(&mut pixels, 4, 3, grade));
        assert_eq!(pixels, original);
    }

    #[test]
    fn an_integer_shift_moves_samples_and_wraps_the_seam() {
        // One distinct pixel per position: the wrapped shift must permutation-map
        // those exact samples, never interpolate.
        let width = 4;
        let height = 3;
        let mut pixels: Vec<[f32; 4]> =
            (0..width * height).map(|index| [index as f32, 0.0, 0.0, 1.0]).collect();
        let original = pixels.clone();
        let grade = OffsetGrade::new([1.0, 0.0], 0.0).expect("grade");
        assert!(offset_frame_f32(&mut pixels, width, height, grade));
        for row in 0..height {
            for column in 0..width {
                let expected = original[row * width + (column + width - 1) % width];
                assert_eq!(pixels[row * width + column], expected, "at {column},{row}");
            }
        }
    }

    #[test]
    fn a_vertical_shift_wraps_onto_the_opposite_edge() {
        let width = 3;
        let height = 4;
        let mut pixels: Vec<[f32; 4]> =
            (0..width * height).map(|index| [0.0, index as f32, 0.0, 1.0]).collect();
        let original = pixels.clone();
        let grade = OffsetGrade::new([0.0, 2.0], 0.0).expect("grade");
        assert!(offset_frame_f32(&mut pixels, width, height, grade));
        for row in 0..height {
            for column in 0..width {
                let expected = original[((row + height - 2) % height) * width + column];
                assert_eq!(pixels[row * width + column], expected, "at {column},{row}");
            }
        }
    }

    #[test]
    fn a_fractional_shift_interpolates_between_neighbours() {
        let mut pixels = vec![[0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0, 1.0]];
        let grade = OffsetGrade::new([0.5, 0.0], 0.0).expect("grade");
        assert!(offset_frame_f32(&mut pixels, 2, 1, grade));
        // Column 0 samples the wrapped neighbour at 1.5 (half of both pixels).
        assert!((pixels[0][0] - 0.5).abs() < 1.0e-6, "{:?}", pixels[0]);
        assert!((pixels[1][0] - 0.5).abs() < 1.0e-6, "{:?}", pixels[1]);
    }

    #[test]
    fn the_blend_keeps_the_requested_share_of_the_original() {
        let width = 2;
        let mut pixels = vec![[0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0, 1.0]];
        let original = pixels.clone();
        let grade = OffsetGrade::new([1.0, 0.0], 0.25).expect("grade");
        assert!(offset_frame_f32(&mut pixels, width, 1, grade));
        for (index, pixel) in pixels.iter().enumerate() {
            let kept = original[index];
            let shifted = original[(index + 1) % width];
            for channel in 0..3 {
                let expected = kept[channel] * 0.25 + shifted[channel] * 0.75;
                assert!(
                    (pixel[channel] - expected).abs() < 1.0e-6,
                    "{pixel:?} vs {expected}"
                );
            }
        }
    }

    #[test]
    fn transparent_neighbours_do_not_pull_the_visible_colour_down() {
        // Premultiplied sampling keeps the covered pixel's colour: the empty
        // neighbour contributes zero coverage and zero colour.
        let mut pixels = vec![[0.4, 0.2, 0.1, 0.5], [0.0, 0.0, 0.0, 0.0]];
        let grade = OffsetGrade::new([1.0, 0.0], 0.0).expect("grade");
        assert!(offset_frame_f32(&mut pixels, 2, 1, grade));
        assert!((pixels[1][0] - 0.4).abs() < 1.0e-5, "{:?}", pixels[1]);
        assert!((pixels[1][3] - 0.5).abs() < 1.0e-5, "{:?}", pixels[1]);
        assert_eq!(pixels[0], [0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn extended_range_values_are_not_clamped() {
        let mut pixels = vec![[1.75, -0.5, 0.25, 1.0], [0.0, 0.0, 0.0, 1.0]];
        let grade = OffsetGrade::new([1.0, 0.0], 0.0).expect("grade");
        assert!(offset_frame_f32(&mut pixels, 2, 1, grade));
        assert!((pixels[1][0] - 1.75).abs() < 1.0e-6, "{:?}", pixels[1]);
        assert!((pixels[1][1] + 0.5).abs() < 1.0e-6, "{:?}", pixels[1]);
    }

    #[test]
    fn the_shift_wraps_before_it_is_sampled() {
        let grade = OffsetGrade::new([-1.0, 5.0], 0.0).expect("grade");
        let (x, y) = grade.wrapped_shift(4, 3);
        assert!((x - 3.0).abs() < 1.0e-9);
        assert!((y - 2.0).abs() < 1.0e-9);
    }

    #[test]
    fn the_gpu_controls_carry_the_shift_and_the_blend() {
        let grade = OffsetGrade::new([12.0, -4.0], 0.4).expect("grade");
        assert_eq!(grade.gpu_controls(), [12.0, -4.0, 0.4, 0.0]);
    }

    #[test]
    fn a_frame_that_is_too_small_is_reported_as_unsupported() {
        let grade = OffsetGrade::new([1.0, 0.0], 0.0).expect("grade");
        let mut pixels = vec![[0.0, 0.0, 0.0, 1.0]; 3];
        assert!(!offset_frame_f32(&mut pixels, 2, 2, grade));
    }
}
