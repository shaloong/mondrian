//! Colour relief (colour emboss) of the working-space colour channels.
//!
//! Unlike the luminance emboss, the Sobel gradient is taken per channel and each
//! channel keeps its own relief value, so neutral surfaces roll off with chroma
//! instead of collapsing to grey.
//!
//! Contract notes:
//! - associated colour suppresses hidden RGB but retains silhouettes;
//! - every channel is centred on 0.5, i.e. a flat frame embosses to mid grey;
//! - contrast is a gain around that centre and is never clamped, so HDR and
//!   negative reliefs stay representable;
//! - a non-identity operation clears hidden colour at zero coverage.

/// Halo needed to evaluate the 3x3 Sobel stencil.
pub const COLOR_EMBOSS_HALO_PIXELS: u32 = 1;
/// Largest authored relief height.
pub const COLOR_EMBOSS_MAX_RELIEF: f32 = 1_000.0;
/// Largest authored contrast percentage.
pub const COLOR_EMBOSS_MAX_CONTRAST_PERCENT: f32 = 32_767.0;

/// Validation failure for [`ColorEmbossGrade`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ColorEmbossError {
    /// The direction is not a finite angle.
    #[error("colour emboss direction must be finite")]
    Direction,
    /// The relief height is outside the authored range.
    #[error("colour emboss relief must be within [0, 1000]")]
    Relief,
    /// The contrast percentage is outside the authored range.
    #[error("colour emboss contrast must be within [0, 32767] percent")]
    Contrast,
    /// The original-image blend is outside the unit interval.
    #[error("colour emboss blend must be within [0, 1]")]
    Blend,
}

/// Authorable parameters of the colour emboss effect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorEmbossGrade {
    direction_degrees: f32,
    relief: f32,
    contrast_percent: f32,
    blend_with_original: f32,
}

impl ColorEmbossGrade {
    /// Builds a grade, rejecting values the authoring schema cannot express.
    pub fn new(
        direction_degrees: f32,
        relief: f32,
        contrast_percent: f32,
        blend_with_original: f32,
    ) -> Result<Self, ColorEmbossError> {
        if !direction_degrees.is_finite() {
            return Err(ColorEmbossError::Direction);
        }
        if !relief.is_finite() || !(0.0..=COLOR_EMBOSS_MAX_RELIEF).contains(&relief) {
            return Err(ColorEmbossError::Relief);
        }
        if !contrast_percent.is_finite()
            || !(0.0..=COLOR_EMBOSS_MAX_CONTRAST_PERCENT).contains(&contrast_percent)
        {
            return Err(ColorEmbossError::Contrast);
        }
        if !blend_with_original.is_finite() || !(0.0..=1.0).contains(&blend_with_original) {
            return Err(ColorEmbossError::Blend);
        }
        Ok(Self {
            direction_degrees,
            relief,
            contrast_percent,
            blend_with_original,
        })
    }

    /// Authored light direction in degrees.
    pub const fn direction_degrees(self) -> f32 {
        self.direction_degrees
    }

    /// Authored relief height.
    pub const fn relief(self) -> f32 {
        self.relief
    }

    /// Authored contrast percentage.
    pub const fn contrast_percent(self) -> f32 {
        self.contrast_percent
    }

    /// Fraction of the original image kept in the result.
    pub const fn blend_with_original(self) -> f32 {
        self.blend_with_original
    }

    /// Halo the executor must supply for this grade.
    pub const fn input_halo(self) -> (u32, u32) {
        (COLOR_EMBOSS_HALO_PIXELS, COLOR_EMBOSS_HALO_PIXELS)
    }

    /// Whether the grade leaves the frame untouched.
    pub fn is_identity(self) -> bool {
        self.plan().is_identity()
    }

    pub(crate) fn plan(self) -> crate::relief::Relief<3> {
        crate::relief::Relief::new(
            self.direction_degrees,
            self.relief,
            self.contrast_percent,
            self.blend_with_original,
        )
    }

