//! The colour offset effect from the built-in effect list.
//!
//! The list authors a phase for the red, green and blue channel plus an overflow
//! mode. The phase is expressed in pixels; the meaning of a positive phase and
//! the exact overflow rules are not specified by the list, so this module fixes
//! them the same way the offset effect does:
//!
//! * a positive phase moves the channel content to the right, which means the
//!   sample is taken at `column - phase`;
//! * a fractional phase is resolved with bilinear interpolation across the two
//!   neighbouring texels of the same row;
//! * the overflow mode decides what happens outside the frame: `wrap` repeats
//!   the row, `clamp` repeats the edge texel and `mirror` reflects it;
//! * destination alpha is preserved. New instances normalize each channel's
//!   taps by source coverage. Unversioned projects retain straight interpolation.
//!   Negative and extended-range scene-linear colours remain unconstrained.

/// Largest authored phase magnitude in pixels.
pub const COLOR_OFFSET_MAX_PHASE_PIXELS: f32 = 1_000_000.0;

/// Number of declared overflow options.
pub const COLOR_OFFSET_OVERFLOW_COUNT: usize = 3;

const ROWS_PER_BLOCK: usize = 8;
const MAX_WORKERS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Sampling {
    Legacy,
    Actual,
    Project(u32),
}

/// How a channel sample outside the frame is resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorOffsetOverflow {
    /// Repeat the row, wrapping the sample around the frame.
    Wrap,
    /// Repeat the edge texel.
    Clamp,
    /// Reflect the row about its edges.
    Mirror,
}

impl ColorOffsetOverflow {
    /// Every mode in menu order.
    pub const ALL: [Self; COLOR_OFFSET_OVERFLOW_COUNT] = [Self::Wrap, Self::Clamp, Self::Mirror];

    /// The stable authoring key.
    #[must_use]
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Wrap => "wrap",
            Self::Clamp => "clamp",
            Self::Mirror => "mirror",
        }
    }

    /// Resolves an authoring key.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_key() == key)
    }

    /// The list menu numbering, starting at one.
    #[must_use]
    pub const fn as_menu(self) -> i64 {
        match self {
            Self::Wrap => 1,
            Self::Clamp => 2,
            Self::Mirror => 3,
        }
    }

    /// Resolves the list menu numbering.
    #[must_use]
    pub const fn from_menu(menu: i64) -> Option<Self> {
        match menu {
            1 => Some(Self::Wrap),
            2 => Some(Self::Clamp),
            3 => Some(Self::Mirror),
            _ => None,
        }
    }

    /// The value carried into the shader.
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Wrap => 1,
            Self::Clamp => 2,
            Self::Mirror => 3,
        }
    }
}

/// Why a grade could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorOffsetError {
    /// One of the phases was not a finite number inside the authored range.
    Phase,
}

impl std::fmt::Display for ColorOffsetError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("colour offset phases must be finite and within a million pixels")
    }
}

impl std::error::Error for ColorOffsetError {}

/// The resolved state of the colour offset effect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorOffsetGrade {
    phases: [f32; 3],
    overflow: ColorOffsetOverflow,
    sampling: Sampling,
}

impl ColorOffsetGrade {
    /// Builds a grade.
    ///
    /// # Errors
    ///
    /// Returns [`ColorOffsetError::Phase`] when a phase is not finite or exceeds
    /// the authored range.
    pub fn new(phases: [f32; 3], overflow: ColorOffsetOverflow) -> Result<Self, ColorOffsetError> {
        for phase in phases {
            if !phase.is_finite() || phase.abs() > COLOR_OFFSET_MAX_PHASE_PIXELS {
                return Err(ColorOffsetError::Phase);
            }
        }
        Ok(Self { phases, overflow, sampling: Sampling::Actual })
    }

    /// The authored phases.
    #[must_use]
    pub const fn phases(&self) -> [f32; 3] {
        self.phases
    }

    /// The overflow mode.
    #[must_use]
    pub const fn overflow(&self) -> ColorOffsetOverflow {
        self.overflow
    }

    pub(crate) fn with_sampling(mut self, sampling: Sampling) -> Self {
        self.sampling = sampling;
        self
    }

    pub(crate) fn sampling(self) -> Sampling {
        self.sampling
    }

