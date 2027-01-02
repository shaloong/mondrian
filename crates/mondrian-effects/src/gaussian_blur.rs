//! Builtin Gaussian blur (BLR-01) controls.
//!
//! The grade carries the authored radius, the blurred axis set, and the
//! continuous blend between transparent black and the nearest edge pixel for
//! samples outside the frame. CPU and GPU share the exact fractional box
//! window, axis order and boundary weights.

use std::hash::{Hash, Hasher};

use mondrian_core::{automation::PropertyValue, TimelineTime};

use crate::BoxBlurDirection;
use crate::{EffectNode, EffectType};

/// Rejected Gaussian blur authoring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GaussianBlurError {
    /// The radius was not finite or outside the authored bounds.
    #[error("gaussian blur radius must be finite and within 0..=30000 pixels")]
    Radius,
    /// The repeated-edge weight was not finite or outside `[0, 1]`.
    #[error("gaussian blur repeat edge pixels must be finite and within 0..=1")]
    RepeatEdgePixels,
}

/// Resolved controls for one builtin Gaussian blur.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GaussianBlurGrade {
    radius: f32,
    direction: BoxBlurDirection,
    repeat_edge_pixels: f32,
}

impl GaussianBlurGrade {
    /// Validates one authored Gaussian blur setup.
    pub fn new(
        radius: f32,
        direction: BoxBlurDirection,
        repeat_edge_pixels: f32,
    ) -> Result<Self, GaussianBlurError> {
        let maximum = crate::effect::GAUSSIAN_BLUR_AUTHOR_MAX_RADIUS_PIXELS as f32;
        if !radius.is_finite() || !(0.0..=maximum).contains(&radius) {
            return Err(GaussianBlurError::Radius);
        }
        if !repeat_edge_pixels.is_finite() || !(0.0..=1.0).contains(&repeat_edge_pixels) {
            return Err(GaussianBlurError::RepeatEdgePixels);
        }
        Ok(Self { radius, direction, repeat_edge_pixels })
    }

    /// Number of passes on each active axis.
    pub const ITERATIONS: u32 = crate::adjustment::GAUSSIAN_BOX_PASS_COUNT as u32;

    /// A single variance-matched window, shared with device planning.
    pub fn kernel(self) -> crate::box_blur::BoxKernel {
        crate::box_blur::BoxKernel::gaussian(self.radius)
    }

    pub(crate) fn axis_halo(self) -> (u32, u32) {
        let window = self.kernel();
        let halo = (window.whole_radius() + u32::from(window.fraction() > 0.)) * Self::ITERATIONS;
        (
            u32::from(self.direction.blurs_horizontal()) * halo,
            u32::from(self.direction.blurs_vertical()) * halo,
        )
    }

    pub(crate) fn apply_controlled<E>(
        self,
        pixels: &mut [[f32; 4]],
        width: usize,
        height: usize,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        if width == 0 || height == 0 || width.checked_mul(height) != Some(pixels.len()) {
            return Ok(false);
        }
        self.kernel().apply(
            pixels,
            [width, height],
            Self::ITERATIONS,
            self.direction,
            self.repeat_edge_pixels,
            checkpoint,
        )
    }

    /// Authored pixel radius.
    pub const fn radius(self) -> f32 {
        self.radius
    }

    /// Axis set that each of the three box passes blurs.
    pub const fn direction(self) -> BoxBlurDirection {
        self.direction
    }

    /// Continuous weight of the nearest edge pixel for out-of-frame samples.
    ///
    /// `0.0` contributes transparent black and `1.0` repeats the edge pixel.
    pub const fn repeat_edge_pixels(self) -> f32 {
        self.repeat_edge_pixels
    }

    /// Whether this grade is exactly the legacy two-axis, repeat-edge setup.
    pub(crate) fn is_legacy_default(self) -> bool {
        self.direction == BoxBlurDirection::HorizontalAndVertical
            && self.repeat_edge_pixels.to_bits() == 1.0_f32.to_bits()
    }

    /// Hashes the persisted controls by their exact value bits and direction key.
    pub(crate) fn hash_controls(self, state: &mut impl Hasher) {
        self.radius.to_bits().hash(state);
        self.direction.key().hash(state);
        self.repeat_edge_pixels.to_bits().hash(state);
    }
}

/// Apply three separable passes on straight scene-linear RGBA.
pub fn gaussian_blur_frame_f32(
    frame: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: GaussianBlurGrade,
) -> bool {
    grade
        .apply_controlled(frame, width, height, &mut || {
            Ok::<(), std::convert::Infallible>(())
        })
        .unwrap_or(false)
}

