//! Brush strokes: smears the frame along an authored stroke direction.
//!
//! Each pixel averages a short line of samples running along the stroke
//! direction.  The line's phase and cross-stroke jitter come from a
//! position hash, so the strokes look hand placed while staying deterministic
//! across frames and runs.

use crate::raster_pattern::hash_u32;
use thiserror::Error;

/// Maximum authored cross-stroke size in pixels.
pub const BRUSH_STROKES_MAX_SIZE: f32 = 5.0;
pub const BRUSH_STROKES_MAX_LENGTH: f32 = 40.0;
pub const BRUSH_STROKES_MAX_DENSITY: f32 = 2.0;
pub const BRUSH_STROKES_MAX_RANDOMNESS: f32 = 2.0;
pub const BRUSH_STROKES_SURFACE_COUNT: u32 = 4;

const IDENTITY_LENGTH: f32 = 1.0e-6;
const IDENTITY_BLEND: f32 = 1.0e-6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum BrushStrokesError {
    #[error("brush strokes angle must be finite degrees")]
    Angle,
    #[error("brush strokes size must be finite and within [0, 5]")]
    Size,
    #[error("brush strokes length must be finite and within [0, 40]")]
    Length,
    #[error("brush strokes density must be finite and within [0, 2]")]
    Density,
    #[error("brush strokes randomness must be finite and within [0, 2]")]
    Randomness,
    #[error("brush strokes surface must be within [1, 4]")]
    Surface,
    #[error("brush strokes blend must be finite and within [0, 1]")]
    Blend,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BrushStrokesGrade {
    angle_degrees: f32,
    size: f32,
    length: f32,
    density: f32,
    randomness: f32,
    surface: u32,
    blend_with_original: f32,
}

impl BrushStrokesGrade {
    /// Validate the stroke geometry, distribution and source mix before rendering.
    pub fn new(
        angle_degrees: f32,
        size: f32,
        length: f32,
        density: f32,
        randomness: f32,
        surface: u32,
        blend_with_original: f32,
    ) -> Result<Self, BrushStrokesError> {
        if !angle_degrees.is_finite() {
            return Err(BrushStrokesError::Angle);
        }
        if !size.is_finite() || !(0.0..=BRUSH_STROKES_MAX_SIZE).contains(&size) {
            return Err(BrushStrokesError::Size);
        }
        if !length.is_finite() || !(0.0..=BRUSH_STROKES_MAX_LENGTH).contains(&length) {
            return Err(BrushStrokesError::Length);
        }
        if !density.is_finite() || !(0.0..=BRUSH_STROKES_MAX_DENSITY).contains(&density) {
            return Err(BrushStrokesError::Density);
        }
        if !randomness.is_finite() || !(0.0..=BRUSH_STROKES_MAX_RANDOMNESS).contains(&randomness) {
            return Err(BrushStrokesError::Randomness);
        }
        if !(1..=BRUSH_STROKES_SURFACE_COUNT).contains(&surface) {
            return Err(BrushStrokesError::Surface);
        }
        if !blend_with_original.is_finite() || !(0.0..=1.0).contains(&blend_with_original) {
            return Err(BrushStrokesError::Blend);
        }
        Ok(Self {
            angle_degrees,
            size,
            length,
            density,
            randomness,
            surface,
            blend_with_original,
        })
    }

    /// Stroke orientation in degrees.
    pub fn angle_degrees(&self) -> f32 {
        self.angle_degrees
    }

    /// Authored brush footprint size.
    pub fn size(&self) -> f32 {
        self.size
    }

    /// Authored distance along the stroke direction.
    pub fn length(&self) -> f32 {
        self.length
    }

    /// Density of strokes in the sampling field.
    pub fn density(&self) -> f32 {
        self.density
    }

    /// Amount of variation in the generated stroke field.
    pub fn randomness(&self) -> f32 {
        self.randomness
    }

    /// Surface mode index shared by the scalar and GPU implementations.
    pub fn surface(&self) -> u32 {
        self.surface
    }

    /// Amount of the original image retained in the result.
    pub fn blend_with_original(&self) -> f32 {
        self.blend_with_original
    }

    /// A zero length or a full original blend leaves the frame alone.
    pub const fn is_identity(&self) -> bool {
        self.length <= IDENTITY_LENGTH || self.blend_with_original >= 1.0 - IDENTITY_BLEND
    }

    /// Number of taps along the stroke.
    pub fn taps(&self) -> u32 {
        let taps = (self.length * self.density.max(0.5)).round() as u32;
        taps.clamp(1, MAX_TAPS as u32)
    }

    /// Maximum nearest-texel offset on each axis, including both jitter terms.
    pub fn input_halo(&self) -> Option<(u32, u32)> {
        if self.is_identity() {
            return Some((0, 0));
        }
        let axis = self.axis();
        let jitter = Jitter::new(self, axis);
        let half_length = if self.taps() > 1 {
            f64::from(self.length) * 0.5
        } else {
            0.
        };
        let reach = |i: usize| {
            let [along, across] = jitter.coefficients[i];
            let amplitude = (i64::from(along).abs() + i64::from(across).abs()) << 23;
            let endpoint = (axis[i].abs() * half_length * UNIT as f64).round() as i64;
            ((endpoint + amplitude + HALF) >> 48) as u32
        };
        Some((reach(0), reach(1)))
    }

    fn axis(&self) -> [f64; 2] {
        // Exact axes keep the nearest-neighbour tie rule at half-pixel taps.
        match f64::from(self.angle_degrees).rem_euclid(360.) {
            0. | 360. => [1., 0.],
            90. => [0., 1.],
            180. => [-1., 0.],
            270. => [0., -1.],
            angle => {
                let (sin, cos) = angle.to_radians().sin_cos();
                [cos, sin]
            }
        }
    }

    /// Unit stroke direction; 0 degrees runs left to right.
    pub fn direction(&self) -> [f32; 2] {
        self.axis().map(|v| v as f32)
    }

    /// Per-pixel displacement along and across the stroke, in pixels.
    pub fn jitter(&self, x: u32, y: u32) -> (f32, f32) {
        let [dx, dy] = Jitter::new(self, self.axis()).offset(x, y);
        (dx as f32 / UNIT as f32, dy as f32 / UNIT as f32)
    }

    /// Four control words, two pairs of jitter coefficients and 64 Q48 taps.
    pub const GPU_BYTES: u64 = (8 + MAX_TAPS as u64 * 4) * 4;

    /// Pack the same integer offsets the scalar kernel uses. A zero count
    /// bypasses even the conversion to associated coverage.
    pub fn gpu_words(&self) -> Vec<u32> {
        let plan = Stroke::new(self);
        let count = if self.is_identity() { 0 } else { self.taps() };
        let mut words = Vec::with_capacity(Self::GPU_BYTES as usize / 4);
        words.extend([
            count,
            self.surface,
            plan.blend.to_bits(),
            plan.weight.to_bits(),
        ]);
        for pair in plan.jitter.coefficients {
            words.extend(pair.map(|v| v as u32));
        }
        for [x, y] in plan.offsets {
            words.extend([x as u32, y as u32, (x >> 32) as u32, (y >> 32) as u32]);
        }
        words
    }
}

const MAX_TAPS: usize = 64;
const UNIT: i64 = 1 << 48;
const HALF: i64 = UNIT / 2;

struct Jitter {
    surface: u32,
    coefficients: [[i32; 2]; 2],
}

impl Jitter {
    fn new(grade: &BrushStrokesGrade, [dx, dy]: [f64; 2]) -> Self {
        // The largest coefficient is 40 * 2 pixels. Each Q24 coefficient
        // fits i32, and the sum of two Q48 products fits i64.
        let scale = f64::from(grade.randomness) * f64::from(1 << 24);
        let along = f64::from(grade.length) * scale;
        let across = 2. * f64::from(grade.size) * scale;
        Self {
            surface: grade.surface,
            coefficients: [[dx * along, -dy * across], [dy * along, dx * across]]
                .map(|pair| pair.map(|v| v.round() as i32)),
        }
    }

    fn offset(&self, x: u32, y: u32) -> [i64; 2] {
        if self.coefficients == [[0; 2]; 2] {
            return [0; 2];
        }
        let sample = |salt| i64::from(hash_u32(x, y, self.surface, salt) >> 8) - (1 << 23);
        let u = sample(0x9e37_79b9);
        let v = sample(0x85eb_ca6b);
        self.coefficients.map(|[a, b]| i64::from(a) * u + i64::from(b) * v)
    }
}

struct Stroke {
    jitter: Jitter,
    offsets: [[i64; 2]; MAX_TAPS],
    blend: f32,
    weight: f32,
}

impl Stroke {
    fn new(grade: &BrushStrokesGrade) -> Self {
        let axis = grade.axis();
        let mut offsets = [[0; 2]; MAX_TAPS];
        let count = grade.taps() as usize;
        let intervals = (count - 1) as f64;
        for (i, tap) in offsets[..count].iter_mut().enumerate() {
            let distance =
                f64::from(grade.length) * (i as f64 - intervals * 0.5) / intervals.max(1.);
            // floor(p + d + 0.5) with the bias applied once, before jitter.
            *tap = axis.map(|d| (d * distance * UNIT as f64).round() as i64 + HALF);
        }
        let blend = if grade.blend_with_original <= IDENTITY_BLEND {
            0.
        } else {
            grade.blend_with_original
        };
        Self {
            jitter: Jitter::new(grade, axis),
            offsets,
            blend,
            weight: (1. - blend) / count as f32,
        }
    }
}

fn associated([r, g, b, alpha]: [f32; 4]) -> [f32; 4] {
    let a = alpha.clamp(0., 1.);
    [r * a, g * a, b * a, a]
}

/// Applies the brush strokes in place from a snapshot of the source frame.
pub(crate) fn apply_brush_strokes_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &BrushStrokesGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    if width == 0 || height == 0 || width.checked_mul(height) != Some(pixels.len()) {
        return Ok(false);
    }
    let (Ok(w), Ok(h)) = (u32::try_from(width), u32::try_from(height)) else {
        return Ok(false);
    };
    checkpoint()?;
    if grade.is_identity() {
        return Ok(true);
    }
    const CHUNK: usize = 65_536;
    let mut source = Vec::with_capacity(pixels.len());
    for chunk in pixels.chunks(CHUNK) {
        source.extend(chunk.iter().copied().map(associated));
        checkpoint()?;
    }
    let plan = Stroke::new(grade);
    let offsets = &plan.offsets[..grade.taps() as usize];
    for (y, row) in pixels.chunks_exact_mut(width).enumerate() {
        for (x, pixel) in row.iter_mut().enumerate() {
            let index = y * width + x;
            let [dx, dy] = plan.jitter.offset(x as u32, y as u32);
            let mut sum = [0.; 4];
            for &[tx, ty] in offsets {
                let sx = (x as i64 + ((tx + dx) >> 48)).clamp(0, i64::from(w - 1)) as usize;
                let sy = (y as i64 + ((ty + dy) >> 48)).clamp(0, i64::from(h - 1)) as usize;
                let sample = source[sy * width + sx];
                for c in 0..4 {
                    sum[c] += sample[c];
                }
            }
            let original = source[index];
            let mixed = std::array::from_fn(|c| sum[c] * plan.weight + original[c] * plan.blend);
            *pixel = crate::coverage::straight_rgba_from_premultiplied(mixed);
            if (index + 1).is_multiple_of(CHUNK) {
                checkpoint()?;
            }
        }
    }
    checkpoint()?;
    Ok(true)
}

