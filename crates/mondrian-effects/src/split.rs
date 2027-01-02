//! Split a frame along an authored line. New instances move two disjoint
//! halves away from the line and expose the layers beneath. Unversioned
//! projects retain the original hard seam and edge-clamped sampling.
//!
//! Both paths use a shared scanline table: the host resolves the exact side
//! of a line and the coverage of any partially exposed pixels. A shader
//! never needs to recompute the sign of a nearly cancelling dot product.

mod projection;

#[cfg(test)]
use crate::resample::sample_bilinear_clamped;
use crate::straight_alpha::premultiply_rgba_controlled;

/// Largest split the author surface can express, in pixels.
pub const SPLIT_MAX_PIXELS: f32 = 250.0;
/// Smallest split, in pixels.
pub const SPLIT_MIN_PIXELS: f32 = 0.0;
/// Largest absolute coordinate the author surface accepts for either point.
pub const SPLIT_MAX_COORDINATE: f32 = 1_000_000.0;

const AMOUNT_EPSILON: f32 = 1.0e-6;

/// Failures raised when validating a split grade.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitError {
    /// The split amount is not finite or lies outside the declared range.
    Amount,
    /// One of the two line points is not finite or lies outside the declared range.
    Point,
}

impl std::fmt::Display for SplitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Amount => formatter.write_str("split amount is outside the declared range"),
            Self::Point => formatter.write_str("split line point is outside the declared range"),
        }
    }
}

impl std::error::Error for SplitError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Geometry {
    Legacy,
    Actual,
    Project([u32; 2]),
}

/// A validated split grade.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplitGrade {
    point_a: [f32; 2],
    point_b: [f32; 2],
    split_pixels: f32,
    geometry: Geometry,
}

impl SplitGrade {
    /// Creates the original hard-seam split for existing callers. To expose
    /// the background through the gap, use [`Self::opening`].
    pub fn new(
        point_a: [f32; 2],
        point_b: [f32; 2],
        split_pixels: f32,
    ) -> Result<Self, SplitError> {
        for point in [point_a, point_b] {
            for coordinate in point {
                if !coordinate.is_finite() || coordinate.abs() > SPLIT_MAX_COORDINATE {
                    return Err(SplitError::Point);
                }
            }
        }
        if !split_pixels.is_finite()
            || !(SPLIT_MIN_PIXELS..=SPLIT_MAX_PIXELS).contains(&split_pixels)
        {
            return Err(SplitError::Amount);
        }
        Ok(Self {
            point_a,
            point_b,
            split_pixels,
            geometry: Geometry::Legacy,
        })
    }

    /// Separate the two sides by the given number of actual-grid pixels.
    pub fn opening(
        point_a: [f32; 2],
        point_b: [f32; 2],
        split_pixels: f32,
    ) -> Result<Self, SplitError> {
        let mut grade = Self::new(point_a, point_b, split_pixels)?;
        grade.geometry = Geometry::Actual;
        Ok(grade)
    }

    pub(crate) fn geometry(self) -> Geometry {
        self.geometry
    }

    pub(crate) fn with_reference_grid(mut self, grid: [u32; 2]) -> Result<Self, SplitError> {
        if grid.contains(&0) {
            return Err(SplitError::Point);
        }
        self.geometry = Geometry::Project(grid);
        Ok(self)
    }

    /// First point of the split line.
    #[must_use]
    pub fn point_a(&self) -> [f32; 2] {
        self.point_a
    }

    /// Second point of the split line.
    #[must_use]
    pub fn point_b(&self) -> [f32; 2] {
        self.point_b
    }

    /// Split amount in pixels.
    #[must_use]
    pub fn split_pixels(&self) -> f32 {
        self.split_pixels
    }

