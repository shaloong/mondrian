//! Edge detection for scene-linear frames.
//!
//! Sobel operates on associated RGB to suppress hidden colours. Both signed
//! derivatives contribute in each of the three channels. The resulting edge
//! tone is a straight colour at the centre pixel's coverage.

use crate::coverage::has_positive_coverage;

/// Radius of the Sobel neighbourhood, in pixels.
pub const FIND_EDGES_HALO_PIXELS: u32 = 1;

/// Largest halo this kernel asks the executor for.
pub const FIND_EDGES_MAX_HALO_PIXELS: u32 = FIND_EDGES_HALO_PIXELS;

/// Authored state for the find edges effect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FindEdgesGrade {
    blend_with_original: f32,
    invert: bool,
}

/// Invalid authored find edges state.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FindEdgesError {
    #[error("find edges blend with original must be finite and within [0, 1]")]
    BlendWithOriginal,
}

impl FindEdgesGrade {
    /// Builds a validated grade.
    pub fn new(blend_with_original: f32, invert: bool) -> Result<Self, FindEdgesError> {
        if !blend_with_original.is_finite() || !(0.0..=1.0).contains(&blend_with_original) {
            return Err(FindEdgesError::BlendWithOriginal);
        }
        Ok(Self { blend_with_original, invert })
    }

    /// Fraction of the original frame kept in the mix.
    pub const fn blend_with_original(self) -> f32 {
        self.blend_with_original
    }

    /// Whether edges are drawn as bright lines instead of dark ones.
    pub const fn invert(self) -> bool {
        self.invert
    }

    /// A mix that keeps the whole original frame is the identity.
    pub fn is_identity(self) -> bool {
        self.blend_with_original >= 1.0
    }

    /// Pixel halo the executor has to supply around the requested region.
    pub const fn input_halo(self) -> (u32, u32) {
        (FIND_EDGES_HALO_PIXELS, FIND_EDGES_HALO_PIXELS)
    }

    /// Blend and edge polarity for the spatial pass.
    pub fn gpu_controls(self) -> [[f32; 4]; 2] {
        [
            [self.blend_with_original, f32::from(self.invert), 0., 0.],
            [0.; 4],
        ]
    }

    #[inline]
    fn shade(self, pixel: &mut [f32; 4], magnitude: f32) {
        let alpha = pixel[3].clamp(0., 1.);
        if !has_positive_coverage(alpha) {
            *pixel = [0.; 4];
            return;
        }
        let edge = if self.invert {
            magnitude
        } else {
            1. - magnitude
        };
        let mix = self.blend_with_original;
        // RGB is straight on both sides. Dividing the edge by the centre's
        // coverage here would turn a faint flat white into a bright fringe.
        let original = *pixel;
        for c in 0..3 {
            pixel[c] = edge * (1. - mix) + original[c] * mix;
        }
        pixel[3] = alpha;
    }
}

