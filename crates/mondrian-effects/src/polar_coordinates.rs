//! Polar coordinates (rectangular <-> polar) effect kernel.
//!
//! The effect reinterprets the frame in the other coordinate pair. In the
//! rectangular to polar direction the column of a pixel becomes the angle around
//! the frame centre and its row becomes the radius, so the top row collapses onto
//! the centre pixel and the bottom row wraps into a full ring. The polar to
//! rectangular direction is the inverse: the angle across the frame is read from
//! the pixel's direction and the row is read as the radius.
//!
//! Both directions are inverse mappings: the kernel computes where each output
//! pixel comes from and samples the snapshot of the source frame, so the result
//! never depends on the processing order. Colour is sampled on premultiplied
//! values and converted back to the straight-alpha contract, and extended-range
//! values pass through without clamping.

mod projection;

#[cfg(test)]
use crate::resample::sample_bilinear_clamped;
use projection::UNIT;

/// Which coordinate pair the frame is converted into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolarConversion {
    /// Read the column as an angle and the row as a radius.
    RectToPolar,
    /// Read the direction as an angle and the distance as a radius.
    PolarToRect,
}

impl PolarConversion {
    /// Maps the authored menu value (1 = rectangular to polar, 2 = the inverse).
    pub fn from_menu(value: i64) -> Option<Self> {
        match value {
            1 => Some(Self::RectToPolar),
            2 => Some(Self::PolarToRect),
            _ => None,
        }
    }

    /// The option key authored by the parameter schema.
    pub fn as_key(self) -> &'static str {
        match self {
            Self::RectToPolar => "rect_to_polar",
            Self::PolarToRect => "polar_to_rect",
        }
    }

    /// Resolves the option key authored by the parameter schema.
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "rect_to_polar" => Some(Self::RectToPolar),
            "polar_to_rect" => Some(Self::PolarToRect),
            _ => None,
        }
    }

    /// Packing used by the fused GPU pass.
    pub fn as_u8(self) -> u8 {
        match self {
            Self::RectToPolar => 1,
            Self::PolarToRect => 2,
        }
    }
}

/// How the source is sampled at the computed position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolarInterpolation {
    /// Copy the nearest texel.
    Nearest,
    /// Interpolate the four surrounding texels.
    Bilinear,
}

impl PolarInterpolation {
    /// Maps the authored menu value (0 = nearest, 1 = bilinear).
    pub fn from_menu(value: i64) -> Option<Self> {
        match value {
            0 => Some(Self::Nearest),
            1 => Some(Self::Bilinear),
            _ => None,
        }
    }

    /// The option key authored by the parameter schema.
    pub fn as_key(self) -> &'static str {
        match self {
            Self::Nearest => "nearest",
            Self::Bilinear => "bilinear",
        }
    }

    /// Resolves the option key authored by the parameter schema.
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "nearest" => Some(Self::Nearest),
            "bilinear" => Some(Self::Bilinear),
            _ => None,
        }
    }

    /// Packing used by the fused GPU pass.
    pub fn as_u8(self) -> u8 {
        match self {
            Self::Nearest => 0,
            Self::Bilinear => 1,
        }
    }
}

/// Validated author state of the polar coordinate effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PolarCoordinatesGrade {
    conversion: PolarConversion,
    interpolation: PolarInterpolation,
}

impl PolarCoordinatesGrade {
    /// Builds a grade from the two authored choices.
    pub fn new(conversion: PolarConversion, interpolation: PolarInterpolation) -> Self {
        Self { conversion, interpolation }
    }

    /// The authored conversion direction.
    pub fn conversion(self) -> PolarConversion {
        self.conversion
    }

    /// The authored sampling interpolation.
    pub fn interpolation(self) -> PolarInterpolation {
        self.interpolation
    }

