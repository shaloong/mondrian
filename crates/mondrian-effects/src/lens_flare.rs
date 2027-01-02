//! Lens flare: a screen-space light emission added on top of the source frame.
//!
//! The effect list specifies only the flare centre, its brightness, the lens
//! type (three presets, as the list's menu of three values implies) and the
//! blend with the original. The flare geometry itself is not specified, so the
//! model here is deliberately explicit and documented:
//!
//! * the light source sits at the author's centre, drawn as a bright core with
//!   a gaussian falloff plus a horizontal anamorphic streak;
//! * ghost discs are placed on the line through the light and the frame centre,
//!   at the signed fractions listed by the lens type, which is how real
//!   multi-element lenses draw internal reflections;
//! * light is additive in straight colour. Coverage scales the resulting
//!   radiance once at composition, including across a faint matte edge.
//!
//! The lens types differ only in ghost layout and tint: `zoom_50_300` draws the
//! widest set of ghosts (a zoom lens has the most elements), `prime_35` draws a
//! tighter, warmer set, and `prime_105` draws two large, faint ghosts with long
//! anamorphic streaks. All numbers are relative to `min(width, height)`, so the
//! flare keeps its proportions on any frame size.

mod projection;

/// Largest accepted brightness, in percent, mirroring the effect list.
pub const LENS_FLARE_MAX_BRIGHTNESS_PERCENT: f32 = 300.0;

/// A ghost disc of a lens type.
#[derive(Clone, Copy, Debug)]
struct Ghost {
    /// Signed offset from the optical centre along the vector to the
    /// light, plus one. Values below one lie opposite the source.
    position: f32,
    /// Radius as a fraction of the frame's smaller dimension.
    radius: f32,
    /// Linear-light tint of the reflection.
    tint: [f32; 3],
}

/// The lens presets the effect list exposes as a three-value menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LensFlareType {
    /// Menu value 1: the widest ghost train, cool highlights.
    Zoom50To300,
    /// Menu value 2: fewer ghosts, warmer reflections.
    Prime35,
    /// Menu value 3: two large faint ghosts and long streaks.
    Prime105,
}

impl LensFlareType {
    /// Menu value used by the effect list.
    #[must_use]
    pub const fn menu_index(self) -> i64 {
        match self {
            Self::Zoom50To300 => 1,
            Self::Prime35 => 2,
            Self::Prime105 => 3,
        }
    }