/// Keeps the Gaussian blur authoring errors identifiable when the generic
/// property-schema gate rejects a tampered or reopened node first.
pub(crate) fn authored_validation_reason(effect: &EffectNode) -> Option<String> {
    let path = |parameter| EffectType::GaussianBlur.property_path(parameter);
    let radius = match effect.evaluate_property(&path("radius"), TimelineTime::ZERO) {
        Some(PropertyValue::Float(radius)) => radius,
        Some(_) => return Some("gaussian blur radius must be a number".to_owned()),
        None => return Some("gaussian blur radius is missing".to_owned()),
    };
    let maximum = crate::effect::GAUSSIAN_BLUR_AUTHOR_MAX_RADIUS_PIXELS as f32;
    if !radius.is_finite() || !(0.0..=maximum).contains(&radius) {
        return Some(format!(
            "gaussian blur radius {radius} is outside finite 0..={maximum}"
        ));
    }
    let direction = match effect.evaluate_property(&path("direction"), TimelineTime::ZERO) {
        Some(PropertyValue::Enum(direction_key)) => {
            match BoxBlurDirection::from_key(&direction_key) {
                Some(direction) => direction,
                None => return Some(format!("unknown gaussian blur direction `{direction_key}`")),
            }
        }
        Some(_) => return Some("gaussian blur direction must be an option".to_owned()),
        None => BoxBlurDirection::HorizontalAndVertical,
    };
    let repeat_edge_pixels =
        match effect.evaluate_property(&path("repeat_edge_pixels"), TimelineTime::ZERO) {
            Some(PropertyValue::Float(repeat_edge_pixels)) => repeat_edge_pixels,
            Some(_) => {
                return Some("gaussian blur repeat edge pixels must be a number".to_owned());
            }
            None => 1.0,
        };
    if !repeat_edge_pixels.is_finite() || !(0.0..=1.0).contains(&repeat_edge_pixels) {
        return Some(format!(
            "gaussian blur repeat edge pixels {repeat_edge_pixels} is outside 0..=1"
        ));
    }
    GaussianBlurGrade::new(radius, direction, repeat_edge_pixels)
        .err()
        .map(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Direct convolution, without strip splitting or shared partial sums.
    fn reference(
        input: &[[f32; 4]],
        w: usize,
        h: usize,
        grade: GaussianBlurGrade,
    ) -> Vec<[f64; 4]> {
        let mut values: Vec<_> = input
            .iter()
            .map(|p| {
                let [r, g, b, a] = p.map(f64::from);
                [r * a, g * a, b * a, a]
            })
            .collect();
        let k = crate::adjustment::gaussian_fractional_box_kernel(grade.radius());
        let r = k.whole_radius as isize;
        let edge = f64::from(k.edge_weight);
        for _ in 0..3 {
            for vertical in [false, true] {
                if !(if vertical {
                    grade.direction().blurs_vertical()
                } else {
                    grade.direction().blurs_horizontal()
                }) {
                    continue;
                }
                let mut next = vec![[0.; 4]; w * h];
                for (i, p) in next.iter_mut().enumerate() {
                    let (pos, len, stride) = if vertical {
                        (i / w, h, w)
                    } else {
                        (i % w, w, 1)
                    };
                    for d in -r - 1..=r + 1 {
                        let j = pos as isize + d;
                        let index = j.clamp(0, len as isize - 1);
                        let mut weight = if d.abs() > r { edge } else { 1. };
                        if j != index {
                            weight *= f64::from(grade.repeat_edge_pixels());
                        }
                        let sample = values[i - pos * stride + index as usize * stride];
                        for (sum, v) in p.iter_mut().zip(sample) {
                            *sum += v * weight / (2. * r as f64 + 1. + 2. * edge);
                        }
                    }
                }
                values = next;
            }
        }
        for p in &mut values {
            let a = p[3];
            if a > 0. {
                for c in &mut p[..3] {
                    *c /= a;
                }
            }
        }
        values
    }

    #[test]
    fn gaussian_blur_matches_direct_weighted_convolution_including_faint_boundaries() {
        for (w, h, radius) in [
            (1, 1, 30000.),
            (5, 3, 0.25),
            (19, 36, 4.24),
            (33, 9, 4.25),
            (2, 13, 192.75),
        ] {
            let input: Vec<_> = (0..w * h)
                .map(|i| match i % 5 {
                    0 => [2., 0.75, -0.25, 1e-10],
                    1 => [-0.2, 0.17, 0.34, 0.5],
                    3 => [0.3, 0.7, 2., 1.],
                    _ => [12., -7., 40., 0.],
                })
                .collect();
            for direction in BoxBlurDirection::ALL {
                for repeat in [0., 0.125, 0.75, 1.] {
                    let grade = GaussianBlurGrade::new(radius, direction, repeat).unwrap();
                    let mut output = input.clone();
                    assert!(gaussian_blur_frame_f32(&mut output, w, h, grade));
                    for (actual, expected) in output.into_iter().zip(reference(&input, w, h, grade))
                    {
                        for (a, b) in actual.into_iter().zip(expected) {
                            assert!(
                                (f64::from(a) - b).abs() < 2e-6,
                                "{grade:?}: {actual:?} vs {expected:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn gaussian_blur_handles_empty_identity_and_cancelled_work() {
        let grade = |radius| {
            GaussianBlurGrade::new(radius, BoxBlurDirection::HorizontalAndVertical, 0.3).unwrap()
        };
        let mut data = vec![[3., -2., 1., 0.]; 64 * 128];
        assert!(!gaussian_blur_frame_f32(&mut [], 0, 0, grade(1.)));
        assert!(!gaussian_blur_frame_f32(
            &mut data,
            usize::MAX,
            2,
            grade(1.)
        ));
        for radius in [0., 0.0002] {
            assert!(gaussian_blur_frame_f32(&mut data, 64, 128, grade(radius)));
            assert!(data.iter().all(|p| *p == [3., -2., 1., 0.]));
        }
        let mut calls = 0;
        let result = grade(30000.).apply_controlled(&mut data, 64, 128, &mut || {
            calls += 1;
            if calls >= 5 {
                Err("cancelled")
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err("cancelled"));
        assert_eq!(calls, 5);
    }
}
