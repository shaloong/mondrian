//! Scene-linear highlight reconstruction. The operator reconstructs
//! clipped-channel chroma toward the neutral axis while preserving CIE Y.

use mondrian_core::WorkingColorSpace;

const IDENTITY_EPSILON: f32 = 1.0e-6;

/// Invalid authored gamut/highlight control.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GamutMappingError {
    /// One scalar was non-finite or outside its semantic domain.
    #[error("invalid gamut/highlight control `{control}`")]
    InvalidControl { control: &'static str },
}

/// Scene-linear highlight chroma reconstruction compiled for one working space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HighlightRecoveryGrade {
    threshold: f32,
    rolloff: f32,
    strength: f32,
    luminance_coefficients: [f32; 3],
}

impl HighlightRecoveryGrade {
    /// Compile highlight controls.
    ///
    /// `threshold` is the scene-linear onset in `[0, 16]`, `rolloff` the
    /// strictly-positive transition width in `(0, 16]`, and `strength` the
    /// reconstruction blend in `[0, 1]`.
    pub fn new(
        threshold: f32,
        rolloff: f32,
        strength: f32,
        working_color_space: WorkingColorSpace,
    ) -> Result<Self, GamutMappingError> {
        if !threshold.is_finite() || !(0.0..=16.0).contains(&threshold) {
            return Err(GamutMappingError::InvalidControl { control: "threshold" });
        }
        if !rolloff.is_finite() || rolloff <= 0.0 || rolloff > 16.0 {
            return Err(GamutMappingError::InvalidControl { control: "rolloff" });
        }
        if !strength.is_finite() || !(0.0..=1.0).contains(&strength) {
            return Err(GamutMappingError::InvalidControl { control: "strength" });
        }
        Ok(Self {
            threshold,
            rolloff,
            strength,
            luminance_coefficients: working_color_space.luminance_coefficients(),
        })
    }

    /// Scene-linear onset.
    pub const fn threshold(self) -> f32 {
        self.threshold
    }

    /// Scene-linear transition width.
    pub const fn rolloff(self) -> f32 {
        self.rolloff
    }

    /// Authored reconstruction strength.
    pub const fn strength(self) -> f32 {
        self.strength
    }

    /// Exact working-space CIE Y coefficients.
    pub const fn luminance_coefficients(self) -> [f32; 3] {
        self.luminance_coefficients
    }

    /// Reconstruct clipped-channel chroma while preserving scene-linear CIE Y.
    #[inline]
    pub fn apply(self, rgb: [f32; 3]) -> [f32; 3] {
        if self.strength <= IDENTITY_EPSILON || rgb.iter().any(|value| !value.is_finite()) {
            return rgb;
        }
        let peak = rgb[0].max(rgb[1]).max(rgb[2]);
        if peak <= self.threshold {
            return rgb;
        }
        let transition = ((peak - self.threshold) / self.rolloff).clamp(0.0, 1.0);
        let weight = transition * transition * (3.0 - 2.0 * transition) * self.strength;
        let luminance = dot3(rgb, self.luminance_coefficients);
        std::array::from_fn(|channel| rgb[channel] + (luminance - rgb[channel]) * weight)
    }

    /// Whether the authored strength is neutral.
    pub fn is_identity(self) -> bool {
        self.strength <= IDENTITY_EPSILON
    }
}

#[inline]
fn dot3(value: [f32; 3], coefficients: [f32; 3]) -> f32 {
    value[0] * coefficients[0] + value[1] * coefficients[1] + value[2] * coefficients[2]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_recovery_preserves_luminance_alpha_independent_math() {
        let grade = HighlightRecoveryGrade::new(1.0, 1.0, 1.0, WorkingColorSpace::LinearRec2020)
            .expect("highlight grade");
        let input = [3.0, 1.0, 0.2];
        let output = grade.apply(input);
        let luma = WorkingColorSpace::LinearRec2020.luminance_coefficients();
        assert!((dot3(input, luma) - dot3(output, luma)).abs() <= 2.0e-6);
        assert!((output[0] - output[2]).abs() < (input[0] - input[2]).abs());
        assert_eq!(grade.apply([0.8, 0.4, 0.2]), [0.8, 0.4, 0.2]);
    }

    #[test]
    fn authored_controls_fail_closed() {
        assert!(HighlightRecoveryGrade::new(1.0, 0.0, 1.0, WorkingColorSpace::AcesCg).is_err());
        assert!(HighlightRecoveryGrade::new(1.0, 1.0, 1.1, WorkingColorSpace::AcesCg).is_err());
    }
}