/// Applies the effect to one frame region.
///
/// `working` already holds the region and its halo; `width`/`height` are the
/// padded region dimensions, so edges at the region border see the halo rows
/// instead of being clamped.
pub(crate) fn apply_find_edges_f32_controlled<E>(
    working: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: FindEdgesGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(pixel_count) = width.checked_mul(height) else {
        return Ok(false);
    };
    if pixel_count == 0 || working.len() < pixel_count {
        return Ok(false);
    }
    if grade.is_identity() {
        return Ok(true);
    }

    let frame = &mut working[..pixel_count];
    let Some(source) = crate::straight_alpha::premultiplied_snapshot_controlled(frame, checkpoint)?
    else {
        return Ok(false);
    };
    let stride = width * (4096 / width).max(1).min(height);
    crate::parallel::render_strides_controlled(
        frame,
        stride,
        crate::parallel::worker_count(height),
        |start, band| {
            for (offset, row) in band.chunks_exact_mut(width).enumerate() {
                let y = start / width + offset;
                if width < 3 || y == 0 || y + 1 == height {
                    for pixel in row {
                        grade.shade(pixel, 0.);
                    }
                    continue;
                }
                grade.shade(&mut row[0], 0.);
                grade.shade(&mut row[width - 1], 0.);
                let [above, centre, below] =
                    [y - 1, y, y + 1].map(|j| &source[j * width..][..width]);
                for (i, pixel) in row[1..width - 1].iter_mut().enumerate() {
                    grade.shade(pixel, sobel_magnitude(above, centre, below, i + 1));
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
fn sobel_magnitude(above: &[[f32; 4]], centre: &[[f32; 4]], below: &[[f32; 4]], x: usize) -> f32 {
    let tl = above[x - 1];
    let tc = above[x];
    let tr = above[x + 1];
    let ml = centre[x - 1];
    let mr = centre[x + 1];
    let bl = below[x - 1];
    let bc = below[x];
    let br = below[x + 1];
    let mut magnitude = 0.0_f32;
    for channel in 0..3 {
        let gx = (tr[channel] + 2.0 * mr[channel] + br[channel])
            - (tl[channel] + 2.0 * ml[channel] + bl[channel]);
        let gy = (bl[channel] + 2.0 * bc[channel] + br[channel])
            - (tl[channel] + 2.0 * tc[channel] + tr[channel]);
        magnitude += gx * gx + gy * gy;
    }
    magnitude.sqrt()
}

/// Applies the effect to a whole straight-alpha frame in place.
///
/// Outside the complete 3×3 neighbourhood the response is zero. Thus every
/// pixel of a one- or two-pixel-wide frame uses the same border rule.
pub fn find_edges_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: FindEdgesGrade,
) -> bool {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    matches!(
        apply_find_edges_f32_controlled(pixels, width, height, grade, &mut checkpoint),
        Ok(true)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(pixels: &mut [[f32; 4]], width: usize, height: usize, grade: FindEdgesGrade) {
        let mut checkpoint = || Ok::<(), ()>(());
        assert!(
            apply_find_edges_f32_controlled(pixels, width, height, grade, &mut checkpoint).unwrap()
        );
    }

    fn step_frame() -> Vec<[f32; 4]> {
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; 25];
        for y in 0..5 {
            for x in 2..5 {
                pixels[y * 5 + x] = [1.0, 1.0, 1.0, 1.0];
            }
        }
        pixels
    }

    #[test]
    fn grade_rejects_out_of_range_blend() {
        assert_eq!(
            FindEdgesGrade::new(-0.1, false),
            Err(FindEdgesError::BlendWithOriginal)
        );
        assert_eq!(
            FindEdgesGrade::new(1.5, false),
            Err(FindEdgesError::BlendWithOriginal)
        );
        assert_eq!(
            FindEdgesGrade::new(f32::NAN, false),
            Err(FindEdgesError::BlendWithOriginal)
        );
        assert!(FindEdgesGrade::new(0.5, true).is_ok());
    }

    #[test]
    fn full_mix_is_the_identity() {
        assert!(FindEdgesGrade::new(1.0, false).unwrap().is_identity());
        assert!(!FindEdgesGrade::new(0.999, false).unwrap().is_identity());
    }

    #[test]
    fn a_flat_frame_has_no_edges() {
        let mut pixels = vec![[0.25_f32, 0.25, 0.25, 1.0]; 25];
        run(&mut pixels, 5, 5, FindEdgesGrade::new(0.0, false).unwrap());
        for pixel in &pixels {
            assert!((pixel[0] - 1.0).abs() < 1.0e-6, "{pixel:?}");
            assert!((pixel[3] - 1.0).abs() < 1.0e-6);
        }
    }

    #[test]
    fn a_step_edge_draws_a_dark_line_and_invert_flips_it() {
        let mut pixels = step_frame();
        run(&mut pixels, 5, 5, FindEdgesGrade::new(0.0, false).unwrap());
        let edge = pixels[2 * 5 + 2];
        assert!(edge[0] < 0.5, "dark edge expected, got {edge:?}");
        assert!((edge[3] - 1.0).abs() < 1.0e-6);

        let mut inverted = step_frame();
        run(&mut inverted, 5, 5, FindEdgesGrade::new(0.0, true).unwrap());
        let bright = inverted[2 * 5 + 2];
        assert!(bright[0] > 0.5, "bright edge expected, got {bright:?}");
    }

    #[test]
    fn the_mix_keeps_the_requested_fraction_of_the_frame() {
        let mut pixels = step_frame();
        run(&mut pixels, 5, 5, FindEdgesGrade::new(1.0, false).unwrap());
        assert_eq!(pixels, step_frame());

        let mut half = step_frame();
        run(&mut half, 5, 5, FindEdgesGrade::new(0.5, false).unwrap());
        let original = step_frame()[2 * 5 + 2];
        let edge_only = {
            let mut edge_frame = step_frame();
            run(
                &mut edge_frame,
                5,
                5,
                FindEdgesGrade::new(0.0, false).unwrap(),
            );
            edge_frame[2 * 5 + 2]
        };
        let expected = 0.5 * original[0] + 0.5 * edge_only[0];
        assert!((half[2 * 5 + 2][0] - expected).abs() < 1.0e-6);
    }

    #[test]
    fn transparent_pixels_stay_empty() {
        let mut pixels = step_frame();
        pixels[2 * 5 + 2][3] = 0.0;
        run(&mut pixels, 5, 5, FindEdgesGrade::new(0.0, false).unwrap());
        assert_eq!(pixels[2 * 5 + 2], [0.0; 4]);
    }

    #[test]
    fn straight_edge_tone_stays_bounded_on_flat_low_coverage() {
        let grade = FindEdgesGrade::new(0.25, false).unwrap();
        for alpha in [1e-12, 1. / 65535., 0.25, 1.] {
            for (width, height) in [(1, 1), (1, 6), (7, 2), (2, 7), (3, 3), (13, 9)] {
                let mut pixels = vec![[0.25, 0.5, 0.75, alpha]; width * height];
                run(&mut pixels, width, height, grade);
                assert!(pixels.iter().all(|&p| p == [0.8125, 0.875, 0.9375, alpha]));
            }
        }
    }

    #[test]
    fn visible_step_has_the_expected_sobel_response_in_a_one_pixel_halo() {
        let mut pixels = step_frame();
        for row in pixels.chunks_exact_mut(5) {
            row[1] = [200., -30., 90., 0.];
            row[3][3] = 0.5;
        }
        pixels[12][3] = 1e-12;
        let mut tile: Vec<_> = pixels
            .chunks_exact(5)
            .skip(1)
            .take(3)
            .flat_map(|row| row[1..4].iter().copied())
            .collect();
        let grade = FindEdgesGrade::new(0., true).unwrap();
        run(&mut pixels, 5, 5, grade);
        run(&mut tile, 3, 3, grade);
        // A half-white vertical step contributes 0.5*(1+2+1) in each channel.
        let expected = 2. * 3_f32.sqrt();
        assert_eq!(pixels[12], [expected, expected, expected, 1e-12]);
        assert_eq!(tile[4], pixels[12]);
        assert_eq!(pixels[11], [0.; 4]);
    }

    #[test]
    fn invalid_extents_and_identity_never_mutate_hidden_colour() {
        let hidden = [[25., -4., 0.5, 0.]; 9];
        let mut pixels = hidden;
        let active = FindEdgesGrade::new(0., false).unwrap();
        for (width, height) in [(0, 1), (1, 0), (4, 3), (usize::MAX, 2)] {
            assert!(!find_edges_frame_f32(&mut pixels, width, height, active));
        }
        run(&mut pixels, 3, 3, FindEdgesGrade::new(1., true).unwrap());
        assert_eq!(pixels, hidden);
    }

    #[test]
    fn cancellation_retains_straight_pixels_during_snapshot_and_before_first_band() {
        let grade = FindEdgesGrade::new(0., true).unwrap();
        for stop in [2, 5] {
            let mut pixels = vec![[2., -0.5, 1., 0.25]; 128 * 128];
            let mut calls = 0;
            let status = apply_find_edges_f32_controlled(&mut pixels, 128, 128, grade, &mut || {
                calls += 1;
                if calls == stop {
                    Err("cancelled")
                } else {
                    Ok(())
                }
            });
            assert_eq!(status, Err("cancelled"));
            assert!(pixels.iter().all(|&p| p == [2., -0.5, 1., 0.25]));
        }
        // The next checkpoint follows at least one completed output band.
        let mut pixels = vec![[2., -0.5, 1., 0.25]; 128 * 128];
        let mut calls = 0;
        let status = apply_find_edges_f32_controlled(&mut pixels, 128, 128, grade, &mut || {
            calls += 1;
            if calls == 6 {
                Err("cancelled")
            } else {
                Ok(())
            }
        });
        assert_eq!(status, Err("cancelled"));
        assert!(pixels.contains(&[0., 0., 0., 0.25]));
        assert!(pixels.iter().all(|&p| p == [2., -0.5, 1., 0.25] || p == [0., 0., 0., 0.25]));
    }

    #[test]
    fn hdr_edges_are_not_clamped() {
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; 25];
        for y in 0..5 {
            for x in 2..5 {
                pixels[y * 5 + x] = [4.0, 4.0, 4.0, 1.0];
            }
        }
        run(&mut pixels, 5, 5, FindEdgesGrade::new(0.0, true).unwrap());
        assert!(
            pixels[2 * 5 + 2][0] > 1.0,
            "unclamped edge expected, got {:?}",
            pixels[2 * 5 + 2]
        );
    }
}
