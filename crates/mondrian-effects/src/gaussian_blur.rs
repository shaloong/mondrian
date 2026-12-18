//! Builtin Gaussian blur (BLR-01) controls.
//!
//! The grade carries the authored radius, the blurred axis set, and the
//! continuous blend between transparent black and the nearest edge pixel for
//! samples outside the frame. Execution uses three separable fractional box
//! passes and stays on the CPU Float32 working path.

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
