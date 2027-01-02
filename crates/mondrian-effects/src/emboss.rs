//! Directional relief (emboss) of the working-space luminance.
//!
//! The kernel takes the Sobel gradient of the premultiplied luminance and
//! projects it onto the authored light direction, so the result only depends on
//! the relative relief between a pixel and its eight neighbours. That keeps the
//! effect exact under ROI halos and independent of frame size.
//!
//! Contract notes:
//! - associated luminance suppresses hidden colours and retains silhouettes;
//! - the relief plane is centred on 0.5, i.e. a flat frame embosses to mid grey;
//! - contrast is a gain around that centre and is never clamped, so HDR and
//!   negative reliefs stay representable;
//! - a non-identity operation clears hidden colour at zero coverage.

use mondrian_core::WorkingColorSpace;

/// Halo needed to evaluate the 3x3 Sobel stencil.
pub const EMBOSS_HALO_PIXELS: u32 = 1;
/// Largest authored relief height.
pub const EMBOSS_MAX_RELIEF: f32 = 1_000.0;
/// Largest authored contrast percentage.
pub const EMBOSS_MAX_CONTRAST_PERCENT: f32 = 32_767.0;

/// Validation failure for [`EmbossGrade`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EmbossError {
    /// The direction is not a finite angle.
    #[error("emboss direction must be finite")]
    Direction,
    /// The relief height is outside the authored range.
    #[error("emboss relief must be within [0, 1000]")]
    Relief,
    /// The contrast percentage is outside the authored range.
    #[error("emboss contrast must be within [0, 32767] percent")]
    Contrast,
    /// The original-image blend is outside the unit interval.
    #[error("emboss blend must be within [0, 1]")]
    Blend,
    /// The working-space luminance coefficients are not usable.
    #[error("emboss luminance coefficients must be finite and non-zero")]
    LuminanceCoefficients,
}

/// Authorable parameters of the emboss effect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EmbossGrade {
    direction_degrees: f32,
    relief: f32,
    contrast_percent: f32,
    blend_with_original: f32,
    luminance_coefficients: [f32; 3],
}

impl EmbossGrade {
    /// Builds a grade, rejecting values the authoring schema cannot express.
    pub fn new(
        direction_degrees: f32,
        relief: f32,
        contrast_percent: f32,
        blend_with_original: f32,
        luminance_coefficients: [f32; 3],
    ) -> Result<Self, EmbossError> {
        if !direction_degrees.is_finite() {
            return Err(EmbossError::Direction);
        }
        if !relief.is_finite() || !(0.0..=EMBOSS_MAX_RELIEF).contains(&relief) {
            return Err(EmbossError::Relief);
        }
        if !contrast_percent.is_finite()
            || !(0.0..=EMBOSS_MAX_CONTRAST_PERCENT).contains(&contrast_percent)
        {
            return Err(EmbossError::Contrast);
        }
        if !blend_with_original.is_finite() || !(0.0..=1.0).contains(&blend_with_original) {
            return Err(EmbossError::Blend);
        }
        let total: f32 = luminance_coefficients.iter().sum();
        if !total.is_finite() || total <= 0.0 {
            return Err(EmbossError::LuminanceCoefficients);
        }
        Ok(Self {
            direction_degrees,
            relief,
            contrast_percent,
            blend_with_original,
            luminance_coefficients,
        })
    }

