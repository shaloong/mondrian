//! Reconstruct blurred observations with registered, independently sharper
//! neighbors. A local, regularized PSF fit must explain the observation before
//! a prior is allowed to influence the current pixel.
use crate::dense_flow::{Direction, FlowAlgorithm, FlowError, FlowPair};
use crate::motion_window::{IntegrationError, MotionFilter, MotionWindow};
use crate::EffectFrameContext;
use mondrian_core::TimelineTime;
use std::hash::{Hash, Hasher};

#[cfg(test)]
mod tests;

type Pixel = [f32; 4];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    Standard,
    HighQuality,
}

#[derive(Debug, Clone, Copy)]
pub struct Deblur {
    pub duration: i64,
    pub method: Method,
    pub strength: f32,
    pub sensitivity: f32,
}

#[derive(Debug, Clone)]
pub struct MotionDeblurGrade {
    controls: Deblur,
    luma: [f32; 3],
    window: MotionWindow,
    algorithm: FlowAlgorithm,
}

impl MotionDeblurGrade {
    pub fn new(
        controls: Deblur,
        frame: EffectFrameContext,
        time: TimelineTime,
        luma: [f32; 3],
    ) -> Result<Option<Self>, &'static str> {
        if !(1..=3).contains(&controls.duration)
            || !(0.0..=200.).contains(&controls.strength)
            || !(0.0..=100.).contains(&controls.sensitivity)
        {
            return Err("motion deblur control outside the authored range");
        }
        if luma.iter().any(|v| !v.is_finite() || v.abs() > 2.)
            || (luma.iter().sum::<f32>() - 1.).abs() > 0.001
        {
            return Err("motion deblur requires working RGB luminance");
        }
        let radius = controls.duration as usize;
        let window = MotionWindow::resolve(frame, time, radius, radius)
            .map_err(|_| "invalid motion deblur owner or offsets")?;
        if window.shifts().len() == 1 || controls.strength == 0. || controls.sensitivity == 0. {
            return Ok(None);
        }
        Ok(Some(Self {
            controls,
            luma,
            window,
            algorithm: FlowAlgorithm::default(),
        }))
    }
    pub fn window(&self) -> &MotionWindow {
        &self.window
    }
    pub fn luma(&self) -> [f32; 3] {
        self.luma
    }
    pub fn with_algorithm(mut self, algorithm: FlowAlgorithm) -> Self {
        self.algorithm = algorithm;
        self
    }
    pub fn algorithm(&self) -> FlowAlgorithm {
        self.algorithm
    }
    pub fn detail(&self) -> u8 {
        match self.controls.method {
            // A seven-pixel analysis pitch pools observations across the
            // short PSF. The high-quality five-pixel pitch resolves smaller
            // layers without fitting independent vectors to blurred taps.
            Method::Standard => 20,
            Method::HighQuality => 40,
        }
    }
    pub fn axes(&self) -> u32 {
        match self.controls.method {
            Method::Standard => 2,
            Method::HighQuality => AXES.len() as u32,
        }
    }
    pub(crate) fn estimated_cost(&self) -> u32 {
        let spacing = 2 + (100 - self.detail() as u32) * 6 / 95;
        (180 + 1000 / (spacing * spacing) + self.axes() * 80)
            * (self.window.shifts().len() as u32 - 1)
    }
    pub fn scratch_bytes(&self, extent: [u32; 2]) -> Result<u64, FlowError> {
        MotionFilter::Deblur(self).scratch_bytes(extent)
    }
    pub(crate) fn hash_controls(&self, state: &mut impl Hasher) {
        self.controls.duration.hash(state);
        self.controls.method.hash(state);
        self.controls.strength.to_bits().hash(state);
        self.controls.sensitivity.to_bits().hash(state);
        self.luma.map(f32::to_bits).hash(state);
        self.window.hash(state);
        self.algorithm.hash(state);
    }
    /// Host-resolved values are passed as-is to the device. The two thresholds
    /// are dimensionless ratios; brightness scaling should not create evidence.
    pub fn thresholds(&self) -> [f32; 2] {
        let strictness = 1. - self.controls.sensitivity * 0.01;
        [1. + strictness * 0.36, 0.42 + strictness * 0.5]
    }
    pub fn gain(&self) -> f32 {
        self.controls.strength * 0.01
    }
}

pub(crate) fn author_time_extent(
    effect: &crate::EffectNode,
    frame: Option<EffectFrameContext>,
) -> crate::EffectTemporalInputExtent {
    use crate::{EffectTemporalInputExtent as Extent, EffectTemporalSpan as Span};
    use mondrian_core::PropertyValue;
    let value = |key: &str| {
        let id = crate::EffectType::MotionDeblur.parameter_id(key).ok()?;
        if crate::auto_correct::parameter_is_animated(effect, &id) {
            return None;
        }
        effect.evaluate_parameter(&id, TimelineTime::ZERO)
    };
    if ["strength", "sensitivity"]
        .iter()
        .any(|name| matches!(value(name), Some(PropertyValue::Float(0.))))
    {
        return Extent::CURRENT_FRAME;
    }
    let Some(frame) = frame else {
        return Extent::UNBOUNDED;
    };
    let count = match value("duration") {
        Some(PropertyValue::Int(n @ 1..=3)) => n,
        _ => 3,
    };
    let fps = frame.frame_rate();
    let span = fps
        .den
        .checked_mul(count)
        .and_then(|n| TimelineTime::new(n, fps.num).ok())
        .map(|v| Span::Finite(v.min(frame.available_range().duration)))
        .unwrap_or(Extent::UNBOUNDED.past);
    Extent { past: span, future: span }
}