    /// Stable authoring key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Zoom50To300 => "zoom_50_300",
            Self::Prime35 => "prime_35",
            Self::Prime105 => "prime_105",
        }
    }

    /// Parses an authoring key back into a lens type.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "zoom_50_300" => Some(Self::Zoom50To300),
            "prime_35" => Some(Self::Prime35),
            "prime_105" => Some(Self::Prime105),
            _ => None,
        }
    }

    /// Parses the effect list's menu value.
    #[must_use]
    pub const fn from_menu(menu: i64) -> Option<Self> {
        match menu {
            1 => Some(Self::Zoom50To300),
            2 => Some(Self::Prime35),
            3 => Some(Self::Prime105),
            _ => None,
        }
    }

    /// Compact code used by the GPU uniform block.
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Zoom50To300 => 1,
            Self::Prime35 => 2,
            Self::Prime105 => 3,
        }
    }

    /// Number of reflections to price for this optical layout.
    pub fn ghost_count(self) -> u32 {
        self.ghosts().len() as u32
    }

    fn ghosts(self) -> &'static [Ghost] {
        match self {
            // A wide zoom has many weak elements, so the train is long and the
            // reflections are small and cool.
            Self::Zoom50To300 => &[
                Ghost {
                    position: 0.45,
                    radius: 0.030,
                    tint: [0.55, 0.70, 1.00],
                },
                Ghost {
                    position: 0.95,
                    radius: 0.016,
                    tint: [0.70, 0.85, 1.00],
                },
                Ghost {
                    position: 1.40,
                    radius: 0.055,
                    tint: [0.45, 0.75, 0.95],
                },
                Ghost {
                    position: 1.85,
                    radius: 0.022,
                    tint: [0.80, 0.90, 1.00],
                },
                Ghost {
                    position: 2.35,
                    radius: 0.070,
                    tint: [0.35, 0.55, 0.90],
                },
            ],
            // A fast prime has fewer, warmer elements.
            Self::Prime35 => &[
                Ghost {
                    position: 0.55,
                    radius: 0.045,
                    tint: [1.00, 0.75, 0.35],
                },
                Ghost {
                    position: 1.15,
                    radius: 0.024,
                    tint: [1.00, 0.60, 0.25],
                },
                Ghost {
                    position: 1.70,
                    radius: 0.080,
                    tint: [0.95, 0.55, 0.30],
                },
            ],
            // A long telephoto spreads a wide, faint ring far from the source.
            Self::Prime105 => &[
                Ghost {
                    position: 0.80,
                    radius: 0.120,
                    tint: [0.85, 0.85, 1.00],
                },
                Ghost {
                    position: 1.60,
                    radius: 0.180,
                    tint: [0.70, 0.80, 1.00],
                },
            ],
        }
    }

    /// Core radius as a fraction of the smaller frame dimension.
    fn core_radius(self) -> f32 {
        match self {
            Self::Zoom50To300 => 0.045,
            Self::Prime35 => 0.060,
            Self::Prime105 => 0.035,
        }
    }

    /// Anamorphic streak half-length as a fraction of the frame width.
    fn streak_length(self) -> f32 {
        match self {
            Self::Zoom50To300 => 0.35,
            Self::Prime35 => 0.25,
            Self::Prime105 => 0.55,
        }
    }

    /// Anamorphic streak thickness as a fraction of the smaller dimension.
    fn streak_thickness(self) -> f32 {
        match self {
            Self::Zoom50To300 => 0.012,
            Self::Prime35 => 0.008,
            Self::Prime105 => 0.010,
        }
    }

    /// Tint of the central core.
    fn core_tint(self) -> [f32; 3] {
        match self {
            Self::Zoom50To300 => [0.95, 0.97, 1.00],
            Self::Prime35 => [1.00, 0.92, 0.78],
            Self::Prime105 => [1.00, 0.96, 0.90],
        }
    }
}

/// Rejected author values for the lens flare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LensFlareError {
    /// The brightness is not a finite value inside `0..=300`.
    Brightness,
    /// The blend is not a finite value inside `0..=1`.
    Blend,
    /// The centre is not finite.
    Centre,
}

impl core::fmt::Display for LensFlareError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let message = match self {
            Self::Brightness => "lens flare brightness must be within 0..=300 percent",
            Self::Blend => "lens flare blend must be within 0..=1",
            Self::Centre => "lens flare centre must be finite",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for LensFlareError {}

/// Authored lens flare parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LensFlareGrade {
    brightness: f32,
    blend_with_original: f32,
    centre: [f32; 2],
    lens: LensFlareType,
    reference_grid: Option<[u32; 2]>,
}

impl LensFlareGrade {
    /// Builds a grade, rejecting values outside the declared ranges.
    pub fn new(
        brightness_percent: f32,
        blend_with_original: f32,
        centre: [f32; 2],
        lens: LensFlareType,
    ) -> Result<Self, LensFlareError> {
        if !brightness_percent.is_finite()
            || !(0.0..=LENS_FLARE_MAX_BRIGHTNESS_PERCENT).contains(&brightness_percent)
        {
            return Err(LensFlareError::Brightness);
        }
        if !blend_with_original.is_finite() || !(0.0..=1.0).contains(&blend_with_original) {
            return Err(LensFlareError::Blend);
        }
        if !centre[0].is_finite() || !centre[1].is_finite() {
            return Err(LensFlareError::Centre);
        }
        Ok(Self {
            brightness: brightness_percent / 100.0,
            blend_with_original,
            centre,
            lens,
            reference_grid: None,
        })
    }