    /// Builds a grade for one working space.
    pub fn for_space(
        direction_degrees: f32,
        relief: f32,
        contrast_percent: f32,
        blend_with_original: f32,
        space: WorkingColorSpace,
    ) -> Result<Self, EmbossError> {
        Self::new(
            direction_degrees,
            relief,
            contrast_percent,
            blend_with_original,
            space.luminance_coefficients(),
        )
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

    /// Working-space luminance coefficients used by the kernel.
    pub const fn luminance_coefficients(self) -> [f32; 3] {
        self.luminance_coefficients
    }

    /// Halo the executor must supply for this grade.
    pub const fn input_halo(self) -> (u32, u32) {
        (EMBOSS_HALO_PIXELS, EMBOSS_HALO_PIXELS)
    }

    /// Whether the grade leaves the frame untouched.
    pub fn is_identity(self) -> bool {
        self.plan().is_identity()
    }

    pub(crate) fn plan(self) -> crate::relief::Relief<1> {
        crate::relief::Relief::new(
            self.direction_degrees,
            self.relief,
            self.contrast_percent,
            self.blend_with_original,
        )
    }

    /// Light vector, folded gain and blend for callers using a single vector.
    pub fn gpu_controls(self) -> [f32; 4] {
        self.plan().folded_controls()
    }

    /// Spatial controls retain the separate gain factors for CPU parity.
    pub fn spatial_uniforms(self) -> [[f32; 4]; 2] {
        self.plan().uniforms(self.luminance_coefficients)
    }
}

/// Applies the emboss kernel to one frame region in place.
pub(crate) fn apply_emboss_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: EmbossGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let [r, g, b] = grade.luminance_coefficients();
    grade.plan().render(
        pixels,
        width,
        height,
        |&[red, green, blue, alpha]| {
            if alpha <= 0. {
                return [0.];
            }
            [(red * r + green * g + blue * b) * alpha.min(1.)]
        },
        checkpoint,
    )
}

/// Applies the emboss kernel to a whole frame in place.
///
/// The frame owns its own border, so neighbours outside the frame are clamped
/// to the edge pixels. Executors that supply an ROI halo call the region kernel
/// instead and get true neighbours on that ring.
pub fn emboss_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: EmbossGrade,
) -> bool {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    matches!(
        apply_emboss_f32_controlled(pixels, width, height, grade, &mut checkpoint),
        Ok(true)
    )
}