    /// A reference-width wrap repeats exactly on every proxy. Mirror's
    /// period uses the actual first and last pixel centres instead.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        if let (Sampling::Project(width), ColorOffsetOverflow::Wrap) =
            (self.sampling, self.overflow)
        {
            return self.phases.iter().all(|&phase| f64::from(phase) % f64::from(width) == 0.);
        }
        self.phases == [0.; 3]
    }

    /// A wrapped neighbour can be at the opposite edge. A reference-grid
    /// displacement is also unbounded until the actual width is known.
    #[must_use]
    pub fn halo_pixels(&self) -> u32 {
        if self.is_identity() {
            return 0;
        }
        if matches!(self.sampling, Sampling::Project(_))
            || self.overflow == ColorOffsetOverflow::Wrap
        {
            return u32::MAX;
        }
        self.phases.iter().fold(0.0_f32, |widest, phase| widest.max(phase.abs())).ceil() as u32
    }

    fn projection(self, width: usize) -> [Phase; 3] {
        let reference = match self.sampling {
            Sampling::Project(n) => Some(n),
            Sampling::Actual | Sampling::Legacy => None,
        };
        self.phases.map(|phase| Phase::new(phase, width, reference, self.overflow))
    }

    /// Upper bound on additional source loads, excluding the destination
    /// sample. A project-relative shift can become fractional on a proxy.
    #[must_use]
    pub fn source_taps(self) -> u32 {
        self.phases
            .into_iter()
            .map(|p| {
                if p == 0. {
                    0
                } else if matches!(self.sampling, Sampling::Project(_)) || p.fract() != 0. {
                    2
                } else {
                    1
                }
            })
            .sum()
    }

    /// One row snapshot per concurrent block, with a fixed concurrency cap.
    /// Budgeting is independent of changes in the process's CPU affinity.
    pub(crate) fn scratch_bytes(self, width: u32, height: u32) -> usize {
        if width <= 1 || height == 0 || self.projection(width as usize).iter().all(Phase::identity)
        {
            return 0;
        }
        (width as usize)
            .saturating_mul(std::mem::size_of::<[f32; 4]>())
            .saturating_mul(worker_limit(height as usize))
    }

    /// Applies the effect to a whole frame.
    pub fn apply(&self, pixels: &mut [[f32; 4]], width: usize, height: usize) -> bool {
        apply_color_offset_f32_controlled(pixels, width, height, *self, &mut || {
            Ok::<(), std::convert::Infallible>(())
        })
        .unwrap_or(false)
    }

    /// Stable authored controls. Actual-grid sampling uses
    /// [`Self::gpu_controls_for_width`].
    #[must_use]
    pub fn gpu_controls(&self) -> ([f32; 4], [f32; 4]) {
        (
            [
                self.phases[0],
                self.phases[1],
                self.phases[2],
                self.overflow.as_u32() as f32,
            ],
            [0.0; 4],
        )
    }

    /// Signed origins, overflow mode and both non-negative weights for
    /// each of the three channels. The last lane of the second cell
    /// enables source-coverage normalization.
    #[must_use]
    pub fn gpu_controls_for_width(self, width: u32) -> [[f32; 4]; 3] {
        let mut controls = [[0.; 4]; 3];
        controls[0][3] = self.overflow.as_u32() as f32;
        controls[1][3] = if self.sampling == Sampling::Legacy {
            0.
        } else {
            1.
        };
        for (c, p) in self.projection(width.max(1) as usize).iter().enumerate() {
            controls[0][c] = p.origin as f32;
            controls[1][c] = p.weights[0];
            controls[2][c] = p.weights[1];
        }
        controls
    }
}

fn worker_limit(height: usize) -> usize {
    (height / ROWS_PER_BLOCK).clamp(1, MAX_WORKERS)
}

#[derive(Debug, Clone, Copy)]
struct Phase {
    origin: i64,
    weights: [f32; 2],
}

impl Phase {
    fn new(
        phase: f32,
        width: usize,
        reference: Option<u32>,
        overflow: ColorOffsetOverflow,
    ) -> Self {
        let (offset, mut weights) = crate::resample::translation_phase(phase, width, reference);
        let width = width as i64;
        let origin = match overflow {
            ColorOffsetOverflow::Wrap => offset.rem_euclid(width),
            ColorOffsetOverflow::Mirror => offset.rem_euclid((2 * (width - 1)).max(1)),
            ColorOffsetOverflow::Clamp => {
                // When *both* taps have already crossed the border, reducing
                // the origin must not move the second tap back onto the image.
                if offset <= -width || offset >= width - 1 {
                    weights = [1., 0.];
                }
                offset.clamp(1 - width, width - 1)
            }
        };
        Self { origin, weights }
    }