    pub(crate) fn with_reference_grid(mut self, grid: [u32; 2]) -> Result<Self, LensFlareError> {
        if grid.contains(&0) {
            return Err(LensFlareError::Centre);
        }
        self.reference_grid = Some(grid);
        Ok(self)
    }

    pub(crate) fn reference_grid(self) -> Option<[u32; 2]> {
        self.reference_grid
    }

    /// Light level as a multiplier where `1.0` is the list's 100 percent.
    #[must_use]
    pub const fn brightness(&self) -> f32 {
        self.brightness
    }

    /// How much of the source survives: `1.0` keeps the original frame.
    #[must_use]
    pub const fn blend_with_original(&self) -> f32 {
        self.blend_with_original
    }

    /// Flare centre in pixels.
    #[must_use]
    pub const fn centre(&self) -> [f32; 2] {
        self.centre
    }

    /// Selected lens preset.
    #[must_use]
    pub const fn lens(&self) -> LensFlareType {
        self.lens
    }

    /// A flare with no brightness or a full blend leaves the frame unchanged.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.brightness <= 1.0e-6 || self.blend_with_original >= 1.0 - 1.0e-6
    }

    /// Authored controls: `[centre_x, centre_y, brightness, blend]` and
    /// `[lens, 0, 0, 0]`.
    #[must_use]
    pub fn gpu_controls(&self) -> ([f32; 4], [f32; 4]) {
        (
            [
                self.centre[0],
                self.centre[1],
                self.brightness,
                self.blend_with_original,
            ],
            [self.lens.as_u32() as f32, 0.0, 0.0, 0.0],
        )
    }

    /// Light emitted at one pixel, before blending with the source.
    ///
    /// The result is linear light in `0..`, already scaled by the brightness.
    #[must_use]
    pub fn emission_at(&self, column: f32, row: f32, width: f32, height: f32) -> [f32; 3] {
        if width <= 0.0 || height <= 0.0 || self.brightness <= 0.0 {
            return [0.0; 3];
        }
        self.project(width, height)
            .line(row)
            .emission(column)
            .map(|light| light * self.brightness)
    }

    /// Applies the flare to one straight-alpha pixel.
    #[must_use]
    pub fn apply(
        &self,
        pixel: [f32; 4],
        column: usize,
        row: usize,
        width: usize,
        height: usize,
    ) -> [f32; 4] {
        if width == 0 || height == 0 || self.is_identity() {
            return pixel;
        }
        let mut result = pixel;
        self.project(width as f32, height as f32)
            .line(row as f32 + 0.5)
            .apply(&mut result, column as f32 + 0.5);
        result
    }
}

/// Applies the flare to a whole frame, returning whether anything changed.
#[must_use]
pub fn lens_flare_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: LensFlareGrade,
) -> bool {
    if grade.is_identity() {
        return false;
    }
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    apply_lens_flare_f32_controlled(pixels, width, height, grade, &mut checkpoint).unwrap_or(false)
}