    /// Light vector, folded gain and blend.
    pub fn gpu_controls(self) -> [f32; 4] {
        self.plan().folded_controls()
    }

    /// The colour projection keeps all three channels independent.
    pub fn spatial_uniforms(self) -> [[f32; 4]; 2] {
        self.plan().uniforms([0.; 3])
    }
}

/// Applies the colour emboss kernel to one frame region in place.
pub(crate) fn apply_color_emboss_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: ColorEmbossGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    grade.plan().render(
        pixels,
        width,
        height,
        |&[r, g, b, a]| {
            let alpha = a.clamp(0., 1.);
            [r * alpha, g * alpha, b * alpha]
        },
        checkpoint,
    )
}

/// Applies the colour emboss kernel to a whole frame.
pub fn color_emboss_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: ColorEmbossGrade,
) -> bool {
    let mut checkpoint = || -> Result<(), std::convert::Infallible> { Ok(()) };
    apply_color_emboss_f32_controlled(pixels, width, height, grade, &mut checkpoint)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(width: usize, height: usize, value: [f32; 4]) -> Vec<[f32; 4]> {
        vec![value; width * height]
    }

    #[test]
    fn new_rejects_values_outside_the_authored_ranges() {
        assert_eq!(
            ColorEmbossGrade::new(f32::NAN, 1.0, 100.0, 0.0),
            Err(ColorEmbossError::Direction)
        );
        assert_eq!(
            ColorEmbossGrade::new(45.0, -1.0, 100.0, 0.0),
            Err(ColorEmbossError::Relief)
        );
        assert_eq!(
            ColorEmbossGrade::new(45.0, 1.0, 32_768.0, 0.0),
            Err(ColorEmbossError::Contrast)
        );
        assert_eq!(
            ColorEmbossGrade::new(45.0, 1.0, 100.0, 1.5),
            Err(ColorEmbossError::Blend)
        );
        assert!(ColorEmbossGrade::new(45.0, 1.0, 100.0, 0.0).is_ok());
    }

    #[test]
    fn full_mix_is_identity() {
        let grade = ColorEmbossGrade::new(45.0, 1.0, 100.0, 1.0).expect("grade");
        assert!(grade.is_identity());
        let mut pixels = flat(3, 3, [0.2, 0.4, 0.6, 1.0]);
        pixels[4] = [0.9, 0.1, 0.3, 1.0];
        let before = pixels.clone();
        assert!(color_emboss_frame_f32(&mut pixels, 3, 3, grade));
        assert_eq!(pixels, before);
    }

    #[test]
    fn flat_frame_embosses_to_mid_grey() {
        let grade = ColorEmbossGrade::new(45.0, 4.0, 200.0, 0.0).expect("grade");
        let mut pixels = flat(3, 3, [0.2, 0.4, 0.6, 1.0]);
        assert!(color_emboss_frame_f32(&mut pixels, 3, 3, grade));
        assert_eq!(pixels[4], [0.5, 0.5, 0.5, 1.0]);
    }

    #[test]
    fn chroma_steps_relief_per_channel() {
        // A red step is visible on red, and stays mid grey on green and blue.
        let mut pixels = vec![[0.0, 0.0, 0.0, 1.0]; 3];
        pixels[2] = [0.5, 0.0, 0.0, 1.0];
        let grade = ColorEmbossGrade::new(0.0, 4.0, 100.0, 0.0).expect("grade");
        assert!(color_emboss_frame_f32(&mut pixels, 3, 1, grade));
        assert!(pixels[1][0] > 0.5, "expected a lit red relief");
        assert_eq!(pixels[1][1], 0.5);
        assert_eq!(pixels[1][2], 0.5);
    }

    #[test]
    fn contrast_scales_the_relief() {
        let mut low = vec![[0.0, 0.0, 0.0, 1.0]; 3];
        low[2] = [0.5, 0.0, 0.0, 1.0];
        let mut high = low.clone();
        let low_grade = ColorEmbossGrade::new(0.0, 4.0, 100.0, 0.0).expect("grade");
        let high_grade = ColorEmbossGrade::new(0.0, 4.0, 400.0, 0.0).expect("grade");
        assert!(color_emboss_frame_f32(&mut low, 3, 1, low_grade));
        assert!(color_emboss_frame_f32(&mut high, 3, 1, high_grade));
        let low_peak = (low[1][0] - 0.5).abs();
        let high_peak = (high[1][0] - 0.5).abs();
        assert!((high_peak - low_peak * 4.0).abs() < 1.0e-5);
    }

    #[test]
    fn opposite_directions_flip_the_sign() {
        let mut forward = vec![[0.0, 0.0, 0.0, 1.0]; 3];
        forward[2] = [0.5, 0.0, 0.0, 1.0];
        let mut backward = forward.clone();
        let forward_grade = ColorEmbossGrade::new(0.0, 4.0, 100.0, 0.0).expect("grade");
        let backward_grade = ColorEmbossGrade::new(180.0, 4.0, 100.0, 0.0).expect("grade");
        assert!(color_emboss_frame_f32(&mut forward, 3, 1, forward_grade));
        assert!(color_emboss_frame_f32(&mut backward, 3, 1, backward_grade));
        let total = (forward[1][0] - 0.5) + (backward[1][0] - 0.5);
        assert!(total.abs() < 1.0e-6);
    }

    #[test]
    fn transparent_pixels_stay_empty_and_do_not_pull_neighbours() {
        let mut pixels = vec![[0.0, 0.0, 0.0, 0.0]; 3];
        pixels[1] = [0.4, 0.4, 0.4, 1.0];
        pixels[2] = [0.4, 0.4, 0.4, 1.0];
        let grade = ColorEmbossGrade::new(0.0, 4.0, 100.0, 0.0).expect("grade");
        assert!(color_emboss_frame_f32(&mut pixels, 3, 1, grade));
        assert_eq!(pixels[0], [0.0, 0.0, 0.0, 0.0]);
        assert!(pixels[1].iter().all(|value| value.is_finite()));
        assert_eq!(pixels[1][3], 1.0);
    }

    #[test]
    fn extended_range_is_not_clamped() {
        let mut pixels = vec![[0.0, 0.0, 0.0, 1.0]; 3];
        pixels[2] = [4.0, 0.0, 0.0, 1.0];
        let grade = ColorEmbossGrade::new(0.0, 4.0, 100.0, 0.0).expect("grade");
        assert!(color_emboss_frame_f32(&mut pixels, 3, 1, grade));
        assert!(pixels[1][0] > 1.0);
    }

    #[test]
    fn color_emboss_projects_signed_channels_and_mixes_straight_colour() {
        let grade = ColorEmbossGrade::new(0., 1., 100., 0.25).unwrap();
        for alpha in [1e-12, 1. / 65535., 0.25, 1.] {
            let mut pixels = [
                [45., -17., 99., 0.],
                [1., 2., 3., alpha],
                [1., 0., -2., 0.5],
            ];
            assert!(color_emboss_frame_f32(&mut pixels, 3, 1, grade));
            // Right associated RGB is (0.5,0,-1). The horizontal derivative
            // is four times this vector; the 1/4 gain cancels that factor.
            assert_eq!(pixels[1], [1., 0.875, 0.375, alpha]);
            assert_eq!(pixels[0], [0.; 4]);
        }
        let mut vertical = [[0., 0., 0., 1.], [0., 0., 0., 0.25], [1., 0., -2., 1.]];
        let from_below = ColorEmbossGrade::new(90., 1., 100., 0.).unwrap();
        assert!(color_emboss_frame_f32(&mut vertical, 1, 3, from_below));
        assert_eq!(vertical[1], [-0.5, 0.5, 2.5, 0.25]);
    }

    #[test]
    fn color_emboss_wide_frame_advances_and_matches_a_padded_region() {
        let width = 8193;
        let mut pixels: Vec<_> = (0..width * 5)
            .map(|i| [(i % 17) as f32 / 7., (i % 11) as f32 / 5., -0.2, 0.75])
            .collect();
        let mut region: Vec<_> = pixels
            .chunks_exact(width)
            .skip(1)
            .take(3)
            .flat_map(|row| row[4095..4098].iter().copied())
            .collect();
        let grade = ColorEmbossGrade::new(31., 2., 200., 0.25).unwrap();
        assert!(color_emboss_frame_f32(&mut region, 3, 3, grade));
        let mut calls = 0;
        let status = apply_color_emboss_f32_controlled(&mut pixels, width, 5, grade, &mut || {
            calls += 1;
            if calls > 32 {
                Err("row loop did not advance")
            } else {
                Ok(())
            }
        });
        assert_eq!(status, Ok(true));
        assert_eq!(region[4], pixels[2 * width + 4096]);
        assert!(pixels.iter().all(|p| p[3] == 0.75));
    }

    #[test]
    fn color_emboss_cancellation_and_invalid_extents_preserve_input() {
        let source = vec![[0.25, 0.75, 2., 0.5]; 8193];
        let mut pixels = source.clone();
        let active = ColorEmbossGrade::new(90., 1., 100., 0.).unwrap();
        for (w, h) in [(0, 1), (1, 0), (4097, 2), (usize::MAX, 2)] {
            assert!(!color_emboss_frame_f32(&mut pixels, w, h, active));
        }
        let mut calls = 0;
        let status = apply_color_emboss_f32_controlled(&mut pixels, 8193, 1, active, &mut || {
            calls += 1;
            if calls == 2 {
                Err("cancelled")
            } else {
                Ok(())
            }
        });
        assert_eq!(status, Err("cancelled"));
        assert_eq!(pixels, source);
        assert_eq!(active.plan().scratch_bytes(u32::MAX, u32::MAX), usize::MAX);
    }

    #[test]
    fn color_emboss_zero_gain_and_identity_require_no_snapshot() {
        for (height, contrast) in [(0., 100.), (1000., 0.)] {
            let flat = ColorEmbossGrade::new(45., height, contrast, 0.25).unwrap();
            assert_eq!(flat.plan().scratch_bytes(1920, 1080), 0);
            let mut pixels = [[1.5, -0.5, 0., 0.25], [3., 4., 5., 0.]];
            assert!(color_emboss_frame_f32(&mut pixels, 1, 1, flat));
            assert_eq!(pixels, [[0.75, 0.25, 0.375, 0.25], [3., 4., 5., 0.]]);
        }
        let bypass = ColorEmbossGrade::new(45., 1000., 32767., 1. - 5e-7).unwrap();
        assert_eq!(bypass.plan().scratch_bytes(1920, 1080), 0);
        assert_eq!(bypass.spatial_uniforms()[0][3], 1.);
        let mut hidden = [[2., 3., 4., 0.]];
        assert!(color_emboss_frame_f32(&mut hidden, 1, 1, bypass));
        assert_eq!(hidden, [[2., 3., 4., 0.]]);
    }

    #[test]
    fn gpu_controls_round_trip() {
        let grade = ColorEmbossGrade::new(90.0, 2.0, 150.0, 0.25).expect("grade");
        let controls = grade.gpu_controls();
        assert!(controls[0].abs() < 1.0e-6);
        assert!((controls[1] - 1.0).abs() < 1.0e-6);
        assert!((controls[2] - 2.0 * 0.25 * 1.5).abs() < 1.0e-6);
        assert_eq!(controls[3], 0.25);
    }
}
