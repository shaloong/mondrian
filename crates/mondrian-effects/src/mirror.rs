//! Mirror reflection across an authored axis (TRF-05 in the effect list).
//!
//! The effect reflects the frame across a line that passes through the authored
//! centre at the authored angle: everything on the positive side of the axis is
//! kept as it is, and the opposite half is filled with the reflected picture.
//!
//! Angles increase clockwise on screen. A horizontal axis reflects the lower
//! half upwards. Rotating the axis by half a turn exchanges the two sides.
//! A reference grid keeps the line and its reflection stable in previews.
//! Integral samples are copied verbatim, while fractional samples interpolate
//! colour and coverage together in the associated domain.

mod projection;
use projection::{Projection, FRACTION, UNIT};

/// Largest magnitude accepted for the authored axis angle, in degrees.
pub const MIRROR_MAX_ANGLE_DEGREES: f32 = 360_000.0;

/// Largest magnitude accepted for an authored centre coordinate, in pixels.
pub const MIRROR_MAX_CENTRE_PIXELS: f32 = 1_000_000.0;

/// Errors raised when author values cannot describe an executable mirror.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirrorError {
    /// The angle is not finite or exceeds the accepted magnitude.
    Angle,
    /// The centre is not a finite point within the accepted magnitude.
    Centre,
}

impl std::fmt::Display for MirrorError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Angle => write!(
                formatter,
                "mirror angle must be finite and within +/-{MIRROR_MAX_ANGLE_DEGREES} degrees"
            ),
            Self::Centre => write!(
                formatter,
                "mirror centre must be a finite point within +/-{MIRROR_MAX_CENTRE_PIXELS} pixels"
            ),
        }
    }
}

impl std::error::Error for MirrorError {}

/// A resolved mirror: the axis centre and its direction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MirrorGrade {
    angle_degrees: f32,
    centre: [f32; 2],
    reference_grid: Option<[u32; 2]>,
}

impl MirrorGrade {
    /// Builds a grade, rejecting state the declared ranges cannot express.
    pub fn new(angle_degrees: f32, centre: [f32; 2]) -> Result<Self, MirrorError> {
        if !angle_degrees.is_finite() || angle_degrees.abs() > MIRROR_MAX_ANGLE_DEGREES {
            return Err(MirrorError::Angle);
        }
        if !centre[0].is_finite()
            || !centre[1].is_finite()
            || centre[0].abs() > MIRROR_MAX_CENTRE_PIXELS
            || centre[1].abs() > MIRROR_MAX_CENTRE_PIXELS
        {
            return Err(MirrorError::Centre);
        }
        Ok(Self { angle_degrees, centre, reference_grid: None })
    }

    pub(crate) fn with_reference_grid(mut self, grid: [u32; 2]) -> Result<Self, MirrorError> {
        if grid.contains(&0) {
            return Err(MirrorError::Centre);
        }
        self.reference_grid = Some(grid);
        Ok(self)
    }

    pub(crate) fn reference_grid(self) -> Option<[u32; 2]> {
        self.reference_grid
    }

    /// Axis-aligned mirrors only read pixels on or beyond the current line
    /// in traversal order. Oblique mirrors need an immutable source plane.
    pub const fn is_axis_aligned(&self) -> bool {
        self.angle_degrees % 90. == 0.
    }

    /// Direction of the mirror axis, in degrees.
    pub fn angle_degrees(&self) -> f32 {
        self.angle_degrees
    }

    /// Point the mirror axis passes through, in frame pixels.
    pub fn centre(&self) -> [f32; 2] {
        self.centre
    }

    /// Unit normal of the mirror axis: pixels with a non-negative signed
    /// distance to the axis keep their own colour.
    pub fn axis_normal(&self) -> [f64; 2] {
        match self.angle_degrees % 360. {
            0. => [0., 1.],
            90. | -270. => [-1., 0.],
            180. | -180. => [0., -1.],
            270. | -90. => [1., 0.],
            angle => {
                let (sin, cos) = f64::from(angle).to_radians().sin_cos();
                [-sin, cos]
            }
        }
    }