/// Applies one projected light field in place on straight working pixels.
///
/// # Errors
///
/// Propagates whatever the checkpoint returns.
pub(crate) fn apply_lens_flare_f32_controlled<E>(
    working: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: LensFlareGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let expected = width.checked_mul(height).filter(|count| *count > 0 && *count == working.len());
    if expected.is_none() {
        return Ok(false);
    }
    if grade.is_identity() {
        return Ok(true);
    }
    checkpoint()?;
    let projection = grade.project(width as f32, height as f32);
    let rows = (16384 / width).max(1).min(height);
    crate::parallel::render_strides_controlled(
        working,
        width * rows,
        crate::parallel::worker_count(height),
        |first, band| {
            for (i, row) in band.chunks_exact_mut(width).enumerate() {
                let line = projection.line((first / width + i) as f32 + 0.5);
                if line.is_empty() {
                    continue;
                }
                for (x, pixel) in row.iter_mut().enumerate() {
                    line.apply(pixel, x as f32 + 0.5);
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
    fn lens_flare_uses_coverage_once_and_keeps_invisible_colour() {
        let grade = LensFlareGrade::new(300., 0.25, [16.5, 10.5], LensFlareType::Prime35).unwrap();
        let intensity = [
            1.85 + 0.35 * (1. + 1. + 0.95),
            1.85 * 0.92 + 0.35 * (0.75 + 0.60 + 0.55),
            1.85 * 0.78 + 0.35 * (0.35 + 0.25 + 0.30),
        ];
        for alpha in [0., 1e-22, 1. / 65535., 0.25, 1.] {
            let src = [2., -0.5, 3., alpha];
            let mut pixels = vec![src; 33 * 21];
            assert!(lens_flare_frame_f32(&mut pixels, 33, 21, grade));
            let out = pixels[10 * 33 + 16];
            assert_eq!(out, grade.apply(src, 16, 10, 33, 21));
            assert_eq!(out[3], src[3]);
            if alpha == 0. {
                assert_eq!(out, src);
            } else {
                for i in 0..3 {
                    assert!((out[i] - src[i] - intensity[i] * 2.25).abs() < 2e-6);
                }
            }
        }
    }

    #[test]
    fn lens_flare_reference_grid_projects_the_core_streak_and_ghost_train() {
        for lens in [
            LensFlareType::Zoom50To300,
            LensFlareType::Prime35,
            LensFlareType::Prime105,
        ] {
            let grade = LensFlareGrade::new(250., 0., [330., 252.], lens)
                .unwrap()
                .with_reference_grid([1024, 512])
                .unwrap();
            for y in 0..64 {
                for x in 0..256 {
                    let u = x as f32 + 0.5;
                    let v = y as f32 + 0.5;
                    let preview = grade.emission_at(u, v, 256., 64.);
                    let reference = grade.emission_at(u * 4., v * 8., 1024., 512.);
                    for (a, b) in preview.into_iter().zip(reference) {
                        assert!((a - b).abs() < 2e-6);
                    }
                }
            }
            let packet = grade.gpu_words(256, 64);
            assert_eq!(packet.len() * 4, 208);
            assert_eq!(f32::from_bits(packet[4]), 82.5);
            assert_eq!(f32::from_bits(packet[5]), 31.5);
        }
    }

    #[test]
    fn lens_flare_distant_coordinates_do_not_overflow_or_change_coverage() {
        let grade =
            LensFlareGrade::new(300., 0., [f32::MAX, -f32::MAX], LensFlareType::Zoom50To300)
                .unwrap()
                .with_reference_grid([1, 1])
                .unwrap();
        assert!(grade.gpu_words(8192, 8192).iter().all(|&w| f32::from_bits(w).is_finite()));
        let mut pixels = floor_frame(16, 8);
        let original = pixels.clone();
        assert!(lens_flare_frame_f32(&mut pixels, 16, 8, grade));
        assert_eq!(pixels, original);
    }

    #[test]
    fn lens_flare_cancellation_does_not_leave_premultiplied_pixels() {
        let original = vec![[3., -0.25, 1., 1e-6]; 128 * 192];
        let mut pixels = original.clone();
        let result =
            apply_lens_flare_f32_controlled(&mut pixels, 128, 192, grade(), &mut || Err(()));
        assert_eq!(result, Err(()));
        assert_eq!(pixels, original);
    }

    fn grade() -> LensFlareGrade {
        LensFlareGrade::new(100.0, 0.0, [16.0, 9.0], LensFlareType::Prime35).expect("valid grade")
    }

    fn floor_frame(width: usize, height: usize) -> Vec<[f32; 4]> {
        vec![[0.1, 0.1, 0.1, 1.0]; width * height]
    }

    #[test]
    fn rejects_values_outside_the_declared_ranges() {
        assert_eq!(
            LensFlareGrade::new(-1.0, 0.0, [0.0, 0.0], LensFlareType::Prime35).unwrap_err(),
            LensFlareError::Brightness
        );
        assert_eq!(
            LensFlareGrade::new(301.0, 0.0, [0.0, 0.0], LensFlareType::Prime35).unwrap_err(),
            LensFlareError::Brightness
        );
        assert_eq!(
            LensFlareGrade::new(100.0, 1.5, [0.0, 0.0], LensFlareType::Prime35).unwrap_err(),
            LensFlareError::Blend
        );
        assert_eq!(
            LensFlareGrade::new(100.0, 0.0, [f32::NAN, 0.0], LensFlareType::Prime35).unwrap_err(),
            LensFlareError::Centre
        );
    }

    #[test]
    fn menu_keys_and_codes_round_trip() {
        for lens in [
            LensFlareType::Zoom50To300,
            LensFlareType::Prime35,
            LensFlareType::Prime105,
        ] {
            assert_eq!(LensFlareType::from_key(lens.key()), Some(lens));
            assert_eq!(LensFlareType::from_menu(lens.menu_index()), Some(lens));
            assert_eq!(lens.as_u32() as i64, lens.menu_index());
        }
        assert_eq!(LensFlareType::from_menu(0), None);
        assert_eq!(LensFlareType::from_menu(4), None);
        assert_eq!(LensFlareType::from_key("wide"), None);
    }

    #[test]
    fn a_zero_brightness_or_full_blend_is_the_identity() {
        let dark = LensFlareGrade::new(0.0, 0.0, [16.0, 9.0], LensFlareType::Prime35).unwrap();
        assert!(dark.is_identity());
        let kept = LensFlareGrade::new(100.0, 1.0, [16.0, 9.0], LensFlareType::Prime35).unwrap();
        assert!(kept.is_identity());

        let mut frame = floor_frame(32, 18);
        let original = frame.clone();
        assert!(!lens_flare_frame_f32(&mut frame, 32, 18, dark));
        assert_eq!(frame, original);
        assert!(!lens_flare_frame_f32(&mut frame, 32, 18, kept));
        assert_eq!(frame, original);
    }

    #[test]
    fn the_core_brightens_the_light_centre() {
        let mut frame = floor_frame(32, 18);
        assert!(lens_flare_frame_f32(&mut frame, 32, 18, grade()));
        let centre = frame[9 * 32 + 16];
        assert!(centre[0] > 1.0, "core should be bright, got {centre:?}");
        assert!(centre[3] <= 1.0 + 1.0e-6);
    }

    #[test]
    fn emission_falls_off_away_from_the_light() {
        let grade = grade();
        let (width, height) = (64.0_f32, 36.0_f32);
        let near = grade.emission_at(16.5, 9.5, width, height)[0];
        let far = grade.emission_at(60.5, 30.5, width, height)[0];
        assert!(near > far, "near {near} should exceed far {far}");
        assert_eq!(far, 0.0, "a corner far from every element stays untouched");
    }

    #[test]
    fn brightness_scales_the_emission_linearly() {
        let dim = LensFlareGrade::new(50.0, 0.0, [16.0, 9.0], LensFlareType::Prime35).unwrap();
        let bright = LensFlareGrade::new(200.0, 0.0, [16.0, 9.0], LensFlareType::Prime35).unwrap();
        let dim_emission = dim.emission_at(20.0, 11.0, 64.0, 36.0);
        let bright_emission = bright.emission_at(20.0, 11.0, 64.0, 36.0);
        for channel in 0..3 {
            assert!(
                (bright_emission[channel] - 4.0 * dim_emission[channel]).abs() <= 1.0e-5,
                "channel {channel} should scale by four"
            );
        }
    }

    #[test]
    fn ghosts_appear_on_the_line_through_the_frame_centre() {
        // A light above the frame centre (32, 36) puts a ghost at 0.55 along the
        // axis, which lands below the centre: 36 + (-32) * (0.55 - 1) = 50.4.
        let grade = LensFlareGrade::new(100.0, 0.0, [32.0, 4.0], LensFlareType::Prime35).unwrap();
        let on_axis = grade.emission_at(32.0, 50.4, 64.0, 72.0);
        let off_axis = grade.emission_at(12.0, 50.4, 64.0, 72.0);
        assert!(
            on_axis[2] > 0.0,
            "the ghost disc should emit on the axis: {on_axis:?}"
        );
        assert!(
            off_axis[2] < 1.0e-6,
            "outside the disc only the gaussian core remains: {off_axis:?}"
        );
    }

    #[test]
    fn lens_types_draw_different_flares() {
        let zoom =
            LensFlareGrade::new(100.0, 0.0, [16.0, 9.0], LensFlareType::Zoom50To300).unwrap();
        let tele = LensFlareGrade::new(100.0, 0.0, [16.0, 9.0], LensFlareType::Prime105).unwrap();
        let mut zoom_frame = floor_frame(64, 36);
        let mut tele_frame = floor_frame(64, 36);
        assert!(lens_flare_frame_f32(&mut zoom_frame, 64, 36, zoom));
        assert!(lens_flare_frame_f32(&mut tele_frame, 64, 36, tele));
        assert_ne!(
            zoom_frame, tele_frame,
            "each lens preset must draw its own flare"
        );
    }

    #[test]
    fn transparent_pixels_stay_transparent() {
        let mut frame = vec![[0.0_f32, 0.0, 0.0, 0.0]; 32 * 18];
        assert!(lens_flare_frame_f32(&mut frame, 32, 18, grade()));
        for (index, pixel) in frame.iter().enumerate() {
            assert_eq!(pixel[3], 0.0, "pixel {index} invented coverage: {pixel:?}");
            assert_eq!(
                *pixel,
                [0.0, 0.0, 0.0, 0.0],
                "pixel {index} glowed: {pixel:?}"
            );
        }
    }

    #[test]
    fn blending_keeps_the_authored_share_of_the_source() {
        let kept = LensFlareGrade::new(100.0, 0.5, [16.0, 9.0], LensFlareType::Prime35).unwrap();
        let full = LensFlareGrade::new(100.0, 0.0, [16.0, 9.0], LensFlareType::Prime35).unwrap();
        let mut blended = floor_frame(32, 18);
        let mut flared = floor_frame(32, 18);
        assert!(lens_flare_frame_f32(&mut blended, 32, 18, kept));
        assert!(lens_flare_frame_f32(&mut flared, 32, 18, full));
        let index = 9 * 32 + 16;
        let expected = flared[index][0] * 0.5 + 0.1 * 0.5;
        assert!(
            (blended[index][0] - expected).abs() <= 1.0e-4,
            "got {} expected {expected}",
            blended[index][0]
        );
    }

    #[test]
    fn extended_range_sources_are_not_clamped() {
        let mut frame = vec![[0.0_f32, 0.0, 0.0, 1.0]; 32 * 18];
        frame[9 * 32 + 16] = [4.0, 0.0, 0.0, 1.0];
        assert!(lens_flare_frame_f32(&mut frame, 32, 18, grade()));
        assert!(
            frame[9 * 32 + 16][0] > 4.0,
            "flare light adds to HDR sources"
        );
    }

    #[test]
    fn the_gpu_controls_carry_every_author_value() {
        let grade = LensFlareGrade::new(250.0, 0.25, [3.5, 4.5], LensFlareType::Prime105).unwrap();
        let (params, extra) = grade.gpu_controls();
        assert!((params[0] - 3.5).abs() <= f32::EPSILON);
        assert!((params[1] - 4.5).abs() <= f32::EPSILON);
        assert!((params[2] - 2.5).abs() <= f32::EPSILON);
        assert!((params[3] - 0.25).abs() <= f32::EPSILON);
        assert!((extra[0] - 3.0).abs() <= f32::EPSILON);
    }

    #[test]
    fn a_mismatched_geometry_reports_no_change() {
        let mut frame = floor_frame(8, 8);
        assert!(!lens_flare_frame_f32(&mut frame, 8, 17, grade()));
    }

    #[test]
    fn the_flare_is_deterministic() {
        let mut first = floor_frame(32, 18);
        let mut second = floor_frame(32, 18);
        assert!(lens_flare_frame_f32(&mut first, 32, 18, grade()));
        assert!(lens_flare_frame_f32(&mut second, 32, 18, grade()));
        assert_eq!(first, second);
    }
}