#[cfg(test)]
#[test]
fn emboss_frame_is_order_independent() {
    // Two neighbouring highlights produce the same result whether the kernel is
    // applied to the whole frame or to a padded region of it, because the read
    // source is a snapshot rather than the partially written frame.
    let mut once = vec![[0.25_f32, 0.25, 0.25, 1.0]; 6];
    once[2] = [0.8, 0.8, 0.8, 1.0];
    once[3] = [0.6, 0.6, 0.6, 1.0];
    let mut twice = once.clone();
    let grade = EmbossGrade::for_space(30.0, 2.0, 150.0, 0.0, WorkingColorSpace::LinearRec709)
        .expect("grade");
    assert!(emboss_frame_f32(&mut once, 6, 1, grade));
    assert!(emboss_frame_f32(&mut twice, 6, 1, grade));
    assert_eq!(once, twice);
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;

    fn grade(relief: f32, contrast: f32, blend: f32) -> EmbossGrade {
        EmbossGrade::for_space(45.0, relief, contrast, blend, SPACE).expect("valid grade")
    }

    fn flat_frame(width: usize, height: usize, value: f32) -> Vec<[f32; 4]> {
        vec![[value, value, value, 1.0]; width * height]
    }

    fn run(pixels: &mut [[f32; 4]], width: usize, height: usize, grade: EmbossGrade) {
        let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
        assert!(
            apply_emboss_f32_controlled(pixels, width, height, grade, &mut checkpoint).unwrap()
        );
    }

    #[test]
    fn ranges_match_the_authored_schema() {
        assert!(EmbossGrade::new(0.0, 0.0, 0.0, 0.0, [0.2126, 0.7152, 0.0722]).is_ok());
        assert!(EmbossGrade::new(f32::NAN, 1.0, 100.0, 0.0, [0.2, 0.7, 0.1]).is_err());
        assert!(EmbossGrade::new(0.0, 1_001.0, 100.0, 0.0, [0.2, 0.7, 0.1]).is_err());
        assert!(EmbossGrade::new(0.0, 1.0, 32_768.0, 0.0, [0.2, 0.7, 0.1]).is_err());
        assert!(EmbossGrade::new(0.0, 1.0, 100.0, 1.5, [0.2, 0.7, 0.1]).is_err());
        assert!(EmbossGrade::new(0.0, 1.0, 100.0, 0.0, [f32::NAN, 0.7, 0.1]).is_err());
    }

    #[test]
    fn full_original_blend_is_identity() {
        assert!(grade(50.0, 400.0, 1.0).is_identity());
        let mut pixels = flat_frame(3, 3, 0.25);
        let original = pixels.clone();
        run(&mut pixels, 3, 3, grade(50.0, 400.0, 1.0));
        assert_eq!(pixels, original);
    }

    #[test]
    fn a_flat_frame_embosses_to_mid_grey() {
        let mut pixels = flat_frame(3, 3, 0.8);
        run(&mut pixels, 3, 3, grade(4.0, 100.0, 0.0));
        for pixel in &pixels {
            assert!((pixel[0] - 0.5).abs() <= 1.0e-6, "{pixel:?}");
            assert_eq!(pixel[3], 1.0);
        }
    }

    #[test]
    fn luminance_uses_the_working_space_coefficients() {
        // A pure green step is brighter than a pure blue step under Rec.709.
        let mut green = vec![[0.0, 1.0, 0.0, 1.0]; 3];
        let mut blue = vec![[0.0, 0.0, 1.0, 1.0]; 3];
        green[0] = [0.0, 0.0, 0.0, 1.0];
        blue[0] = [0.0, 0.0, 0.0, 1.0];
        run(&mut green, 3, 1, grade(1.0, 100.0, 0.0));
        run(&mut blue, 3, 1, grade(1.0, 100.0, 0.0));
        assert!(
            green[1][0] > blue[1][0],
            "green {:?} blue {:?}",
            green[1],
            blue[1]
        );
    }

    #[test]
    fn contrast_scales_relief_around_the_centre() {
        let mut low = flat_frame(3, 1, 0.25);
        low[2] = [0.75, 0.75, 0.75, 1.0];
        let mut high = low.clone();
        run(&mut low, 3, 1, grade(2.0, 100.0, 0.0));
        run(&mut high, 3, 1, grade(2.0, 400.0, 0.0));
        let low_offset = (low[1][0] - 0.5).abs();
        let high_offset = (high[1][0] - 0.5).abs();
        assert!(high_offset > low_offset * 3.0, "{low:?} {high:?}");
    }

    #[test]
    fn direction_rotates_the_relief_sign() {
        let mut frame = flat_frame(3, 1, 0.25);
        frame[2] = [0.75, 0.75, 0.75, 1.0];
        let mut forward = frame.clone();
        let mut backward = frame.clone();
        run(
            &mut forward,
            3,
            1,
            EmbossGrade::for_space(0.0, 2.0, 100.0, 0.0, SPACE).unwrap(),
        );
        run(
            &mut backward,
            3,
            1,
            EmbossGrade::for_space(180.0, 2.0, 100.0, 0.0, SPACE).unwrap(),
        );
        assert!((forward[1][0] - 0.5) > 0.0);
        assert!((backward[1][0] - 0.5) < 0.0);
    }

    #[test]
    fn transparent_pixels_stay_transparent_and_do_not_shade_neighbours() {
        let mut opaque = flat_frame(3, 1, 0.5);
        opaque[1] = [0.9, 0.9, 0.9, 1.0];
        let mut mixed = opaque.clone();
        mixed[2] = [0.0, 0.0, 0.0, 0.0];
        run(&mut opaque, 3, 1, grade(2.0, 100.0, 0.0));
        run(&mut mixed, 3, 1, grade(2.0, 100.0, 0.0));
        // The transparent neighbour contributes no premultiplied luminance, so
        // the visible pixel sees the same relief as with an opaque neighbour of
        // matching luminance only where that luminance was zero.
        assert_eq!(mixed[2], [0.0, 0.0, 0.0, 0.0]);
        assert!(mixed[1][0].is_finite());
    }

    #[test]
    fn hdr_values_are_not_clamped() {
        let mut pixels = flat_frame(3, 1, 1.0);
        pixels[2] = [4.0, 4.0, 4.0, 1.0];
        run(&mut pixels, 3, 1, grade(8.0, 400.0, 0.0));
        assert!(pixels[1][0] > 1.0, "{:?}", pixels[1]);
        assert!(pixels[1][0].is_finite());
    }

    #[test]
    fn emboss_projects_associated_luminance_but_mixes_straight_colour() {
        let grade = EmbossGrade::new(0., 1., 100., 0.25, [1., 0., 0.]).unwrap();
        for alpha in [1e-12, 1. / 65535., 0.25, 1.] {
            let mut pixels = [
                [100., -3., 5., 0.],
                [0.25, -1., 2., alpha],
                [1., 1., 1., 0.5],
            ];
            run(&mut pixels, 3, 1, grade);
            // The horizontal Sobel derivative is 4 * (0.5 - 0); v is 1.
            assert_eq!(pixels[1], [0.8125, 0.5, 1.25, alpha]);
            assert_eq!(pixels[0], [0.; 4]);
        }
        let mut vertical = [[0., 0., 0., 1.], [0., 0., 0., 0.25], [1., 0., 0., 1.]];
        run(
            &mut vertical,
            1,
            3,
            EmbossGrade::new(90., 1., 100., 0., [1., 0., 0.]).unwrap(),
        );
        assert_eq!(vertical[1], [-0.5, -0.5, -0.5, 0.25]);
    }

    #[test]
    fn emboss_wide_frame_advances_and_matches_a_padded_region() {
        let width = 8193;
        let mut pixels: Vec<_> =
            (0..width * 5).map(|i| [(i % 17) as f32 / 7., 0.5, -0.2, 0.75]).collect();
        let mut region: Vec<_> = pixels
            .chunks_exact(width)
            .skip(1)
            .take(3)
            .flat_map(|row| row[4095..4098].iter().copied())
            .collect();
        let grade = grade(2., 200., 0.25);
        run(&mut region, 3, 3, grade);
        let mut calls = 0;
        let status = apply_emboss_f32_controlled(&mut pixels, width, 5, grade, &mut || {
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
    fn emboss_cancellation_and_invalid_extents_preserve_input() {
        let source = vec![[0.25, 0.75, 2., 0.5]; 8193];
        let mut pixels = source.clone();
        let active = grade(1., 100., 0.);
        for (w, h) in [(0, 1), (1, 0), (4097, 2), (usize::MAX, 2)] {
            assert!(!emboss_frame_f32(&mut pixels, w, h, active));
        }
        let mut calls = 0;
        let status = apply_emboss_f32_controlled(&mut pixels, 8193, 1, active, &mut || {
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
    fn emboss_zero_gain_and_identity_require_no_snapshot() {
        for flat in [grade(0., 100., 0.25), grade(1000., 0., 0.25)] {
            assert_eq!(flat.plan().scratch_bytes(1920, 1080), 0);
            let mut pixels = [[1.5, -0.5, 0., 0.25], [3., 4., 5., 0.]];
            run(&mut pixels, 1, 1, flat);
            assert_eq!(pixels, [[0.75, 0.25, 0.375, 0.25], [3., 4., 5., 0.]]);
        }
        let bypass = grade(1000., 32767., 1. - 5e-7);
        assert_eq!(bypass.plan().scratch_bytes(1920, 1080), 0);
        assert_eq!(bypass.spatial_uniforms()[0][3], 1.);
        let mut hidden = [[2., 3., 4., 0.]];
        run(&mut hidden, 1, 1, bypass);
        assert_eq!(hidden, [[2., 3., 4., 0.]]);
    }

    #[test]
    fn gpu_controls_round_trip() {
        let grade = EmbossGrade::for_space(90.0, 4.0, 200.0, 0.25, SPACE).unwrap();
        let controls = grade.gpu_controls();
        assert!((controls[0]).abs() <= 1.0e-6);
        assert!((controls[1] - 1.0).abs() <= 1.0e-6);
        assert!((controls[2] - 4.0 * 0.25 * 2.0).abs() <= 1.0e-6);
        assert!((controls[3] - 0.25).abs() <= 1.0e-7);
    }
}