    /// Authored controls for tools. The projected GPU pass uses [`Self::gpu_words`].
    pub fn gpu_controls(&self) -> [f32; 4] {
        [self.centre[0], self.centre[1], self.angle_degrees, 0.0]
    }

    /// Signed distance of a pixel position from the axis.
    pub fn signed_distance(&self, column: f64, row: f64, normal: [f64; 2]) -> f64 {
        (column - f64::from(self.centre[0])) * normal[0]
            + (row - f64::from(self.centre[1])) * normal[1]
    }
}

/// Applies the mirror to a whole frame, returning `false` when the frame cannot
/// be processed.
pub fn mirror_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: MirrorGrade,
) -> bool {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    apply_mirror_f32_controlled(pixels, width, height, grade, &mut checkpoint).unwrap_or(false)
}

/// Applies the mirror in place with an explicit cancellation checkpoint.
pub(crate) fn apply_mirror_f32_controlled<E>(
    working: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: MirrorGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(pixel_count) = width.checked_mul(height) else {
        return Ok(false);
    };
    if pixel_count == 0 || working.len() < pixel_count || width == 0 || height == 0 {
        return Ok(false);
    }

    let projection = grade.projection(width, height);
    if projection.unchanged() {
        return Ok(true);
    }
    let frame = &mut working[..pixel_count];
    if grade.is_axis_aligned() {
        reflect_aligned(frame, width, height, projection, checkpoint)?;
        return Ok(true);
    }
    let mut source = Vec::new();
    if source.try_reserve_exact(pixel_count).is_err() {
        return Ok(false);
    }
    for chunk in frame.chunks(4096) {
        checkpoint()?;
        source.extend_from_slice(chunk);
    }
    checkpoint()?;
    let rows = (8192 / width).max(1).min(height);
    crate::parallel::render_strides_controlled(
        frame,
        width * rows,
        crate::parallel::worker_count(height),
        |first, band| {
            // Reuse the column coefficients in a stack tile, keeping the
            // only heap allocation within the admitted frame budget.
            const TILE: usize = 64;
            for start in (0..width).step_by(TILE) {
                let count = (width - start).min(TILE);
                let mut columns = [[0; 2]; TILE];
                for (i, d) in columns[..count].iter_mut().enumerate() {
                    *d = projection.axis(0, start + i);
                }
                for (i, row) in band.chunks_exact_mut(width).enumerate() {
                    let y = first / width + i;
                    let v = projection.axis(1, y);
                    for (j, (pixel, &u)) in
                        row[start..start + count].iter_mut().zip(&columns).enumerate()
                    {
                        if let Some(offset) = projection.reflect(u, v) {
                            *pixel = sample(&source, width, height, start + j, y, offset);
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

#[inline]
fn sample(
    frame: &[[f32; 4]],
    width: usize,
    height: usize,
    x: usize,
    y: usize,
    delta: [i64; 2],
) -> [f32; 4] {
    let dx = delta[0].clamp(-(x as i64) * UNIT, (width - 1 - x) as i64 * UNIT);
    let dy = delta[1].clamp(-(y as i64) * UNIT, (height - 1 - y) as i64 * UNIT);
    if (dx | dy) & FRACTION == 0 {
        let sx = (x as i64 + (dx >> 24)) as usize;
        let sy = (y as i64 + (dy >> 24)) as usize;
        return frame[sy * width + sx];
    }
    crate::coverage::straight_rgba_from_premultiplied(crate::resample::sample_q24::<true>(
        frame,
        width,
        height,
        x,
        y,
        [dx, dy],
    ))
}

// Start at the reflected edge. Both bilinear taps lie ahead of the
// destination or at the destination itself, even for fractional centres.
fn reflect_aligned<E>(
    frame: &mut [[f32; 4]],
    width: usize,
    height: usize,
    projection: Projection,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    let axis = projection.dominant;
    let len = [width, height][axis];
    let index = |i| if projection.positive { i } else { len - 1 - i };
    let intercept = projection.axial_delta(0);
    let delta = |i: usize| intercept - 2 * i as i64 * UNIT;
    let reach = if projection.positive {
        delta(index(0))
    } else {
        -delta(index(0))
    };
    let count = (((reach + 2 * UNIT - 1) / (2 * UNIT)) as usize).min(len);
    if axis == 1 {
        for i in 0..count {
            checkpoint()?;
            let y = index(i);
            let dy = delta(y);
            if dy & FRACTION == 0 {
                let sy = (y as i64 + (dy >> 24)).clamp(0, height as i64 - 1) as usize;
                frame.copy_within(sy * width..(sy + 1) * width, y * width);
            } else {
                for x in 0..width {
                    frame[y * width + x] = sample(frame, width, height, x, y, [0, dy]);
                }
            }
        }
    } else {
        for row in frame.chunks_exact_mut(width) {
            checkpoint()?;
            for i in 0..count {
                let x = index(i);
                let dx = delta(x);
                row[x] = sample(row, width, 1, x, 0, [dx, 0]);
            }
        }
    }
    checkpoint()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axial_reflection_matches_a_frozen_source_even_when_taps_straddle_the_axis() {
        let (w, h) = (17, 13);
        let mut input = frame(w, h, 23);
        for (i, p) in input.iter_mut().enumerate() {
            p[3] = [0., 1e-21, 0.5, 1.][i % 4];
        }
        for angle in [0., 90., 180., 270., -90., -180., -270., 360000., -360000.] {
            for c in [-1000., 0.125, 5.25, 6.5, 7., 12.625, 1000.] {
                let grade = grade(angle, [c, c]);
                let projection = grade.projection(w, h);
                let mut actual = input.clone();
                assert!(mirror_frame_f32(&mut actual, w, h, grade));
                for y in 0..h {
                    for x in 0..w {
                        let offset =
                            projection.reflect(projection.axis(0, x), projection.axis(1, y));
                        let expected =
                            offset.map_or(input[y * w + x], |d| sample(&input, w, h, x, y, d));
                        assert_eq!(actual[y * w + x], expected, "{grade:?} at {x},{y}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_half_turn_flips_the_kept_side_and_exact_texels_preserve_hidden_colour() {
        let source = [[3., -2., 1., 0.], [2., 1., -1., 1e-21], [0.; 4]];
        for (angle, expected) in [(90., source[0]), (-90., source[2]), (359730., source[0])] {
            let mut out = source;
            assert!(mirror_frame_f32(&mut out, 3, 1, grade(angle, [1., 0.])));
            assert_eq!(out, [expected, source[1], expected]);
        }
        let mut fractional = [[2., -1., 3., 1e-21], [1., 1., 1., 0.]];
        assert!(mirror_frame_f32(
            &mut fractional,
            2,
            1,
            grade(90., [0.75, 0.])
        ));
        assert_eq!(fractional[1][3], 5e-22);
        assert_pixel_close(fractional[1], [2., -1., 3., 5e-22]);
    }

    #[test]
    fn mirror_packet_matches_the_analytic_reference_on_stretched_and_eight_k_grids() {
        for (angle, centre, grid) in [
            (37.5, [2047.25, 1023.375], [4096, 2160]),
            (45., [1_000_000., 1_000_000.], [8192, 4320]),
            (-360_000. + 0.125, [-1_000_000., 800.75], [1920, 1080]),
            (121.75, [8191.5, 96.5], [16384, 193]),
            (90., [0.125, 0.], [1, 1]),
            (-270., [8001.25, 217.5], [8192, 4320]),
        ] {
            let grade = grade(angle, centre).with_reference_grid(grid).unwrap();
            let (w, h) = (8192, 433);
            let projection = grade.projection(w, h);
            let words = grade.gpu_words(w as u32, h as u32);
            assert_eq!(words.len(), 1 + 3 * (w + h));
            let unpack = |index: usize, axis: usize| {
                let base = 1 + index * 3;
                let whole = (words[base] >> (axis * 16)) as i16;
                i64::from(whole) * UNIT + i64::from(words[base + 1 + axis])
            };
            let sx = w as f64 / f64::from(grid[0]);
            let sy = h as f64 / f64::from(grid[1]);
            let (sin, cos) = f64::from(angle % 360.).to_radians().sin_cos();
            for y in (0..h).step_by(29) {
                for x in (0..w).step_by(17) {
                    let mut d: [i64; 2] =
                        std::array::from_fn(|axis| unpack(x, axis) + unpack(w + y, axis));
                    let side = d[(words[0] & 1) as usize];
                    if side == 0 || (side > 0) != (words[0] & 2 != 0) {
                        d = [0; 2];
                    }
                    assert_eq!(
                        d,
                        projection
                            .reflect(projection.axis(0, x), projection.axis(1, y))
                            .unwrap_or_default()
                    );
                    let dx = (x as f64 + 0.5) / sx - 0.5 - f64::from(centre[0]);
                    let dy = (y as f64 + 0.5) / sy - 0.5 - f64::from(centre[1]);
                    let distance = (dy * cos - dx * sin).min(0.);
                    let expected = [2. * distance * sin * sx, -2. * distance * cos * sy];
                    for i in 0..2 {
                        let p = [x, y][i] as f64;
                        let end = ([w, h][i] - 1) as f64;
                        let want = (p + expected[i]).clamp(0., end);
                        let got = (p + d[i] as f64 / UNIT as f64).clamp(0., end);
                        assert!(
                            (want - got).abs() < 2e-7,
                            "{grade:?} at {x},{y}: {want} vs {got}"
                        );
                    }
                }
            }
        }
        assert_eq!(MirrorGrade::gpu_upload_bytes(4096, 2160), 75_076);
    }

    #[test]
    fn cancelled_oblique_mirror_keeps_the_frame_straight_during_snapshot() {
        let original = vec![[2., -1., 1., 0.25]; 10000];
        let mut actual = original.clone();
        let mut polls = 0;
        let result =
            apply_mirror_f32_controlled(&mut actual, 100, 100, grade(42., [52., 39.]), &mut || {
                polls += 1;
                if polls == 2 {
                    Err(())
                } else {
                    Ok(())
                }
            });
        assert_eq!(result, Err(()));
        assert_eq!(actual, original);
    }

    fn frame(width: usize, height: usize, counter: usize) -> Vec<[f32; 4]> {
        let mut pixels = vec![[0.0_f32; 4]; width * height];
        for (index, pixel) in pixels.iter_mut().enumerate() {
            let phase = (index * counter % 17) as f32 * 0.041;
            *pixel = [phase, 0.3 + phase * 0.5, 0.85 - phase, 1.0];
        }
        pixels
    }

    fn grade(angle: f32, centre: [f32; 2]) -> MirrorGrade {
        MirrorGrade::new(angle, centre).expect("valid mirror grade")
    }

    fn assert_pixel_close(actual: [f32; 4], expected: [f32; 4]) {
        for channel in 0..4 {
            assert!(
                (actual[channel] - expected[channel]).abs() <= 1.0e-6,
                "channel {channel}: {actual:?} vs {expected:?}"
            );
        }
    }

    #[test]
    fn rejects_author_state_outside_the_declared_ranges() {
        assert_eq!(
            MirrorGrade::new(f32::NAN, [1.0, 1.0]),
            Err(MirrorError::Angle)
        );
        assert_eq!(
            MirrorGrade::new(360_001.0, [1.0, 1.0]),
            Err(MirrorError::Angle)
        );
        assert_eq!(
            MirrorGrade::new(0.0, [f32::INFINITY, 1.0]),
            Err(MirrorError::Centre)
        );
        assert_eq!(
            MirrorGrade::new(0.0, [1.0, -1_000_001.0]),
            Err(MirrorError::Centre)
        );
        assert!(MirrorGrade::new(-12.5, [128.0, 64.0]).is_ok());
    }

    #[test]
    fn a_zero_angle_axis_mirrors_rows_above_the_centre() {
        let mut pixels = frame(3, 4, 3);
        let original = pixels.clone();
        assert!(mirror_frame_f32(&mut pixels, 3, 4, grade(0.0, [1.0, 1.5])));

        // Rows two and three sit on the kept side and keep their own colour; rows
        // one and zero are filled from the reflection of rows two and three.
        // The frame is three pixels wide, so row `n` starts at index `n * 3`.
        for column in 0..3 {
            assert_eq!(pixels[6 + column], original[6 + column]);
            assert_eq!(pixels[9 + column], original[9 + column]);
            assert_eq!(pixels[3 + column], original[6 + column]);
            assert_eq!(pixels[column], original[9 + column]);
        }
    }

    #[test]
    fn a_ninety_degree_axis_mirrors_columns() {
        let mut pixels = frame(4, 3, 5);
        let original = pixels.clone();
        assert!(mirror_frame_f32(&mut pixels, 4, 3, grade(90.0, [1.5, 1.0])));

        for row in 0..3 {
            // The normal points along -x, so columns past the centre are the
            // ones that get reflected. Cardinal angles have exact normals.
            assert_pixel_close(pixels[row * 4 + 3], original[row * 4]);
            assert_pixel_close(pixels[row * 4 + 2], original[row * 4 + 1]);
            assert_pixel_close(pixels[row * 4], original[row * 4]);
        }
    }

    #[test]
    fn the_axis_row_is_unchanged() {
        let mut pixels = frame(5, 5, 7);
        let original = pixels.clone();
        assert!(mirror_frame_f32(&mut pixels, 5, 5, grade(0.0, [2.0, 2.0])));
        assert_eq!(
            &pixels[2 * 5..3 * 5],
            &original[2 * 5..3 * 5],
            "the row the axis passes through must keep its own colour"
        );
    }

    #[test]
    fn a_centre_beyond_the_frame_keeps_every_pixel() {
        let mut pixels = frame(4, 3, 2);
        let original = pixels.clone();
        // With a normal along +y and the centre above the frame, every pixel has
        // a positive signed distance.
        assert!(mirror_frame_f32(
            &mut pixels,
            4,
            3,
            grade(0.0, [0.0, -10.0])
        ));
        assert_eq!(pixels, original);
    }

    #[test]
    fn a_diagonal_axis_reflects_across_the_line() {
        // A 45 degree axis through the pixel (1, 1) swaps x and y: the picture
        // above the diagonal is replaced by the reflection below it.
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; 4 * 4];
        for (index, pixel) in pixels.iter_mut().enumerate() {
            let column = index % 4;
            let row = index / 4;
            pixel[0] = column as f32;
            pixel[1] = row as f32;
        }
        assert!(mirror_frame_f32(&mut pixels, 4, 4, grade(45.0, [1.0, 1.0])));
        // Reflection across the diagonal is the transpose, so pixels below the
        // diagonal (row < column) read the transposed position while the kept
        // half keeps its own colour.
        for column in 0..4 {
            for row in 0..4 {
                let pixel = pixels[row * 4 + column];
                let expected = if row < column {
                    [row as f32, column as f32]
                } else {
                    [column as f32, row as f32]
                };
                assert!(
                    (pixel[0] - expected[0]).abs() <= 1.0e-5
                        && (pixel[1] - expected[1]).abs() <= 1.0e-5,
                    "pixel ({column}, {row}) should read the mirrored sample"
                );
            }
        }
    }

    #[test]
    fn applying_the_same_mirror_twice_keeps_the_kept_half() {
        let mut once = frame(5, 4, 11);
        let original = once.clone();
        assert!(mirror_frame_f32(&mut once, 5, 4, grade(0.0, [2.0, 1.5])));
        let mut twice = once.clone();
        assert!(mirror_frame_f32(&mut twice, 5, 4, grade(0.0, [2.0, 1.5])));
        assert_eq!(twice, once);
        // The kept rows are still the rows of the source picture.
        for row in 2..4 {
            assert_eq!(
                &twice[row * 5..(row + 1) * 5],
                &original[row * 5..(row + 1) * 5]
            );
        }
    }

    #[test]
    fn transparent_neighbours_do_not_darken_the_colour() {
        let mut pixels = vec![[0.0_f32; 4]; 2];
        pixels[0] = [0.4, 0.2, 0.1, 0.5];
        assert!(mirror_frame_f32(&mut pixels, 2, 1, grade(90.0, [0.5, 0.0])));
        let reflected = pixels[1];
        assert!((reflected[0] - 0.4).abs() <= 1.0e-6);
        assert!((reflected[1] - 0.2).abs() <= 1.0e-6);
        assert!((reflected[2] - 0.1).abs() <= 1.0e-6);
        assert!((reflected[3] - 0.5).abs() <= 1.0e-6);
    }

    #[test]
    fn extended_range_colour_is_not_clamped() {
        let mut pixels = vec![[0.0_f32; 4]; 2];
        pixels[0] = [2.5, -0.5, 1.75, 0.5];
        assert!(mirror_frame_f32(&mut pixels, 2, 1, grade(90.0, [0.5, 0.0])));
        let reflected = pixels[1];
        assert!((reflected[0] - 2.5).abs() <= 1.0e-6);
        assert!((reflected[1] + 0.5).abs() <= 1.0e-6);
        assert!((reflected[2] - 1.75).abs() <= 1.0e-6);
    }

    #[test]
    fn coverage_is_capped_at_one() {
        let mut pixels = vec![[0.5_f32, 0.5, 0.5, 1.0]; 2];
        assert!(mirror_frame_f32(&mut pixels, 2, 1, grade(90.0, [0.5, 0.0])));
        for pixel in &pixels {
            assert!((0.0..=1.0).contains(&pixel[3]));
        }
    }

    #[test]
    fn the_controlled_entry_matches_the_frame_entry() {
        let mut direct = frame(5, 6, 13);
        let mut controlled = direct.clone();
        let mirror = grade(23.0, [2.5, 3.0]);
        assert!(mirror_frame_f32(&mut direct, 5, 6, mirror));
        let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
        assert!(
            apply_mirror_f32_controlled(&mut controlled, 5, 6, mirror, &mut checkpoint)
                .expect("checkpoint never fails")
        );
        assert_eq!(direct, controlled);
    }

    #[test]
    fn mismatched_geometry_is_rejected() {
        let mut pixels = frame(4, 4, 3);
        assert!(!mirror_frame_f32(&mut pixels, 5, 4, grade(0.0, [0.0, 0.0])));
        assert!(!mirror_frame_f32(&mut pixels, 0, 0, grade(0.0, [0.0, 0.0])));
    }

    #[test]
    fn processing_is_deterministic() {
        let mirror = grade(31.0, [3.0, 2.0]);
        let mut first = frame(6, 5, 17);
        let mut second = first.clone();
        assert!(mirror_frame_f32(&mut first, 6, 5, mirror));
        assert!(mirror_frame_f32(&mut second, 6, 5, mirror));
        assert_eq!(first, second);
    }

    #[test]
    fn gpu_controls_carry_the_centre_and_the_axis() {
        let controls = grade(37.5, [12.0, 34.0]).gpu_controls();
        assert_eq!(controls, [12.0, 34.0, 37.5, 0.0]);
    }
}
