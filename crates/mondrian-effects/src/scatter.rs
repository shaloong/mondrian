//! Scatter: replicates the frame with position-hashed jitter.
//!
//! Scatter draws a few offset copies of the source on top of the original.
//! The offsets come from an integer hash of the sample position and the copy
//! index, so a frame always scatters the same way and repeated processing is
//! stable; there is no time or frame-seed dependency.

use thiserror::Error;

/// Pixels of source neighbourhood the kernel reads on every side.
pub const SCATTER_MAX_AMOUNT_PIXELS: f32 = 1_000.0;
/// Largest number of offset copies.
pub const SCATTER_MAX_COPIES: u32 = 3;

const IDENTITY_AMOUNT: f32 = 1.0e-6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ScatterError {
    #[error("scatter amount must be finite and within [0, 1000] pixels")]
    Amount,
    #[error("scatter copies must be within [1, 3]")]
    Copies,
    #[error("scatter randomness must be finite and within [0, 1]")]
    Randomness,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScatterGrade {
    amount_pixels: f32,
    copies: u32,
    randomness: f32,
}

impl ScatterGrade {
    /// Validate the scattering distance, sample count and random variation.
    pub fn new(amount_pixels: f32, copies: u32, randomness: f32) -> Result<Self, ScatterError> {
        if !amount_pixels.is_finite() || !(0.0..=SCATTER_MAX_AMOUNT_PIXELS).contains(&amount_pixels)
        {
            return Err(ScatterError::Amount);
        }
        if !(1..=SCATTER_MAX_COPIES).contains(&copies) {
            return Err(ScatterError::Copies);
        }
        if !randomness.is_finite() || !(0.0..=1.0).contains(&randomness) {
            return Err(ScatterError::Randomness);
        }
        Ok(Self { amount_pixels, copies, randomness })
    }

    /// Authored scattering distance in pixels.
    pub fn amount_pixels(&self) -> f32 {
        self.amount_pixels
    }

    /// Number of sample copies combined per output pixel.
    pub fn copies(&self) -> u32 {
        self.copies
    }

    /// Variation applied to the scatter pattern.
    pub fn randomness(&self) -> f32 {
        self.randomness
    }

    /// Without displacement the effect is a pure identity.
    pub const fn is_identity(&self) -> bool {
        self.amount_pixels <= IDENTITY_AMOUNT
    }

    /// Source neighbourhood the kernel needs on every side.
    pub fn input_halo(&self) -> Option<(u32, u32)> {
        if self.is_identity() {
            return Some((0, 0));
        }
        let halo = self.amount_pixels.ceil() as u32;
        Some((halo, halo))
    }

    /// Offset for one copy, in pixels.
    ///
    /// `randomness` zero places every copy on a half-radius ring, one spreads
    /// them over the whole disc; the bearing always comes from the position
    /// hash so neighbouring pixels scatter independently.
    pub fn offset(&self, x: u32, y: u32, copy: u32) -> (f32, f32) {
        if self.is_identity() {
            return (0.0, 0.0);
        }
        let [dx, dy] = Pattern::new(self).displacement(x, y, copy);
        const UNIT: f32 = (1_u64 << FRACTION_BITS) as f32;
        (dx as f32 / UNIT, dy as f32 / UNIT)
    }

    /// Storage for the four control words and the quarter-wave table.
    pub const GPU_BYTES: u64 = (4 + SINE_COUNT as u64) * 4;

    /// Upload exactly the table and Q22 radius controls used by the CPU.
    pub fn gpu_words(&self) -> Vec<u32> {
        let pattern = Pattern::new(self);
        let mut words = Vec::with_capacity(4 + SINE_COUNT);
        words.extend([
            pattern.base,
            pattern.variation,
            if self.is_identity() { 0 } else { self.copies },
            pattern.minimum,
        ]);
        words.extend_from_slice(pattern.table);
        words
    }

    /// Composite straight RGB through the coverage of both samples.
    pub fn over(source: [f32; 4], destination: [f32; 4]) -> [f32; 4] {
        if source[3] == 1. {
            return source;
        }
        crate::blend_rgba_f32_pixel(
            destination,
            source,
            1.,
            mondrian_core::types::BlendMode::Normal,
        )
    }
}

/// Deterministic 32-bit mix of the sample position and copy index.
fn hash_u32(x: u32, y: u32, copy: u32, salt: u32) -> u32 {
    let mut value = x
        .wrapping_mul(0x1b87_3593)
        .wrapping_add(y.wrapping_mul(0xcc9e_2d51))
        .wrapping_add(copy.wrapping_mul(0x7feb_352d))
        .wrapping_add(salt);
    value ^= value >> 16;
    value = value.wrapping_mul(0x7feb_352d);
    value ^= value >> 15;
    value = value.wrapping_mul(0x846c_a68b);
    value ^= value >> 16;
    value
}

// A full turn uses all 24 hashed bits. Each quadrant has 4096 intervals
// and 10 interpolation bits. Even the steepest Q30 slope times 1024 fits u32.
const QUADRANT: u32 = 1 << 22;
const INTERVALS: usize = 4096;
const FRACTION_BITS: u32 = 22 + 30;
const SINE_COUNT: usize = INTERVALS + 1;
static SINE: std::sync::LazyLock<[u32; SINE_COUNT]> = std::sync::LazyLock::new(|| {
    std::array::from_fn(|i| {
        let angle = std::f64::consts::FRAC_PI_2 * i as f64 / INTERVALS as f64;
        (angle.sin() * f64::from(1_u32 << 30)).round() as u32
    })
});

struct Pattern {
    base: u32,
    variation: u32,
    minimum: u32,
    table: &'static [u32; SINE_COUNT],
}

impl Pattern {
    fn new(grade: &ScatterGrade) -> Self {
        let amount = f64::from(grade.amount_pixels) * f64::from(1_u32 << 22);
        let random = f64::from(grade.randomness);
        Self {
            base: (amount * (1. - random) * 0.5).round() as u32,
            variation: (amount * random).round() as u32,
            minimum: u32::from(random < 1.),
            table: &SINE,
        }
    }

    fn sine(&self, phase: u32) -> i64 {
        let mut position = phase & (QUADRANT - 1);
        if phase & QUADRANT != 0 {
            position = QUADRANT - position;
        }
        let index = ((position >> 10) as usize).min(INTERVALS - 1);
        let fraction = position - ((index as u32) << 10);
        let a = self.table[index];
        let delta = self.table[index + 1] - a;
        // Compensate for the curvature of the arc above its chord. In Q30
        // half a squared step is 8*pi^2 ≈ 79. Keep ten fractional bits
        // through the sum and reserve an exact unit for the pole itself.
        let curvature = ((a >> 18) * (fraction * (1024 - fraction))) >> 10;
        let correction = (curvature * 79 + 2048) >> 12;
        let interpolated = a + ((delta * fraction + correction + 512) >> 10);
        let value = i64::from(interpolated.min((1 << 30) - u32::from(position != QUADRANT)));
        if phase & (2 * QUADRANT) == 0 {
            value
        } else {
            -value
        }
    }

    // Q22 radius times Q30 direction. Keep the signed product intact until
    // the final floor, independent of the magnitude of the output coordinate.
    fn displacement(&self, x: u32, y: u32, copy: u32) -> [i64; 2] {
        let angle = hash_u32(x, y, copy, 0x9e37_79b9) >> 8;
        let spread = hash_u32(x, y, copy, 0x85eb_ca6b) & 0xffff_ff00;
        let product = u64::from(self.variation) * u64::from(spread);
        let radius = self.base + ((product + (1 << 31)) >> 32) as u32;
        // Even a sub-quantum positive radius must floor toward the previous
        // pixel along a negative axis. Only a fully random zero draw is zero.
        let radius = i64::from(radius.max(self.minimum | u32::from(spread != 0)));
        [
            self.sine(angle + QUADRANT) * radius,
            self.sine(angle) * radius,
        ]
    }
}

/// Applies the scatter in place from a snapshot of the source frame.
pub(crate) fn apply_scatter_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &ScatterGrade,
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
    const INTERVAL: usize = 65_536;
    let mut source = Vec::with_capacity(pixels.len());
    for chunk in pixels.chunks(INTERVAL) {
        source.extend_from_slice(chunk);
        checkpoint()?;
    }
    let pattern = Pattern::new(grade);
    for (y, row) in pixels.chunks_exact_mut(width).enumerate() {
        for (x, pixel) in row.iter_mut().enumerate() {
            for copy in 1..=grade.copies {
                let [dx, dy] = pattern.displacement(x as u32, y as u32, copy);
                let sx = x as i64 + (dx >> FRACTION_BITS);
                let sy = y as i64 + (dy >> FRACTION_BITS);
                if (0..i64::from(w)).contains(&sx) && (0..i64::from(h)).contains(&sy) {
                    *pixel = ScatterGrade::over(source[sy as usize * width + sx as usize], *pixel);
                }
            }
            if (y * width + x + 1).is_multiple_of(INTERVAL) {
                checkpoint()?;
            }
        }
    }
    checkpoint()?;
    Ok(true)
}