    fn identity(&self) -> bool {
        self.origin == 0 && self.weights[1] == 0.
    }

    #[inline]
    fn sample(self, row: &[[f32; 4]], x: usize, channel: usize, grade: ColorOffsetGrade) -> f32 {
        let width = row.len() as i64;
        let index = |value: i64| -> usize {
            let mapped = match grade.overflow {
                ColorOffsetOverflow::Clamp => value.clamp(0, width - 1),
                ColorOffsetOverflow::Wrap => {
                    if value >= width {
                        value - width
                    } else {
                        value
                    }
                }
                ColorOffsetOverflow::Mirror => {
                    let period = 2 * (width - 1);
                    let v = if value >= period {
                        value - period
                    } else {
                        value
                    };
                    v.min(period - v)
                }
            };
            mapped as usize
        };
        let start = x as i64 + self.origin;
        let first = index(start);
        let second = index(start + 1);
        let left = row[first];
        if self.weights[1] == 0. || first == second {
            return if grade.sampling == Sampling::Legacy || left[3] > 0. {
                left[channel]
            } else {
                0.
            };
        }
        let right = row[second];
        let [a, b] = self.weights;
        if grade.sampling == Sampling::Legacy {
            return left[channel] * a + right[channel] * b;
        }
        let a = a * left[3].clamp(0., 1.);
        let b = b * right[3].clamp(0., 1.);
        if a == 0. {
            return if b == 0. { 0. } else { right[channel] };
        }
        if b == 0. {
            return left[channel];
        }
        (left[channel] * a + right[channel] * b) / (a + b)
    }
}

