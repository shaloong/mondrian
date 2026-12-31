//! Bind fixed-frame measurements to this generator's interpolation model.
//! No decoding, media cache, or device-side parameter fitting lives here.

use super::{lattice::lattice_phase, FilmGrainGrade, FILM_GRAIN_DEFAULT_SOFTNESS};
use crate::grain_calibration::{
    GrainCalibrationObservation, GrainCalibrationRequest, GrainCalibrationSettings,
    GrainTextureProfile,
};
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum SourceMatch {
    Manual,
    Pending {
        frame: u32,
        mix: f32,
    },
    Bound {
        mix: f32,
        native: [u32; 2],
        rms: [f32; 3],
        period: [f32; 3],
    },
}

impl FilmGrainGrade {
    /// A nonzero match is a fixed media demand independent of retiming.
    pub(crate) fn calibration(&self) -> Option<GrainCalibrationRequest> {
        match self.source_match {
            SourceMatch::Pending { frame, .. } => {
                GrainCalibrationRequest::new(frame, GrainCalibrationSettings::DEFAULT)
            }
            _ => None,
        }
    }

    pub(crate) fn bind_calibration(
        &mut self,
        observation: Option<&GrainCalibrationObservation>,
    ) -> Result<(), String> {
        let SourceMatch::Pending { mix, .. } = self.source_match else {
            return Ok(());
        };
        let mut rms = [0.0; 3];
        let mut period = [2.0; 3];
        let mut native = [0; 2];
        if let Some(observation) = observation
            && let Some(profile) = &observation.profile
        {
            let texture = &profile.texture;
            let extent = texture.extent();
            if extent != observation.picture.extent {
                return Err(
                    "film grain texture extent differs from the measured picture".to_owned(),
                );
            }
            native = [extent.width(), extent.height()];
            for c in 0..3 {
                (rms[c], period[c]) = fit(texture.residuals(), c);
                if !rms[c].is_finite() || rms[c] > f32::MAX / 1.0e8 {
                    return Err("film grain texture cannot be represented in Float32".to_owned());
                }
            }
            if self.parameters.monochrome {
                let luma = |rgb: [f32; 3]| 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
                rms = [luma(rms); 3];
                period = [luma(period); 3];
            }
        }
        // No useful evidence contributes silence. Keep the unmatched manual
        // component at partial amounts, without inventing a source pattern.
        self.source_match = SourceMatch::Bound { mix, native, rms, period };
        Ok(())
    }
}

impl SourceMatch {
    pub(super) fn is_silent(self) -> bool {
        matches!(self, Self::Bound{mix, rms, ..} if mix == 1.0 && rms == [0.0; 3])
    }

    pub(super) fn hash_controls(self, state: &mut impl Hasher) {
        match self {
            Self::Manual => {}
            Self::Pending { frame, mix } => {
                2_u8.hash(state);
                frame.hash(state);
                mix.to_bits().hash(state);
            }
            Self::Bound { mix, native, rms, period } => {
                3_u8.hash(state);
                mix.to_bits().hash(state);
                native.hash(state);
                rms.map(f32::to_bits).hash(state);
                period.map(f32::to_bits).hash(state);
            }
        }
    }
}

// The same two neighbouring lattice sites contribute to points one lag
// apart. Their weight dot product is the covariance for unit-variance sites.
fn axis_covariance(period: f32, lag: usize, softness: f32) -> f64 {
    let mut sum = 0.0;
    for i in 0..64 {
        let position = (i as f32 + 0.5) / period;
        let other = (i as f32 + 0.5 + lag as f32) / period;
        let a = f64::from(lattice_phase(position.fract(), softness));
        let b = f64::from(lattice_phase(other.fract(), softness));
        sum += match (other.floor() - position.floor()) as usize {
            0 => (1.0 - a) * (1.0 - b) + a * b,
            1 => a * (1.0 - b),
            _ => 0.0,
        };
    }
    sum / 64.0
}

/// Uniform lattice variates have variance 1/3. Interpolation is separable.
pub(super) fn amplitude(sx: f32, sy: f32, softness: f32, rms: f32) -> f32 {
    let variance = axis_covariance(sx, 0, softness) * axis_covariance(sy, 0, softness) / 3.0;
    rms / variance.sqrt() as f32
}

fn fit(residuals: &[[f32; 3]], channel: usize) -> (f32, f32) {
    if residuals.len() < 2 {
        return (residuals[0][channel], 0.5);
    }
    // E[(a-2b+c)²]/6 = V(1 - 4ρ(d)/3 + ρ(2d)/3).
    // Use the actual pixel-centre interpolation phases for each candidate.
    static RESPONSES: OnceLock<[[f64; 4]; 31]> = OnceLock::new();
    let period = |i: usize| 0.5 + i as f32 * 0.25;
    let responses = RESPONSES.get_or_init(|| {
        std::array::from_fn(|i| {
            let covariance = |d| axis_covariance(period(i), d, FILM_GRAIN_DEFAULT_SOFTNESS);
            let variance = covariance(0);
            GrainTextureProfile::LAGS.map(|d| {
                (1.0 - (4.0 * covariance(d) - covariance(2 * d)) / (3.0 * variance))
                    .max(0.0)
                    .sqrt()
            })
        })
    });
    let mut best_error = f64::INFINITY;
    let mut best = (0.0, 0.5);
    for (i, response) in responses.iter().enumerate() {
        let pairs = response
            .iter()
            .zip(residuals)
            .map(|(&model, rgb)| (model, f64::from(rgb[channel])));
        let projection: f64 = pairs.clone().map(|(m, y)| m * y).sum();
        let norm: f64 = pairs.clone().map(|(m, _)| m * m).sum();
        let rms = projection / norm;
        let error: f64 = pairs.map(|(m, y)| (m * rms - y).powi(2)).sum();
        if error < best_error {
            best_error = error;
            best = (rms as f32, period(i));
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_period_and_noise_level_from_distinct_spectral_shapes() {
        let mut rgb = [[0.02; 3]; 4];
        for (row, d) in rgb.iter_mut().zip(GrainTextureProfile::LAGS) {
            // Independent squared-exponential covariance of length 2 pixels.
            let corr = |lag: usize| (-(lag as f32).powi(2) / 8.0).exp();
            row[1] = 0.05 * (1.0 - (4.0 * corr(d) - corr(2 * d)) / 3.0).sqrt();
        }
        assert_eq!(fit(&rgb, 0), (0.02, 0.5));
        let (rms, period) = fit(&rgb, 1);
        assert!((rms - 0.05).abs() < 0.005, "{rms}");
        assert!((2.5..=4.5).contains(&period), "{period}");
    }
}