/// Whole-frame helper shared by tests and the renderer parity check.
pub fn scatter_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &ScatterGrade,
) -> bool {
    match apply_scatter_f32_controlled(pixels, width, height, grade, &mut || {
        Ok::<(), std::convert::Infallible>(())
    }) {
        Ok(applied) => applied,
        Err(never) => match never {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grade(amount: f32, copies: u32, randomness: f32) -> ScatterGrade {
        ScatterGrade::new(amount, copies, randomness).expect("valid scatter")
    }

    #[test]
    fn range_validation_rejects_impossible_parameters() {
        assert_eq!(
            ScatterGrade::new(-1.0, 1, 0.0).unwrap_err(),
            ScatterError::Amount
        );
        assert_eq!(
            ScatterGrade::new(2.0, 0, 0.0).unwrap_err(),
            ScatterError::Copies
        );
        assert_eq!(
            ScatterGrade::new(2.0, 2, 1.5).unwrap_err(),
            ScatterError::Randomness
        );
    }

    #[test]
    fn zero_amount_is_identity() {
        let grade = grade(0.0, 3, 0.5);
        assert!(grade.is_identity());
        let mut frame = vec![[0.1, 0.2, 0.3, 1.0]; 16];
        let original = frame.clone();
        assert!(scatter_frame_f32(&mut frame, 4, 4, &grade));
        assert_eq!(frame, original);
    }

    #[test]
    fn halo_tracks_the_amount() {
        assert_eq!(grade(0.0, 1, 0.0).input_halo(), Some((0, 0)));
        assert_eq!(grade(7.2, 2, 0.5).input_halo(), Some((8, 8)));
    }

    #[test]
    fn offsets_are_deterministic_and_bounded() {
        let grade = grade(10.0, 3, 1.0);
        let first = grade.offset(4, 9, 2);
        assert_eq!(first, grade.offset(4, 9, 2));
        assert!(first.0.hypot(first.1) <= 10.0 + 1.0e-4);
        assert_ne!(first, grade.offset(5, 9, 2));
    }

    #[test]
    fn zero_randomness_keeps_copies_on_the_half_ring() {
        let grade = grade(10.0, 2, 0.0);
        for x in 0..8 {
            let (dx, dy) = grade.offset(x, 3, 1);
            let radius = dx.hypot(dy);
            assert!((radius - 5.0).abs() < 1.0e-4, "radius {radius}");
        }
    }

    #[test]
    fn copies_land_on_distinct_offsets() {
        let grade = grade(20.0, 3, 0.75);
        let first = grade.offset(2, 2, 1);
        let second = grade.offset(2, 2, 2);
        let third = grade.offset(2, 2, 3);
        assert_ne!(first, second);
        assert_ne!(second, third);
        assert_ne!(first, third);
    }

    #[test]
    fn opaque_copies_replace_the_pixel() {
        let mut frame = vec![[0.0, 0.0, 0.0, 1.0]; 9];
        frame[4] = [1.0, 1.0, 1.0, 1.0];
        let grade = grade(2.0, 3, 0.0);
        assert!(scatter_frame_f32(&mut frame, 3, 3, &grade));
        assert!(
            frame.iter().enumerate().any(|(index, pixel)| index != 4 && pixel[0] > 0.0),
            "expected a scattered copy to leave the source pixel"
        );
    }

    #[test]
    fn out_of_frame_copies_leave_the_pixel_alone() {
        let mut frame = vec![[0.25, 0.5, 0.75, 1.0]; 9];
        let original = frame.clone();
        let grade = grade(50.0, 3, 1.0);
        assert!(scatter_frame_f32(&mut frame, 3, 3, &grade));
        assert_eq!(frame, original);
    }

    #[test]
    fn over_respects_coverage() {
        assert_eq!(
            ScatterGrade::over([1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 1.0]),
            [0.0, 1.0, 0.0, 1.0]
        );
        let blended = ScatterGrade::over([1.0, 0.0, 0.0, 0.5], [0.0, 1.0, 0.0, 1.0]);
        assert!((blended[0] - 0.5).abs() < 1.0e-6);
        assert!((blended[1] - 0.5).abs() < 1.0e-6);
        assert!((blended[3] - 1.0).abs() < 1.0e-6);
    }

    #[test]
    fn straight_colour_is_weighted_by_both_coverages() {
        let red = [1., 0., 0., 0.5];
        assert_eq!(ScatterGrade::over(red, [0., 1., 0., 0.]), red);
        let out = ScatterGrade::over(red, [0., 1., 0., 0.5]);
        assert_eq!(out, [2. / 3., 1. / 3., 0., 0.75]);
        let tiny = [-0.125, 2., 1., 1. / 65535.];
        assert_eq!(ScatterGrade::over(tiny, [0., 0., 0., 0.]), tiny);
    }

    #[test]
    fn fixed_directions_match_polar_offsets_and_preserve_exact_axes() {
        let pattern = Pattern::new(&grade(1000., 3, 1.));
        let unit = 1_i64 << 30;
        assert_eq!(
            [0, 1, 2, 3, 4].map(|n| pattern.sine(n * QUADRANT)),
            [0, unit, 0, -unit, 0]
        );
        for amount in [0.000002, 0.125, 7.2, 1000.] {
            for randomness in [0., 0.33, 1.] {
                let grade = grade(amount, 3, randomness);
                let words = grade.gpu_words();
                assert_eq!(words.len() as u64 * 4, ScatterGrade::GPU_BYTES);
                assert_eq!(&words[4..], &SINE[..]);
                let kernel = Pattern::new(&grade);
                for x in 0..4096 {
                    let y = u32::MAX - x;
                    let copy = 1 + x % 3;
                    let hash = |salt| f64::from(hash_u32(x, y, copy, salt) >> 8) / 16777216.;
                    let angle = hash(0x9e37_79b9) * std::f64::consts::TAU;
                    let r = f64::from(randomness);
                    let radius = f64::from(amount) * ((1. - r) * 0.5 + r * hash(0x85eb_ca6b));
                    let expected = [angle.cos() * radius, angle.sin() * radius];
                    for (fixed, ideal) in kernel.displacement(x, y, copy).into_iter().zip(expected)
                    {
                        assert!(
                            (fixed as f64 / (1_u64 << FRACTION_BITS) as f64 - ideal).abs()
                                < 0.000002
                        );
                        assert!((fixed >> FRACTION_BITS).abs() <= amount.ceil() as i64);
                    }
                }
            }
        }
    }

    #[test]
    fn tiny_positive_radii_keep_their_quadrant_when_floored() {
        for randomness in [1., 1. - f32::EPSILON] {
            let pattern = Pattern::new(&grade(IDENTITY_AMOUNT.next_up(), 3, randomness));
            for x in 0..8192 {
                let phase = hash_u32(x, 0, 1, 0x9e37_79b9) >> 8;
                let spread = hash_u32(x, 0, 1, 0x85eb_ca6b) >> 8;
                let positive = randomness < 1. || spread > 0;
                let expected = [
                    -i64::from(positive && phase > QUADRANT && phase < 3 * QUADRANT),
                    -i64::from(positive && phase > 2 * QUADRANT),
                ];
                assert_eq!(
                    pattern.displacement(x, 0, 1).map(|v| v >> FRACTION_BITS),
                    expected
                );
            }
        }
    }

    #[test]
    fn scatter_can_cancel_during_copy_and_inside_one_wide_row() {
        let mut pixels = vec![[1., 0., 0., 1.]; 131072];
        for stop in [2, 4] {
            let mut calls = 0;
            let result = apply_scatter_f32_controlled(
                &mut pixels,
                131072,
                1,
                &grade(2., 1, 0.),
                &mut || {
                    calls += 1;
                    if calls == stop {
                        Err("cancel")
                    } else {
                        Ok(())
                    }
                },
            );
            assert_eq!(result, Err("cancel"));
        }
        let identity = crate::EffectRenderOp::Scatter { grade: grade(0., 1, 0.) };
        assert_eq!(
            crate::adjustment::render_op_f32_scratch_frames(&identity),
            0
        );
    }

    #[test]
    fn identical_inputs_scatter_identically() {
        let grade = grade(3.0, 2, 0.5);
        let source: Vec<[f32; 4]> =
            (0..25).map(|index| [index as f32 / 25.0, 0.0, 0.0, 1.0]).collect();
        let mut first = source.clone();
        let mut second = source;
        assert!(scatter_frame_f32(&mut first, 5, 5, &grade));
        assert!(scatter_frame_f32(&mut second, 5, 5, &grade));
        assert_eq!(first, second);
        assert!(first.iter().any(|pixel| pixel[0] != 0.0));
    }
}