/// Applies the effect to a whole frame, honouring a cancellation checkpoint.
pub(crate) fn apply_color_offset_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: ColorOffsetGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    if width == 0 || height == 0 || width.checked_mul(height) != Some(pixels.len()) {
        return Ok(false);
    }
    let phases = grade.projection(width);
    if phases.iter().all(Phase::identity) {
        return Ok(true);
    }
    checkpoint()?;
    let workers = crate::parallel::worker_count(height).min(worker_limit(height));
    crate::parallel::render_strides_controlled(
        pixels,
        width * ROWS_PER_BLOCK.min(height),
        workers,
        |_, block| {
            if block.is_empty() {
                return Ok(());
            }
            let mut snapshot = Vec::with_capacity(width);
            for row in block.chunks_exact_mut(width) {
                snapshot.clear();
                snapshot.extend_from_slice(row);
                for (channel, phase) in phases.iter().enumerate() {
                    if phase.identity() {
                        continue;
                    }
                    for (x, pixel) in row.iter_mut().enumerate() {
                        if pixel[3] > 0. {
                            pixel[channel] = phase.sample(&snapshot, x, channel, grade);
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

/// Applies the effect to a whole frame.
pub fn color_offset_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: ColorOffsetGrade,
) -> bool {
    grade.apply(pixels, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(width: usize, height: usize) -> Vec<[f32; 4]> {
        let mut pixels = vec![[0.0_f32; 4]; width * height];
        for row in 0..height {
            for column in 0..width {
                let value = column as f32 / 4.0;
                pixels[row * width + column] = [value, value, value, 1.0];
            }
        }
        pixels
    }

    fn grade(phases: [f32; 3], overflow: ColorOffsetOverflow) -> ColorOffsetGrade {
        ColorOffsetGrade::new(phases, overflow).expect("grade")
    }

    #[test]
    fn colour_offset_matches_unbounded_f64_sampling_for_all_borders() {
        let width = 13;
        let mut source = ramp(width, 1);
        for (x, p) in source.iter_mut().enumerate() {
            p[3] = [0., 1. / 65535., 0.375, 1.][x % 4];
            if p[3] == 0. {
                *p = [400., -90., 5., 0.];
            }
        }
        for overflow in ColorOffsetOverflow::ALL {
            for phases in [
                [1_000_000. - 0.0625, -1_000_000. + 0.125, 0.875],
                [-11.125, 9.75, -0.125],
                [3., -2., 1.5],
            ] {
                let grade = grade(phases, overflow).with_sampling(Sampling::Project(19));
                let mut result = source.clone();
                assert!(grade.apply(&mut result, width, 1));
                let index = |v: i64| -> usize {
                    match overflow {
                        ColorOffsetOverflow::Clamp => v.clamp(0, 12) as usize,
                        ColorOffsetOverflow::Wrap => v.rem_euclid(13) as usize,
                        ColorOffsetOverflow::Mirror => {
                            (12 - (v.rem_euclid(24) - 12).abs()) as usize
                        }
                    }
                };
                for (x, p) in result.iter().enumerate() {
                    assert_eq!(p[3], source[x][3]);
                    if p[3] == 0. {
                        assert_eq!(*p, source[x]);
                        continue;
                    }
                    for (c, phase) in phases.iter().enumerate() {
                        let u = x as f64 - f64::from(*phase) * 13. / 19.;
                        let left = u.floor() as i64;
                        let t = u - u.floor();
                        let a = source[index(left)];
                        let b = source[index(left + 1)];
                        let wa = f64::from(a[3]) * (1. - t);
                        let wb = f64::from(b[3]) * t;
                        let expected = if wa + wb == 0. {
                            0.
                        } else {
                            (f64::from(a[c]) * wa + f64::from(b[c]) * wb) / (wa + wb)
                        };
                        assert!(
                            (f64::from(p[c]) - expected).abs() < 1e-5,
                            "{overflow:?} {x} {phases:?} {p:?} {expected}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn tiny_phases_and_single_columns_preserve_their_footprints() {
        let g = grade([1e-8, 0., 0.], ColorOffsetOverflow::Wrap);
        let mut pixels = vec![[0., 1., 2., 1.]; 8192];
        pixels[8191][0] = 1_000_000.;
        assert!(g.apply(&mut pixels, 8192, 1));
        assert!((pixels[0][0] - 0.01).abs() < 1e-7);
        for mode in ColorOffsetOverflow::ALL {
            let g = grade([1.5, -4.5, 3.], mode);
            let mut single = [[1.5, -0.5, 0.3, 0.01], [9.; 4]];
            let before = single;
            assert!(g.apply(&mut single, 1, 2));
            assert_eq!(single, before);
            assert_eq!(g.scratch_bytes(1, 2), 0);
        }
    }

    #[test]
    fn row_snapshots_have_a_bounded_peak_and_honour_cancellation() {
        let g = grade([1.5, -0.5, 3.25], ColorOffsetOverflow::Mirror);
        assert_eq!(g.scratch_bytes(4096, 2160), 4096 * 16 * 16);
        assert_eq!(g.scratch_bytes(101, 9), 101 * 16);
        let mut pixels = ramp(101, 20);
        let mut calls = 0;
        let result = apply_color_offset_f32_controlled(&mut pixels, 101, 20, g, &mut || {
            calls += 1;
            if calls == 2 {
                Err("stop")
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err("stop"));
    }

    #[test]
    fn phases_outside_the_authored_range_are_rejected() {
        assert_eq!(
            ColorOffsetGrade::new([f32::INFINITY, 0.0, 0.0], ColorOffsetOverflow::Clamp),
            Err(ColorOffsetError::Phase)
        );
        assert_eq!(
            ColorOffsetGrade::new(
                [COLOR_OFFSET_MAX_PHASE_PIXELS + 1.0, 0.0, 0.0],
                ColorOffsetOverflow::Clamp
            ),
            Err(ColorOffsetError::Phase)
        );
    }

    #[test]
    fn the_overflow_menu_matches_the_list() {
        for mode in ColorOffsetOverflow::ALL {
            assert_eq!(ColorOffsetOverflow::from_menu(mode.as_menu()), Some(mode));
            assert_eq!(ColorOffsetOverflow::from_key(mode.as_key()), Some(mode));
        }
        assert_eq!(ColorOffsetOverflow::from_menu(0), None);
        assert_eq!(ColorOffsetOverflow::from_menu(4), None);
    }

    #[test]
    fn zero_phases_leave_the_frame_untouched() {
        let mut pixels = ramp(8, 2);
        let original = pixels.clone();
        let grade = grade([0.0, 0.0, 0.0], ColorOffsetOverflow::Clamp);
        assert!(grade.is_identity());
        assert!(grade.apply(&mut pixels, 8, 2));
        assert_eq!(pixels, original);
    }

    #[test]
    fn a_positive_integer_phase_shifts_the_content_to_the_right() {
        let mut pixels = ramp(6, 1);
        let original = pixels.clone();
        let grade = grade([1.0, 0.0, 0.0], ColorOffsetOverflow::Clamp);
        assert!(grade.apply(&mut pixels, 6, 1));
        // Red reads the texel to its left, the other channels stay put.
        assert_eq!(pixels[2][0], original[1][0]);
        assert_eq!(pixels[0][0], original[0][0]);
        assert_eq!(pixels[2][1], original[2][1]);
        assert_eq!(pixels[2][2], original[2][2]);
    }

    #[test]
    fn the_channels_move_independently() {
        let mut pixels = ramp(6, 1);
        let original = pixels.clone();
        let grade = grade([1.0, 0.0, -1.0], ColorOffsetOverflow::Clamp);
        assert!(grade.apply(&mut pixels, 6, 1));
        assert_eq!(pixels[3][0], original[2][0]);
        assert_eq!(pixels[3][1], original[3][1]);
        assert_eq!(pixels[3][2], original[4][2]);
    }

    #[test]
    fn a_fractional_phase_interpolates_between_neighbours() {
        let mut pixels = ramp(4, 1);
        let original = pixels.clone();
        let grade = grade([0.5, 0.0, 0.0], ColorOffsetOverflow::Clamp);
        assert!(grade.apply(&mut pixels, 4, 1));
        let expected = (original[1][0] as f64 + original[2][0] as f64) * 0.5;
        assert!((pixels[2][0] as f64 - expected).abs() <= 1.0e-6);
    }

    #[test]
    fn the_wrap_mode_repeats_the_row() {
        let mut pixels = ramp(4, 1);
        let original = pixels.clone();
        let grade = grade([-1.0, 0.0, 0.0], ColorOffsetOverflow::Wrap);
        assert!(grade.apply(&mut pixels, 4, 1));
        assert_eq!(pixels[0][0], original[1][0]);
        assert_eq!(pixels[3][0], original[0][0]);
    }

    #[test]
    fn the_clamp_mode_repeats_the_edge_texel() {
        let mut pixels = ramp(4, 1);
        let original = pixels.clone();
        let grade = grade([-1.0, 0.0, 0.0], ColorOffsetOverflow::Clamp);
        assert!(grade.apply(&mut pixels, 4, 1));
        assert_eq!(pixels[3][0], original[3][0]);
    }

    #[test]
    fn the_mirror_mode_reflects_the_row() {
        let mut pixels = ramp(4, 1);
        let original = pixels.clone();
        let grade = grade([-1.0, 0.0, 0.0], ColorOffsetOverflow::Mirror);
        assert!(grade.apply(&mut pixels, 4, 1));
        assert_eq!(pixels[3][0], original[2][0]);
    }

    #[test]
    fn alpha_is_never_moved_or_scaled() {
        let mut pixels = vec![[0.2_f32, 0.4, 0.6, 0.25], [0.5, 0.5, 0.5, 0.75]];
        let grade = grade([3.0, -2.0, 0.5], ColorOffsetOverflow::Wrap);
        assert!(grade.apply(&mut pixels, 2, 1));
        assert_eq!(pixels[0][3], 0.25);
        assert_eq!(pixels[1][3], 0.75);
    }

    #[test]
    fn extended_range_and_negative_samples_are_not_clamped() {
        let mut pixels = vec![[2.5_f32, -0.75, 1.25, 0.5], [0.0, 0.0, 0.0, 1.0]];
        let grade = grade([0.0, 0.0, 0.0], ColorOffsetOverflow::Clamp);
        assert!(grade.apply(&mut pixels, 2, 1));
        assert_eq!(pixels[0], [2.5, -0.75, 1.25, 0.5]);
    }

    #[test]
    fn a_geometry_mismatch_is_reported_as_not_applied() {
        let mut pixels = vec![[0.5_f32; 4]; 4];
        let grade = grade([1.0, 0.0, 0.0], ColorOffsetOverflow::Clamp);
        assert!(!grade.apply(&mut pixels, 3, 2));
        assert!(!color_offset_frame_f32(&mut pixels, 0, 2, grade));
    }

    #[test]
    fn rows_are_independent_and_repeatable() {
        let grade = grade([1.5, -0.5, 2.0], ColorOffsetOverflow::Mirror);
        let mut first = ramp(7, 3);
        let mut second = first.clone();
        assert!(grade.apply(&mut first, 7, 3));
        assert!(grade.apply(&mut second, 7, 3));
        assert_eq!(first, second);
        // The same displacement applies on every row.
        assert_eq!(first[0][0], first[7][0]);
        assert_eq!(first[0][0], first[14][0]);
    }

    #[test]
    fn the_gpu_controls_carry_the_phases_and_the_overflow() {
        let grade = grade([1.5, -2.0, 0.25], ColorOffsetOverflow::Mirror);
        assert_eq!(grade.gpu_controls(), ([1.5, -2.0, 0.25, 3.0], [0.0; 4]));
        assert_eq!(grade.halo_pixels(), 2);
    }
}