    /// Whether the grade leaves the frame untouched.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        let limit = if self.geometry == Geometry::Legacy {
            AMOUNT_EPSILON
        } else {
            0.
        };
        self.split_pixels <= limit || self.unit_normal().is_none()
    }

    /// Unit normal of the split line, or `None` for a degenerate line.
    #[must_use]
    fn unit_normal(&self) -> Option<[f64; 2]> {
        let delta_x = f64::from(self.point_b[0]) - f64::from(self.point_a[0]);
        let delta_y = f64::from(self.point_b[1]) - f64::from(self.point_a[1]);
        let length = delta_x.hypot(delta_y);
        let threshold = if self.geometry == Geometry::Legacy {
            f64::from(AMOUNT_EPSILON)
        } else {
            0.
        };
        if !length.is_finite() || length <= threshold {
            return None;
        }
        Some([-delta_y / length, delta_x / length])
    }

    /// Author controls retained for stable operation identity. GPU sampling
    /// uses [`Self::projection_packet`].
    #[must_use]
    pub fn gpu_controls(&self) -> ([f32; 4], [f32; 4]) {
        (
            [
                self.point_a[0],
                self.point_a[1],
                self.point_b[0],
                self.point_b[1],
            ],
            [self.split_pixels, 0.0, 0.0, 0.0],
        )
    }
}

/// Applies a split grade to a whole straight-alpha frame. Returns false
/// if the geometry is invalid or no operation was necessary.
pub fn split_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: SplitGrade,
) -> bool {
    if grade.is_identity() {
        return false;
    }
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    apply_split_f32_controlled(pixels, width, height, grade, &mut checkpoint).unwrap_or(false)
}