const CROSS: [[i32; 2]; 5] = [[0, 0], [-1, 0], [1, 0], [0, -1], [0, 1]];
const AXES: [[i32; 2]; 6] = [[1, 0], [0, 1], [1, 1], [1, -1], [2, 0], [0, 2]];

#[inline]
fn light(c: Pixel, [r, g, b]: [f32; 3]) -> f32 {
    c[0] * r + c[1] * g + c[2] * b
}

#[inline]
fn supported(pixel: Pixel, a: f32) -> bool {
    (pixel[3] - a).abs() <= a * 0.125 && pixel[..3].iter().all(|v| v.abs() < 1.0e12)
}

impl MotionDeblurGrade {
    // A translation is frozen over this tiny cross so the PSF cannot explain
    // away a loss of detail by following independently displaced taps.
    pub(super) fn correction(
        &self,
        pair: &FlowPair<'_>,
        p: [u32; 2],
        current: &[Pixel],
        decay: f32,
    ) -> Option<Pixel> {
        let [w, h] = pair.extent();
        let [x, y] = p;
        if x == 0 || y == 0 || x + 1 >= w || y + 1 >= h {
            return None;
        }
        let center = current[(y * w + x) as usize];
        let a = center[3];
        if a < 0.02 || !supported(center, a) {
            return None;
        }
        let (motion, prior) = pair.warp(Direction::Forward, p).ok()?;
        if !supported(prior, a) {
            return None;
        }
        let q = [
            x as f32 + motion.displacement[0],
            y as f32 + motion.displacement[1],
        ];
        let sample = |i: i32, j: i32| {
            let pixel = pair.sample(Direction::Forward, [q[0] + i as f32, q[1] + j as f32]).ok()?;
            supported(pixel, a).then_some(pixel)
        };
        let mut residual = [0.; 5];
        let mut sharp = [0.; 5];
        let mut baseline = 0.;
        let mut observed_energy = 0.;
        let mut prior_energy = 0.;
        for (i, [u, v]) in CROSS.into_iter().enumerate() {
            let observed = current[((y as i32 + v) as u32 * w + (x as i32 + u) as u32) as usize];
            if !supported(observed, a) {
                return None;
            }
            let neighbor = if i == 0 { prior } else { sample(u, v)? };
            sharp[i] = light(neighbor, self.luma);
            let value = light(observed, self.luma);
            residual[i] = value - sharp[i];
            baseline += residual[i] * residual[i];
            let contrast = sharp[i] - sharp[0];
            let local = value - (sharp[0] + residual[0]);
            observed_energy += local * local;
            prior_energy += contrast * contrast;
        }
        let [contrast_ratio, fit_ratio] = self.thresholds();
        if baseline < 1e-9 || prior_energy <= observed_energy * contrast_ratio + 1e-8 {
            return None;
        }
        let mut best = baseline * fit_ratio;
        let mut model = None;
        'axis: for &[dx, dy] in &AXES[..self.axes() as usize] {
            let mut dd = 0.;
            let mut rd = 0.;
            let mut diffusion = [0.; 4];
            for (i, [u, v]) in CROSS.into_iter().enumerate() {
                let Some(left) = sample(u - dx, v - dy) else {
                    continue 'axis;
                };
                let Some(right) = sample(u + dx, v + dy) else {
                    continue 'axis;
                };
                let d = (light(left, self.luma) + light(right, self.luma)) * 0.5 - sharp[i];
                if i == 0 {
                    diffusion = std::array::from_fn(|k| (left[k] + right[k]) * 0.5 - prior[k]);
                }
                dd += d * d;
                rd += residual[i] * d;
            }
            let lambda = (rd / (dd + 1e-8)).clamp(0., 0.8);
            let score = lambda * (2. * rd - lambda * dd);
            if score > best {
                best = score;
                model = Some((lambda, diffusion));
                // A near-exact fit has less than 0.01% residual energy.
                if best >= baseline * 0.9999 {
                    break;
                }
            }
        }
        let (lambda, diffusion) = model?;
        let confidence = (best / baseline).min(1.) * motion.confidence * decay;
        let k = 1. - lambda;
        let update = k / (k * k + 0.5);
        let mut result = [0.; 4];
        for c in 0..3 {
            // Only the component explained by the PSF may be recovered. In
            // particular, exposure and hue changes are not extra detail.
            let error = (center[c] - prior[c]) - lambda * diffusion[c];
            let raw = (prior[c] - center[c]) + update * error;
            let cap = (lambda * diffusion[c]).abs() * 1.15;
            result[c] = raw.clamp(-cap, cap) * confidence;
        }
        result[3] = confidence;
        Some(result)
    }
    pub(super) fn resolve(&self, mut center: Pixel, delta: Pixel) -> Pixel {
        // Limit the aggregate extrapolation to 20% beyond the supported
        // prior. A weak or distant observation fades into the current frame.
        let amount = self.gain().min(1. + (self.gain() - 1.) * 0.2) / delta[3].max(0.25);
        for c in 0..3 {
            center[c] += delta[c] * amount;
        }
        center
    }
}

/// Input rasters are chronological. The current coverage is unchanged.
pub fn motion_deblur_frame_f32<E>(
    grade: &MotionDeblurGrade,
    extent: [u32; 2],
    frames: &[&[Pixel]],
    budget: u64,
    checkpoint: impl FnMut() -> Result<(), E>,
) -> Result<Vec<Pixel>, IntegrationError<E>> {
    MotionFilter::Deblur(grade).frame(extent, frames, budget, checkpoint)
}