/// Whole-frame helper shared by tests and the renderer parity check.
pub fn brush_strokes_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &BrushStrokesGrade,
) -> bool {
    match apply_brush_strokes_f32_controlled(pixels, width, height, grade, &mut || {
        Ok::<(), std::convert::Infallible>(())
    }) {
        Ok(applied) => applied,
        Err(never) => match never {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grade(length: f32, angle: f32) -> BrushStrokesGrade {
        BrushStrokesGrade::new(angle, 2.0, length, 1.0, 0.0, 1, 0.0).expect("valid brush strokes")
    }

    fn ramp(width: usize, height: usize) -> Vec<[f32; 4]> {
        (0..width * height)
            .map(|index| [(index % width) as f32, 0.0, 0.0, 1.0])
            .collect()
    }

    #[test]
    fn range_validation_rejects_impossible_parameters() {
        assert_eq!(
            BrushStrokesGrade::new(0.0, 6.0, 1.0, 1.0, 0.0, 1, 0.0).unwrap_err(),
            BrushStrokesError::Size
        );
        assert_eq!(
            BrushStrokesGrade::new(0.0, 1.0, 41.0, 1.0, 0.0, 1, 0.0).unwrap_err(),
            BrushStrokesError::Length
        );
        assert_eq!(
            BrushStrokesGrade::new(0.0, 1.0, 1.0, 1.0, 0.0, 5, 0.0).unwrap_err(),
            BrushStrokesError::Surface
        );
        assert_eq!(
            BrushStrokesGrade::new(0.0, 1.0, 1.0, 1.0, 0.0, 1, 1.5).unwrap_err(),
            BrushStrokesError::Blend
        );
    }

    #[test]
    fn zero_length_or_full_blend_is_identity() {
        assert!(grade(0.0, 45.0).is_identity());
        let full = BrushStrokesGrade::new(45.0, 2.0, 10.0, 1.0, 0.0, 1, 1.0).expect("identity");
        assert!(full.is_identity());
        let mut frame = ramp(4, 2);
        let original = frame.clone();
        assert!(brush_strokes_frame_f32(&mut frame, 4, 2, &full));
        assert_eq!(frame, original);
    }

    #[test]
    fn flat_frames_survive_the_smear() {
        let mut frame = vec![[0.25, 0.5, 0.75, 1.0]; 16];
        assert!(brush_strokes_frame_f32(&mut frame, 4, 4, &grade(5.0, 30.0)));
        for pixel in frame {
            assert!((pixel[0] - 0.25).abs() < 1.0e-6);
            assert!((pixel[1] - 0.5).abs() < 1.0e-6);
            assert!((pixel[2] - 0.75).abs() < 1.0e-6);
            assert_eq!(pixel[3], 1.0);
        }
    }

    #[test]
    fn horizontal_strokes_smear_the_impulse_along_the_row() {
        let mut frame = vec![[0.0, 0.0, 0.0, 1.0]; 9];
        frame[4] = [8.0, 0.0, 0.0, 1.0];
        assert!(brush_strokes_frame_f32(&mut frame, 9, 1, &grade(4.0, 0.0)));
        // The impulse spreads into its immediate neighbours, loses peak energy,
        // and never reaches the far end of the row.
        assert!(frame[3][0] > 0.0);
        assert!(frame[5][0] > 0.0);
        assert!(frame[4][0] < 8.0);
        assert_eq!(frame[0][0], 0.0);
        assert_eq!(frame[8][0], 0.0);
    }

    #[test]
    fn vertical_strokes_smear_the_impulse_along_the_column() {
        let mut frame = vec![[0.0, 0.0, 0.0, 1.0]; 4 * 9];
        frame[4 * 4 + 1] = [8.0, 0.0, 0.0, 1.0];
        assert!(brush_strokes_frame_f32(&mut frame, 4, 9, &grade(4.0, 90.0)));
        assert!(frame[3 * 4 + 1][0] > 0.0);
        assert!(frame[5 * 4 + 1][0] > 0.0);
        assert_eq!(frame[0][0], 0.0);
        assert_eq!(frame[8 * 4 + 1][0], 0.0);
        // A vertical stroke must not bleed sideways.
        assert_eq!(frame[4 * 4][0], 0.0);
    }

    #[test]
    fn jitter_is_deterministic_and_bounded() {
        let grade = BrushStrokesGrade::new(0.0, 2.0, 10.0, 1.0, 2.0, 3, 0.0).expect("valid");
        let first = grade.jitter(5, 7);
        assert_eq!(first, grade.jitter(5, 7));
        assert!(first.0.abs() <= 10.0 + 1.0e-4);
        let mut frame = ramp(6, 4);
        let mut second = frame.clone();
        assert!(brush_strokes_frame_f32(&mut frame, 6, 4, &grade));
        assert!(brush_strokes_frame_f32(&mut second, 6, 4, &grade));
        assert_eq!(frame, second);
    }

    #[test]
    fn blend_keeps_the_original_amount() {
        let mut frame = ramp(8, 1);
        let original = frame.clone();
        let grade = BrushStrokesGrade::new(0.0, 2.0, 6.0, 1.0, 0.0, 1, 0.5).expect("valid");
        assert!(brush_strokes_frame_f32(&mut frame, 8, 1, &grade));
        for (index, pixel) in frame.iter().enumerate() {
            let smeared = {
                let mut probe = original.clone();
                let full = BrushStrokesGrade::new(0.0, 2.0, 6.0, 1.0, 0.0, 1, 0.0).expect("valid");
                assert!(brush_strokes_frame_f32(&mut probe, 8, 1, &full));
                probe[index][0]
            };
            let expected = smeared * 0.5 + original[index][0] * 0.5;
            assert!((pixel[0] - expected).abs() < 1.0e-5);
        }
    }

    #[test]
    fn extended_range_colours_are_not_clamped() {
        let mut frame = vec![[2.0, 0.5, 0.0, 1.0]; 4];
        frame[2][0] = 4.0;
        assert!(brush_strokes_frame_f32(&mut frame, 4, 1, &grade(3.0, 0.0)));
        assert!(frame.iter().any(|pixel| pixel[0] > 2.0));
    }

    #[test]
    fn stroke_addresses_match_independent_polar_geometry_and_axis_bounds() {
        for (angle, size, length, density, randomness, surface) in [
            (0., 0., 40., 2., 1., 1),
            (90., 5., 40., 2., 2., 2),
            (135., 2., 5., 1., 1., 1),
            (-52.375, 4.25, 30.375, 0.75, 1.25, 3),
            (180., 1., 7., 1., 0., 3),
            (270., 5., 5., 1., 0.00001, 4),
            (45., 3., 0.25, 0., 1., 2),
        ] {
            let grade =
                BrushStrokesGrade::new(angle, size, length, density, randomness, surface, 0.)
                    .unwrap();
            let (hx, hy) = grade.input_halo().unwrap();
            let plan = Stroke::new(&grade);
            let count = grade.taps() as usize;
            let words = grade.gpu_words();
            assert_eq!(words.len() * 4, BrushStrokesGrade::GPU_BYTES as usize);
            let radians = f64::from(angle).to_radians();
            let axis = [radians.cos(), radians.sin()].map(|v| if v.abs() < 1e-14 { 0. } else { v });
            for x in 0..2048 {
                let y = u32::MAX - x;
                let draw = |salt| f64::from(hash_u32(x, y, surface, salt) >> 8) / 16777216. - 0.5;
                let along = draw(0x9e37_79b9) * f64::from(length) * f64::from(randomness);
                let across = draw(0x85eb_ca6b) * 2. * f64::from(size) * f64::from(randomness);
                let jitter = plan.jitter.offset(x, y);
                for (i, tap) in plan.offsets[..count].iter().enumerate() {
                    let position = if count == 1 {
                        0.
                    } else {
                        f64::from(length) * (i as f64 / (count - 1) as f64 - 0.5)
                    };
                    let expected = [
                        axis[0] * (position + along) - axis[1] * across,
                        axis[1] * (position + along) + axis[0] * across,
                    ];
                    for c in 0..2 {
                        let fixed = tap[c] + jitter[c];
                        let actual = (fixed - HALF) as f64 / UNIT as f64;
                        assert!((actual - expected[c]).abs() < 4e-8);
                        assert_eq!(fixed >> 48, (expected[c] + 0.5).floor() as i64);
                        assert!((fixed >> 48).abs() <= i64::from([hx, hy][c]));
                    }
                }
            }
        }
    }

    #[test]
    fn randomness_scales_both_axes_and_the_halo_includes_the_endpoints() {
        let stroke = |amount| BrushStrokesGrade::new(0., 5., 40., 2., amount, 3, 0.).unwrap();
        assert_eq!(stroke(0.).input_halo(), Some((20, 0)));
        assert_eq!(stroke(1.).input_halo(), Some((40, 5)));
        assert_eq!(stroke(2.).input_halo(), Some((60, 10)));
        let (x, y) = stroke(1.).jitter(5, 7);
        assert!(x.abs() > 0. && y.abs() > 0.);
        assert_eq!(stroke(0.25).jitter(5, 7), (0.25 * x, 0.25 * y));
        let (dx, dy) = stroke(0.000001).jitter(5, 7);
        assert!(dx.abs() <= 0.000021 && dy.abs() <= 0.000006);
    }

    #[test]
    fn original_blend_respects_tiny_positive_coverage() {
        let grade = BrushStrokesGrade::new(0., 0., 2., 1., 0., 1, 0.5).unwrap();
        let tiny = 1. / 65535.;
        let mut pixels = [[1., 0., 0., tiny], [0., 2., -1., tiny], [0., 0., 4., 0.]];
        assert!(brush_strokes_frame_f32(&mut pixels, 3, 1, &grade));
        for (actual, expected) in
            pixels[1].into_iter().zip([1. / 3., 4. / 3., -2. / 3., tiny * 0.75])
        {
            assert!((actual - expected).abs() <= 1e-7);
        }
    }

    #[test]
    fn snapshot_and_long_row_can_be_cancelled_independently() {
        for stop in [2, 4] {
            let mut pixels = vec![[1., 0., 0., 0.]; 131072];
            let mut calls = 0;
            let result = apply_brush_strokes_f32_controlled(
                &mut pixels,
                131072,
                1,
                &grade(2., 0.),
                &mut || {
                    calls += 1;
                    if calls == stop {
                        Err("stop")
                    } else {
                        Ok(())
                    }
                },
            );
            assert_eq!(result, Err("stop"));
            assert_eq!(pixels[0][0], if stop == 2 { 1. } else { 0. });
            assert_eq!(pixels[131071][0], 1.);
        }
        let op = crate::EffectRenderOp::BrushStrokes { grade: grade(0., 0.) };
        assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
    }

    #[test]
    fn taps_follow_length_and_density() {
        let dense = BrushStrokesGrade::new(0.0, 1.0, 10.0, 2.0, 0.0, 1, 0.0).expect("valid");
        assert_eq!(dense.taps(), 20);
        assert_eq!(grade(0.5, 0.0).taps(), 1);
    }
}
