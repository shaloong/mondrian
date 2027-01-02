//! Scene-linear noise structure, independent of the synthesis kernel.

use super::{
    EffectFloatFrameView, EffectFrameExtent, GrainCalibrationError, GrainCalibrationWindow,
    MAX_AXIS_SAMPLES, MAX_WINDOWS, MIN_VALID_BLOCKS,
};

/// Native-grid second differences. Values are per-channel RMS, normalised
/// so uncorrelated samples have the same standard deviation at every lag.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GrainTextureProfile {
    pub(crate) extent: EffectFrameExtent,
    pub(crate) residuals: [[f32; 3]; 4],
    pub(crate) valid_lags: usize,
}

impl GrainTextureProfile {
    /// Distances between consecutive pixels of a three-sample stencil.
    pub const LAGS: [usize; 4] = [1, 2, 4, 8];

    /// Native sample extent, independent of proxy or output resolution.
    #[must_use]
    pub fn extent(&self) -> EffectFrameExtent {
        self.extent
    }

    /// Scene-linear RGB residuals, in order of increasing lag.
    #[must_use]
    pub fn residuals(&self) -> &[[f32; 3]] {
        &self.residuals[..self.valid_lags]
    }
}

/// Reject DC and affine ramps with the [1, -2, 1] stencil. Median across
/// windows suppresses local structure missed by the block-frequency test.
/// Work is bounded by 10 windows × 4 lags × 2 axes × 16² samples.
pub(super) fn measure(
    frame: EffectFloatFrameView<'_>,
    windows: &[GrainCalibrationWindow],
    fallback: [f32; 3],
    checkpoint: impl Fn() -> Result<(), GrainCalibrationError>,
) -> Result<GrainTextureProfile, GrainCalibrationError> {
    let width = frame.extent().width() as usize;
    let pixels = frame.pixels();
    let alpha = frame.format().alpha();
    let mut profile = GrainTextureProfile {
        extent: frame.extent(),
        residuals: [[0.0; 3]; 4],
        valid_lags: 0,
    };
    for lag in GrainTextureProfile::LAGS {
        let mut scores = [[0.0_f64; MAX_WINDOWS]; 3];
        let mut count = 0;
        for window in windows {
            checkpoint()?;
            let [left, top] = window.origin.map(|v| v as usize);
            let [w, h] = window.size.map(|v| v as usize);
            let mut energy = [0.0_f64; 3];
            let mut n = 0;
            for (nx, ny, stride) in [
                (w.saturating_sub(2 * lag), h, 1),
                (w, h.saturating_sub(2 * lag), width),
            ] {
                let cols = nx.min(MAX_AXIS_SAMPLES);
                let rows = ny.min(MAX_AXIS_SAMPLES);
                for y in 0..rows {
                    for x in 0..cols {
                        let i = (top + y * ny / rows) * width + left + x * nx / cols;
                        let d = stride * lag;
                        let samples = [pixels[i], pixels[i + d], pixels[i + 2 * d]];
                        if !samples.iter().all(|p| super::usable_sample(p, alpha)) {
                            continue;
                        }
                        for (c, sum) in energy.iter_mut().enumerate() {
                            let [a, b, c] = samples.map(|p| f64::from(p[c]));
                            *sum += (a - 2.0 * b + c).powi(2);
                        }
                        n += 1;
                    }
                }
            }
            if n >= MIN_VALID_BLOCKS {
                for (band, sum) in scores.iter_mut().zip(energy) {
                    band[count] = (sum / (6 * n) as f64).sqrt();
                }
                count += 1;
            }
        }
        if count == 0 {
            break;
        }
        let rgb = scores.map(|mut band| {
            band[..count].sort_unstable_by(f64::total_cmp);
            ((band[(count - 1) / 2] + band[count / 2]) * 0.5) as f32
        });
        if !rgb.into_iter().all(f32::is_finite) {
            break;
        }
        profile.residuals[profile.valid_lags] = rgb;
        profile.valid_lags += 1;
    }
    if profile.valid_lags == 0 {
        profile.residuals[0] = fallback;
        profile.valid_lags = 1;
    }
    Ok(profile)
}