/// Applies a split grade to a frame slice with checkpointing.
pub(crate) fn apply_split_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: SplitGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(expected) = width.checked_mul(height) else {
        return Ok(false);
    };
    if width == 0 || height == 0 || expected != pixels.len() {
        return Ok(false);
    }
    if grade.is_identity() {
        return Ok(true);
    }
    let (Ok(w), Ok(h)) = (u32::try_from(width), u32::try_from(height)) else {
        return Ok(false);
    };
    checkpoint()?;
    let Some(packet) = grade.projection_packet(w, h) else {
        return Ok(false);
    };
    checkpoint()?;
    let mut source = Vec::new();
    if source.try_reserve_exact(expected).is_err() {
        return Ok(false);
    }
    source.extend_from_slice(pixels);
    premultiply_rgba_controlled(&mut source, checkpoint)?;
    let stride = width * (4096 / width).max(1).min(height);
    crate::parallel::render_strides_controlled(
        pixels,
        stride,
        crate::parallel::worker_count(height),
        |start, block| {
            for (i, row) in block.chunks_exact_mut(width).enumerate() {
                let y = start / width + i;
                for (x, pixel) in row.iter_mut().enumerate() {
                    *pixel = projection::resolve(&packet, &source, [width, height], [x, y]);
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

    fn frame(width: usize, height: usize) -> Vec<[f32; 4]> {
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; width * height];
        for row in 0..height {
            for column in 0..width {
                let value = 0.1 * (column + row) as f32;
                pixels[row * width + column] = [value, 1.0 - value * 0.5, value * 0.25, 1.0];
            }
        }
        pixels
    }

    fn assert_pixel_close(actual: [f32; 4], expected: [f32; 4], tolerance: f32) {
        for channel in 0..4 {
            assert!(
                (actual[channel] - expected[channel]).abs() <= tolerance,
                "channel {channel}: {actual:?} vs {expected:?}"
            );
        }
    }

    #[test]
    fn opening_exposes_the_background_and_preserves_low_coverage_colours() {
        let colour = [3.5, -0.7, 0.4, 1. / 65535.];
        let mut pixels = vec![colour; 9 * 9];
        let grade = SplitGrade::opening([0., 4.], [8., 4.], 2.).unwrap();
        assert!(split_frame_f32(&mut pixels, 9, 9, grade));
        assert_eq!(pixels[4 * 9 + 4], [0.; 4]);
        for y in [3, 5] {
            assert_pixel_close(pixels[y * 9 + 4], [3.5, -0.7, 0.4, 0.5 / 65535.], 1e-6);
            assert!((pixels[y * 9 + 4][3] - 0.5 / 65535.).abs() < 1e-10);
        }
        let huge = SplitGrade::opening([0., 4.], [8., 4.], 250.).unwrap();
        assert!(split_frame_f32(&mut pixels, 9, 9, huge));
        assert_eq!(pixels, vec![[0.; 4]; 9 * 9]);
    }

    fn clipped_area(x: f64, y: f64, normal: [f64; 2], side: f64, half: f64) -> f64 {
        let square = [[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]];
        let d = |p: [f64; 2]| side * ((x + p[0]) * normal[0] + (y + p[1]) * normal[1]) - half;
        let mut polygon = Vec::new();
        for i in 0..4 {
            let a = square[i];
            let b = square[(i + 1) % 4];
            if d(a) >= 0. {
                polygon.push(a);
            }
            if (d(a) >= 0.) != (d(b) >= 0.) {
                let t = d(a) / (d(a) - d(b));
                polygon.push([a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])]);
            }
        }
        let mut area = 0.;
        for i in 0..polygon.len() {
            let [a, b] = polygon[i];
            let [c, d] = polygon[(i + 1) % polygon.len()];
            area += a * d - b * c;
        }
        0.5 * f64::abs(area)
    }

    #[test]
    fn antialiased_opening_agrees_with_independent_pixel_square_clipping() {
        let a = [10.125, 8.25];
        for b in [
            [18.625, 8.25],
            [10.125, 13.],
            [16.125, 14.25],
            [2., 11.],
            [7., 0.5],
        ] {
            for amount in [0.25, 1.625, 3.25] {
                let grade = SplitGrade::opening(a, b, amount).unwrap();
                let mut pixels = vec![[1.5, -0.2, 0.3, 1.]; 21 * 17];
                let mut reversed = pixels.clone();
                assert!(split_frame_f32(&mut pixels, 21, 17, grade));
                assert!(split_frame_f32(
                    &mut reversed,
                    21,
                    17,
                    SplitGrade::opening(b, a, amount).unwrap()
                ));
                let angle = f64::from(b[1] - a[1]).atan2(f64::from(b[0] - a[0]));
                let normal = [-angle.sin(), angle.cos()];
                for y in 3..14 {
                    for x in 3..18 {
                        let area = |side| {
                            clipped_area(
                                x as f64 - f64::from(a[0]),
                                y as f64 - f64::from(a[1]),
                                normal,
                                side,
                                f64::from(amount) * 0.5,
                            )
                        };
                        let index = y * 21 + x;
                        assert!(
                            (f64::from(pixels[index][3]) - area(1.) - area(-1.)).abs() <= 1e-6,
                            "{b:?} {amount} at ({x},{y}) {:?} expected {}",
                            pixels[index],
                            area(1.) + area(-1.)
                        );
                        assert_pixel_close(pixels[index], reversed[index], 2e-6);
                    }
                }
            }
        }
    }

    #[test]
    fn opening_avoids_repeated_borders_and_preserves_an_exact_seam_decision() {
        let mut pixels = vec![[1., -0.25, 2., 1.]; 25];
        let grade = SplitGrade::opening([0., -4.], [8., -4.], 3.).unwrap();
        assert!(split_frame_f32(&mut pixels, 5, 5, grade));
        assert_eq!(pixels[0], [0.; 4]);
        assert_eq!(pixels[5], [1., -0.25, 2., 0.5]);
        let legacy = SplitGrade::new([-1_000_000.; 2], [1_000_000.; 2], 2.).unwrap();
        let mut values = frame(9, 9);
        values[4 * 9 + 5] = [0., 1., 0., 1.];
        values[3 * 9 + 5] = [0., 1., 0., 1.];
        assert!(split_frame_f32(&mut values, 9, 9, legacy));
        assert!(values[4 * 9 + 4][0] < 0.4);
    }

    #[test]
    fn opening_cancels_before_mutating_the_straight_source() {
        let mut pixels = vec![[2., 0.5, 0.1, 0.25]; 128 * 64];
        let original = pixels.clone();
        let grade = SplitGrade::opening([0., 30.], [120., 44.], 4.).unwrap();
        let mut calls = 0;
        let result = apply_split_f32_controlled(&mut pixels, 128, 64, grade, &mut || {
            calls += 1;
            if calls == 4 {
                Err("cancelled")
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err("cancelled"));
        assert_eq!(pixels, original);
    }

    #[test]
    fn rejects_author_values_outside_the_declared_ranges() {
        assert_eq!(
            SplitGrade::new([0.0, 0.0], [10.0, 0.0], 251.0),
            Err(SplitError::Amount)
        );
        assert_eq!(
            SplitGrade::new([0.0, 0.0], [10.0, 0.0], -1.0),
            Err(SplitError::Amount)
        );
        assert_eq!(
            SplitGrade::new([0.0, 0.0], [f32::INFINITY, 0.0], 1.0),
            Err(SplitError::Point)
        );
        assert_eq!(
            SplitGrade::new([0.0, 0.0], [SPLIT_MAX_COORDINATE * 2.0, 0.0], 1.0),
            Err(SplitError::Point)
        );
        assert!(SplitGrade::new([0.0, 0.0], [10.0, 0.0], 250.0).is_ok());
    }

    #[test]
    fn zero_amount_and_degenerate_lines_are_identity() {
        assert!(SplitGrade::new([0.0, 0.0], [10.0, 10.0], 0.0).expect("grade").is_identity());
        assert!(SplitGrade::new([4.0, 4.0], [4.0, 4.0], 20.0).expect("grade").is_identity());
        let mut pixels = frame(6, 5);
        let original = pixels.clone();
        assert!(!split_frame_f32(
            &mut pixels,
            6,
            5,
            SplitGrade::new([0.0, 0.0], [10.0, 10.0], 0.0).expect("grade")
        ));
        assert_eq!(pixels, original);
    }

    #[test]
    fn the_normal_is_perpendicular_to_the_line() {
        let normal = SplitGrade::new([0.0, 0.0], [10.0, 0.0], 4.0)
            .expect("grade")
            .unit_normal()
            .expect("normal");
        assert!(normal[0].abs() <= 1.0e-12);
        assert!((normal[1] - 1.0).abs() <= 1.0e-12);
        let diagonal = SplitGrade::new([0.0, 0.0], [3.0, 4.0], 4.0)
            .expect("grade")
            .unit_normal()
            .expect("normal");
        assert!((diagonal[0] - -0.8).abs() <= 1.0e-12);
        assert!((diagonal[1] - 0.6).abs() <= 1.0e-12);
    }

    #[test]
    fn the_axis_belongs_to_the_positive_half() {
        let grade = SplitGrade::new([0.0, 4.0], [9.0, 4.0], 2.0).expect("grade");
        let mut pixels = frame(9, 9);
        let original = pixels.clone();
        assert!(split_frame_f32(&mut pixels, 9, 9, grade));
        // The line runs to the right, so its normal points down; the axis pixel is
        // on the positive side and slides with that half, one pixel up.
        for column in 0..9 {
            assert_pixel_close(pixels[4 * 9 + column], original[3 * 9 + column], 1.0e-6);
        }
    }

    #[test]
    fn a_vertical_split_moves_the_halves_apart() {
        let grade = SplitGrade::new([0.0, 4.0], [8.0, 4.0], 2.0).expect("grade");
        let mut pixels = frame(9, 9);
        let original = pixels.clone();
        assert!(split_frame_f32(&mut pixels, 9, 9, grade));
        // Above the line the content slides down by one pixel, below it slides up.
        assert_pixel_close(pixels[2 * 9 + 4], original[3 * 9 + 4], 1.0e-6);
        assert_pixel_close(pixels[6 * 9 + 4], original[5 * 9 + 4], 1.0e-6);
    }

    #[test]
    fn a_horizontal_split_moves_the_halves_apart() {
        let grade = SplitGrade::new([4.0, 0.0], [4.0, 8.0], 2.0).expect("grade");
        let mut pixels = frame(9, 9);
        let original = pixels.clone();
        assert!(split_frame_f32(&mut pixels, 9, 9, grade));
        // The line runs downwards, so its normal points to the left.
        assert_pixel_close(pixels[4 * 9 + 2], original[4 * 9 + 3], 1.0e-6);
        assert_pixel_close(pixels[4 * 9 + 6], original[4 * 9 + 5], 1.0e-6);
    }

    #[test]
    fn a_fractional_amount_interpolates_between_neighbours() {
        let grade = SplitGrade::new([0.0, 4.0], [8.0, 4.0], 1.0).expect("grade");
        let mut pixels = frame(9, 9);
        let original = pixels.clone();
        assert!(split_frame_f32(&mut pixels, 9, 9, grade));
        let halfway = [
            (original[3 * 9 + 4][0] + original[4 * 9 + 4][0]) * 0.5,
            (original[3 * 9 + 4][1] + original[4 * 9 + 4][1]) * 0.5,
            (original[3 * 9 + 4][2] + original[4 * 9 + 4][2]) * 0.5,
            1.0,
        ];
        assert_pixel_close(pixels[3 * 9 + 4], halfway, 1.0e-5);
    }

    #[test]
    fn the_split_never_reads_a_neighbour_through_a_transparent_pixel() {
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 0.0]; 7 * 7];
        for row in 0..7 {
            for column in 0..7 {
                if row != 3 {
                    pixels[row * 7 + column] = [0.9, 0.2, 0.1, 1.0];
                }
            }
        }
        let grade = SplitGrade::new([0.0, 5.0], [6.0, 5.0], 2.0).expect("grade");
        assert!(split_frame_f32(&mut pixels, 7, 7, grade));
        for (index, pixel) in pixels.iter().enumerate() {
            if pixel[3] > 0.0 {
                assert!(
                    pixel[0] <= 0.9 + 1.0e-6,
                    "pixel {index} brightened through a transparent neighbour: {pixel:?}"
                );
            }
        }
    }

    #[test]
    fn extended_range_values_are_not_clamped() {
        let mut pixels = vec![[4.0_f32, -2.0, 0.5, 1.0]; 8 * 8];
        let grade = SplitGrade::new([0.0, 0.0], [7.0, 0.0], 3.0).expect("grade");
        assert!(split_frame_f32(&mut pixels, 8, 8, grade));
        for pixel in &pixels {
            assert!((pixel[0] - 4.0).abs() <= 1.0e-5);
            assert!((pixel[1] + 2.0).abs() <= 1.0e-5);
        }
    }

    #[test]
    fn the_controlled_entry_point_matches_the_whole_frame_entry_point() {
        let grade = SplitGrade::new([1.0, 2.0], [7.0, 6.0], 3.0).expect("grade");
        let mut direct = frame(9, 8);
        assert!(split_frame_f32(&mut direct, 9, 8, grade));
        let mut controlled = frame(9, 8);
        let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
        assert!(
            apply_split_f32_controlled(&mut controlled, 9, 8, grade, &mut checkpoint)
                .expect("controlled split")
        );
        assert_eq!(direct, controlled);
    }

    #[test]
    fn mismatched_geometry_is_ignored() {
        let grade = SplitGrade::new([0.0, 0.0], [7.0, 0.0], 2.0).expect("grade");
        let mut pixels = vec![[0.5_f32, 0.5, 0.5, 1.0]; 20];
        let original = pixels.clone();
        assert!(!split_frame_f32(&mut pixels, 3, 3, grade));
        assert_eq!(pixels, original);
        assert!(!split_frame_f32(&mut pixels, 0, 0, grade));
    }

    #[test]
    fn the_mapping_is_deterministic() {
        let grade = SplitGrade::new([2.0, 1.0], [5.0, 8.0], 4.0).expect("grade");
        let mut first = frame(9, 9);
        let mut second = frame(9, 9);
        assert!(split_frame_f32(&mut first, 9, 9, grade));
        assert!(split_frame_f32(&mut second, 9, 9, grade));
        assert_eq!(first, second);
    }

    #[test]
    fn gpu_controls_carry_the_line_and_the_amount() {
        let grade = SplitGrade::new([1.5, 2.25], [7.0, 6.5], 12.0).expect("grade");
        let (params, extra) = grade.gpu_controls();
        assert_eq!(params, [1.5, 2.25, 7.0, 6.5]);
        assert_eq!(extra, [12.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn a_diagonal_line_splits_both_axes() {
        let grade = SplitGrade::new([0.0, 0.0], [8.0, 8.0], 2.0).expect("grade");
        let mut pixels = frame(9, 9);
        let original = pixels.clone();
        assert!(split_frame_f32(&mut pixels, 9, 9, grade));
        // The normal of a 45 degree line is (-1/sqrt2, 1/sqrt2); a pixel one step
        // below the diagonal therefore samples about 0.71 px up and left.
        let expected = sample_bilinear_clamped(
            &original,
            9,
            9,
            4.0 + std::f64::consts::FRAC_1_SQRT_2,
            4.0 - std::f64::consts::FRAC_1_SQRT_2,
        );
        assert_pixel_close(pixels[4 * 9 + 4], expected, 1.0e-6);
    }
}