    /// Authored controls. The GPU pass consumes [`Self::gpu_words`].
    pub fn gpu_controls(self) -> [f32; 4] {
        [
            f32::from(self.conversion.as_u8()),
            f32::from(self.interpolation.as_u8()),
            0.0,
            0.0,
        ]
    }
}

/// Applies the conversion to a whole frame, returning `false` when the frame
/// cannot be processed.
pub fn polar_coordinates_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: PolarCoordinatesGrade,
) -> bool {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    apply_polar_coordinates_f32_controlled(pixels, width, height, grade, &mut checkpoint)
        .unwrap_or(false)
}

/// Applies the conversion in place with an explicit cancellation checkpoint.
pub(crate) fn apply_polar_coordinates_f32_controlled<E>(
    working: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: PolarCoordinatesGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(pixel_count) = width.checked_mul(height) else {
        return Ok(false);
    };
    if pixel_count == 0 || working.len() < pixel_count || width == 0 || height == 0 {
        return Ok(false);
    }

    let frame = &mut working[..pixel_count];
    let mut source = Vec::new();
    if source.try_reserve_exact(pixel_count).is_err() {
        return Ok(false);
    }
    for chunk in frame.chunks(4096) {
        checkpoint()?;
        source.extend_from_slice(chunk);
    }
    checkpoint()?;
    let size = [width, height];
    let rows = (65536 / width).clamp(1, 32).min(height);
    crate::parallel::render_strides_controlled(
        frame,
        width * rows,
        crate::parallel::worker_count(height),
        |first, band| {
            let first_row = first / width;
            match grade.conversion {
                PolarConversion::RectToPolar => {
                    // Amortize trigonometry over rows, with no heap scratch
                    // beyond the immutable source snapshot.
                    const TILE: usize = 64;
                    for start in (0..width).step_by(TILE) {
                        let count = (width - start).min(TILE);
                        let mut rays = [[0; 2]; TILE];
                        for (i, ray) in rays[..count].iter_mut().enumerate() {
                            *ray = projection::ray(start + i, width);
                        }
                        for (i, row) in band.chunks_exact_mut(width).enumerate() {
                            for (pixel, &ray) in row[start..start + count].iter_mut().zip(&rays) {
                                let at = projection::rectangular(size, ray, first_row + i);
                                *pixel = grade.sample(&source, size, at);
                            }
                        }
                    }
                }
                PolarConversion::PolarToRect => {
                    for (i, row) in band.chunks_exact_mut(width).enumerate() {
                        for (x, pixel) in row.iter_mut().enumerate() {
                            let at = projection::polar(size, x, first_row + i);
                            *pixel = grade.sample(&source, size, at);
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

impl PolarCoordinatesGrade {
    #[inline]
    fn sample(
        self,
        source: &[[f32; 4]],
        [width, height]: [usize; 2],
        [x, y]: [i64; 2],
    ) -> [f32; 4] {
        let cyclic = self.conversion == PolarConversion::PolarToRect && width > 1;
        let x = if cyclic {
            x
        } else {
            x.clamp(0, (width - 1) as i64 * UNIT)
        };
        let y = y.clamp(0, (height - 1) as i64 * UNIT);
        if self.interpolation == PolarInterpolation::Nearest {
            let x = if cyclic && x >= width as i64 * UNIT - UNIT / 2 {
                0
            } else {
                x
            };
            return crate::resample::sample_nearest_clamped(
                source,
                width,
                height,
                x as f64 / UNIT as f64,
                y as f64 / UNIT as f64,
            );
        }
        let (u, v) = ((x >> 24) as usize, (y >> 24) as usize);
        if (x | y) & (UNIT - 1) == 0 {
            return source[v * width + u];
        }
        let right = if cyclic && u + 1 == width {
            0
        } else {
            (u + 1).min(width - 1)
        };
        let fraction = [x, y].map(|t| (t & (UNIT - 1)) as f32 / UNIT as f32);
        crate::coverage::straight_rgba_from_premultiplied(
            crate::resample::sample_associated_taps::<true>(
                source,
                width,
                [u, right],
                [v, (v + 1).min(height - 1)],
                fraction,
            ),
        )
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn polar_coordinates_wraps_the_angle_but_clamps_the_radius() {
        let (w, h) = (16, 7);
        let mut source = vec![[0., 0., 0., 1.]; w * h];
        let first = (h - 1) * w;
        source[first] = [2., -1., 3., 1.];
        source[first + w - 1] = [0., 0., 0., 1.];
        let pixel = 3 * w + 15;
        let mut nearest = source.clone();
        assert!(polar_coordinates_frame_f32(
            &mut nearest,
            w,
            h,
            grade(PolarConversion::PolarToRect, PolarInterpolation::Nearest)
        ));
        assert_eq!(nearest[pixel], source[first]);
        let mut linear = source.clone();
        assert!(polar_coordinates_frame_f32(
            &mut linear,
            w,
            h,
            grade(PolarConversion::PolarToRect, PolarInterpolation::Bilinear)
        ));
        let weight = 1. - (0.5_f64 / 7.).atan() * 16. / std::f64::consts::TAU;
        assert!((linear[pixel][0] - 2. * weight as f32).abs() < 1e-6);
        source[first] = [2., -1., 3., 1e-21];
        source[first + w - 1] = [100., 10., 1., 0.];
        assert!(polar_coordinates_frame_f32(
            &mut source,
            w,
            h,
            grade(PolarConversion::PolarToRect, PolarInterpolation::Bilinear)
        ));
        assert!((source[pixel][2] - 3.).abs() < 1e-6 && source[pixel][3] > 0.);
    }

    #[test]
    fn polar_coordinates_rounds_half_texels_up_and_copies_exact_hidden_rgb() {
        let mut source = frame(9, 8);
        source[3 * 9 + 1] = [4., -2., 3., 0.];
        // Doubled offset (3,4) is exactly 2.5 texels from the centre.
        let at = projection::polar([9, 8], 6, 6);
        assert_eq!(at[1], 5 * UNIT / 2);
        let expected = source[3 * 9 + 1];
        assert!(polar_coordinates_frame_f32(
            &mut source,
            9,
            8,
            grade(PolarConversion::PolarToRect, PolarInterpolation::Nearest)
        ));
        assert_eq!(source[6 * 9 + 6], expected);
        let mut source = frame(8, 6);
        source[3 * 8 + 4] = expected;
        assert!(polar_coordinates_frame_f32(
            &mut source,
            8,
            6,
            grade(PolarConversion::RectToPolar, PolarInterpolation::Bilinear)
        ));
        assert_eq!(&source[..8], &[expected; 8]);
    }

    #[test]
    fn polar_coordinates_match_analytic_texel_indices_at_eight_k() {
        use std::f64::consts::TAU;
        for [w, h] in [[8192, 4320], [4093, 8191], [1, 8192], [8192, 1], [13, 11]] {
            for x in (0..w).step_by((w / 513).max(1)) {
                let ray = projection::ray(x, w);
                let theta = TAU * x as f64 / w as f64;
                for y in (0..h).step_by((h / 97).max(1)) {
                    let cx = w as f64 * 0.5;
                    let cy = h as f64 * 0.5;
                    let dx = x as f64 - cx;
                    let dy = y as f64 - cy;
                    let angle = (dy.atan2(dx) / TAU).rem_euclid(1.);
                    for (actual, expected) in [
                        (
                            projection::rectangular([w, h], ray, y),
                            [cx + y as f64 * theta.cos(), cy + y as f64 * theta.sin()],
                        ),
                        (
                            projection::polar([w, h], x, y),
                            [angle * w as f64, dx.hypot(dy)],
                        ),
                    ] {
                        for (fixed, want) in actual.into_iter().zip(expected) {
                            let got = fixed as f64 / UNIT as f64;
                            assert!(
                                (got - want).abs() < 1e-5,
                                "{w}x{h} ({x},{y}) got {got} vs {want}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn polar_coordinates_snapshot_is_cancellable_before_writeback() {
        let original = vec![[2., -1., 3., 0.5]; 97 * 97];
        let mut frame = original.clone();
        let mut polls = 0;
        let result = apply_polar_coordinates_f32_controlled(
            &mut frame,
            97,
            97,
            grade(PolarConversion::RectToPolar, PolarInterpolation::Bilinear),
            &mut || {
                polls += 1;
                if polls == 2 {
                    Err(())
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(result, Err(()));
        assert_eq!(frame, original);
    }
    use super::*;

    fn frame(width: usize, height: usize) -> Vec<[f32; 4]> {
        let mut pixels = vec![[0.0_f32; 4]; width * height];
        for (index, pixel) in pixels.iter_mut().enumerate() {
            let column = (index % width) as f32;
            let row = (index / width) as f32;
            *pixel = [
                column * 0.11 + row * 0.03,
                0.35 - column * 0.02,
                0.2 + row * 0.07,
                1.0,
            ];
        }
        pixels
    }

    fn grade(
        conversion: PolarConversion,
        interpolation: PolarInterpolation,
    ) -> PolarCoordinatesGrade {
        PolarCoordinatesGrade::new(conversion, interpolation)
    }

    #[test]
    fn menu_and_key_mappings_round_trip() {
        for conversion in [PolarConversion::RectToPolar, PolarConversion::PolarToRect] {
            assert_eq!(
                PolarConversion::from_key(conversion.as_key()),
                Some(conversion)
            );
            assert_eq!(
                PolarConversion::from_menu(i64::from(conversion.as_u8())),
                Some(conversion)
            );
        }
        for interpolation in [PolarInterpolation::Nearest, PolarInterpolation::Bilinear] {
            assert_eq!(
                PolarInterpolation::from_key(interpolation.as_key()),
                Some(interpolation)
            );
            assert_eq!(
                PolarInterpolation::from_menu(i64::from(interpolation.as_u8())),
                Some(interpolation)
            );
        }
        assert_eq!(PolarConversion::from_menu(0), None);
        assert_eq!(PolarConversion::from_menu(3), None);
        assert_eq!(PolarInterpolation::from_menu(2), None);
        assert_eq!(PolarConversion::from_key("spin"), None);
    }

    #[test]
    fn rectangular_to_polar_collapses_the_top_row_onto_the_centre() {
        let width = 8;
        let height = 6;
        let pixels = frame(width, height);
        let centre = pixels[(height / 2) * width + width / 2];
        let mut converted = pixels.clone();
        assert!(polar_coordinates_frame_f32(
            &mut converted,
            width,
            height,
            grade(PolarConversion::RectToPolar, PolarInterpolation::Bilinear),
        ));
        for pixel in converted.iter().take(width) {
            for (channel, value) in pixel.iter().enumerate() {
                assert!((value - centre[channel]).abs() <= 1.0e-6);
            }
        }
    }

    #[test]
    fn rectangular_to_polar_reads_the_angle_along_the_row() {
        let width = 8;
        let height = 6;
        let pixels = frame(width, height);
        let mut converted = pixels.clone();
        assert!(polar_coordinates_frame_f32(
            &mut converted,
            width,
            height,
            grade(PolarConversion::RectToPolar, PolarInterpolation::Bilinear),
        ));
        // Column `width / 4` is a quarter turn, so radius `r` reads straight
        // below the centre at `(centre_x, centre_y + r)`.
        let centre_x = width / 2;
        let centre_y = height / 2;
        for radius in 0..3_usize {
            let expected = pixels[(centre_y + radius) * width + centre_x];
            let actual = converted[radius * width + width / 4];
            for channel in 0..4 {
                assert!(
                    (actual[channel] - expected[channel]).abs() <= 1.0e-6,
                    "radius {radius} channel {channel}: {actual:?} vs {expected:?}"
                );
            }
        }
    }

    #[test]
    fn polar_to_rectangular_puts_the_centre_at_the_origin() {
        let width = 8;
        let height = 6;
        let pixels = frame(width, height);
        let mut converted = pixels.clone();
        assert!(polar_coordinates_frame_f32(
            &mut converted,
            width,
            height,
            grade(PolarConversion::PolarToRect, PolarInterpolation::Bilinear),
        ));
        let centre_index = (height / 2) * width + width / 2;
        for channel in 0..4 {
            assert!((converted[centre_index][channel] - pixels[0][channel]).abs() <= 1.0e-6);
        }
    }

    #[test]
    fn polar_to_rectangular_reads_the_radius_from_the_rows() {
        let width = 8;
        let height = 6;
        let pixels = frame(width, height);
        let mut converted = pixels.clone();
        assert!(polar_coordinates_frame_f32(
            &mut converted,
            width,
            height,
            grade(PolarConversion::PolarToRect, PolarInterpolation::Bilinear),
        ));
        let centre_y = height / 2;
        for radius in 0..3_usize {
            let expected = pixels[radius * width];
            let actual = converted[centre_y * width + width / 2 + radius];
            for channel in 0..4 {
                assert!(
                    (actual[channel] - expected[channel]).abs() <= 1.0e-6,
                    "radius {radius} channel {channel}: {actual:?} vs {expected:?}"
                );
            }
        }
    }

    #[test]
    fn a_constant_frame_stays_constant_in_both_directions() {
        let width = 7;
        let height = 5;
        let constant = [0.25_f32, 0.5, 0.125, 1.0];
        for conversion in [PolarConversion::RectToPolar, PolarConversion::PolarToRect] {
            for interpolation in [PolarInterpolation::Nearest, PolarInterpolation::Bilinear] {
                let mut pixels = vec![constant; width * height];
                assert!(polar_coordinates_frame_f32(
                    &mut pixels,
                    width,
                    height,
                    grade(conversion, interpolation),
                ));
                for pixel in &pixels {
                    for channel in 0..4 {
                        assert!((pixel[channel] - constant[channel]).abs() <= 1.0e-6);
                    }
                }
            }
        }
    }

    #[test]
    fn nearest_and_bilinear_samples_disagree_on_a_gradient() {
        let width = 9;
        let height = 7;
        let pixels = frame(width, height);
        let mut nearest = pixels.clone();
        let mut bilinear = pixels.clone();
        assert!(polar_coordinates_frame_f32(
            &mut nearest,
            width,
            height,
            grade(PolarConversion::RectToPolar, PolarInterpolation::Nearest),
        ));
        assert!(polar_coordinates_frame_f32(
            &mut bilinear,
            width,
            height,
            grade(PolarConversion::RectToPolar, PolarInterpolation::Bilinear),
        ));
        let mut disagreements = 0;
        for (nearest_pixel, bilinear_pixel) in nearest.iter().zip(bilinear.iter()) {
            if (nearest_pixel[0] - bilinear_pixel[0]).abs() > 1.0e-4 {
                disagreements += 1;
            }
        }
        assert!(
            disagreements > 0,
            "the two samplers produced the same frame"
        );
    }

    #[test]
    fn the_mapping_matches_an_independent_evaluation() {
        let width = 6;
        let height = 4;
        let pixels = frame(width, height);
        let mut converted = pixels.clone();
        let authored = grade(PolarConversion::RectToPolar, PolarInterpolation::Bilinear);
        assert!(polar_coordinates_frame_f32(
            &mut converted,
            width,
            height,
            authored,
        ));
        let column = 3_usize;
        let row = 1_usize;
        let angle = column as f64 / width as f64 * std::f64::consts::TAU;
        let sample_x = width as f64 * 0.5 + row as f64 * angle.cos();
        let sample_y = height as f64 * 0.5 + row as f64 * angle.sin();
        let expected = sample_bilinear_clamped(&pixels, width, height, sample_x, sample_y);
        for channel in 0..4 {
            assert!(
                (converted[row * width + column][channel] - expected[channel]).abs() <= 1.0e-6,
                "channel {channel}: {:?} vs {expected:?}",
                converted[row * width + column]
            );
        }
    }

    #[test]
    fn transparent_neighbours_do_not_tint_visible_pixels() {
        let width = 4;
        let height = 4;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 0.0]; width * height];
        for (index, pixel) in pixels.iter_mut().enumerate() {
            *pixel = [0.4, 0.2, 0.6, 0.5];
            // A fully transparent bright neighbour would pull the colour of an
            // unpremultiplied average towards white.
            if index == 5 {
                *pixel = [9.0, 9.0, 9.0, 0.0];
            }
        }
        assert!(polar_coordinates_frame_f32(
            &mut pixels,
            width,
            height,
            grade(PolarConversion::RectToPolar, PolarInterpolation::Bilinear),
        ));
        for pixel in &pixels {
            if pixel[3] <= 0.0 {
                continue;
            }
            assert!(
                (pixel[0] - 0.4).abs() <= 1.0e-6
                    && (pixel[1] - 0.2).abs() <= 1.0e-6
                    && (pixel[2] - 0.6).abs() <= 1.0e-6,
                "visible pixel took colour from a transparent neighbour: {pixel:?}"
            );
        }
    }

    #[test]
    fn extended_range_values_are_not_clamped() {
        let width = 6;
        let height = 4;
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; width * height];
        pixels[width] = [2.5, -0.75, 3.5, 1.0];
        assert!(polar_coordinates_frame_f32(
            &mut pixels,
            width,
            height,
            grade(PolarConversion::PolarToRect, PolarInterpolation::Nearest),
        ));
        // The pixel one step right of the centre reads the origin texel of row
        // one, which carries the extended values.
        let centre = pixels[(height / 2) * width + width / 2 + 1];
        assert!((centre[0] - 2.5).abs() <= 1.0e-6);
        assert!((centre[1] + 0.75).abs() <= 1.0e-6);
        assert!((centre[2] - 3.5).abs() <= 1.0e-6);
    }

    #[test]
    fn frames_that_cannot_be_processed_are_rejected() {
        let mut pixels = vec![[0.0_f32; 4]; 4];
        assert!(!polar_coordinates_frame_f32(
            &mut pixels,
            4,
            3,
            grade(PolarConversion::RectToPolar, PolarInterpolation::Bilinear),
        ));
        let mut empty: Vec<[f32; 4]> = Vec::new();
        assert!(!polar_coordinates_frame_f32(
            &mut empty,
            0,
            0,
            grade(PolarConversion::RectToPolar, PolarInterpolation::Bilinear),
        ));
    }

    #[test]
    fn the_result_is_deterministic() {
        let width = 7;
        let height = 5;
        let pixels = frame(width, height);
        let mut first = pixels.clone();
        let mut second = pixels.clone();
        let authored = grade(PolarConversion::PolarToRect, PolarInterpolation::Bilinear);
        assert!(polar_coordinates_frame_f32(
            &mut first, width, height, authored
        ));
        assert!(polar_coordinates_frame_f32(
            &mut second,
            width,
            height,
            authored
        ));
        assert_eq!(first, second);
    }

    #[test]
    fn gpu_controls_carry_both_choices() {
        let authored = grade(PolarConversion::PolarToRect, PolarInterpolation::Nearest);
        assert_eq!(authored.gpu_controls(), [2.0, 0.0, 0.0, 0.0]);
        let authored = grade(PolarConversion::RectToPolar, PolarInterpolation::Bilinear);
        assert_eq!(authored.gpu_controls(), [1.0, 1.0, 0.0, 0.0]);
    }
}
