//! Finite shutter integration over actual adjacent frame pairs. The same
//! resolved phases drive scalar and device evaluation, including owner edges.
use crate::dense_flow::{Direction, FlowAlgorithm, FlowError, FlowPair};
use crate::motion_window::MotionWindow;
use crate::EffectFrameContext;
use mondrian_core::TimelineTime;
use std::hash::{Hash, Hasher};

#[cfg(test)]
mod tests;

pub const SAMPLES_PER_PASS: usize = 16;
type Pixel = [f32; 4];

#[derive(Clone, Copy, Debug)]
pub struct Shutter {
    /// 1 centers the exposure. 2 ends the exposure at the current frame.
    pub control: i64,
    pub angle: f32,
    pub samples: i64,
    pub detail: i64,
}

#[derive(Debug, Clone)]
pub struct Segment {
    from: usize,
    to: usize,
    phases: Box<[f32]>,
}

impl Segment {
    pub fn from(&self) -> usize {
        self.from
    }
    pub fn to(&self) -> usize {
        self.to
    }
    /// Distance in frames from `from` towards `to`, strictly positive.
    pub fn phases(&self) -> &[f32] {
        &self.phases
    }
}

#[derive(Debug, Clone)]
pub struct MotionBlurGrade {
    shutter: Shutter,
    luma: [f32; 3],
    window: MotionWindow,
    algorithm: FlowAlgorithm,
    segments: Box<[Segment]>,
}

impl MotionBlurGrade {
    /// Empty exposures produce no temporal operation. Identity cases request
    /// no neighbors, even if the owner's range has many available frames.
    pub fn new(
        shutter: Shutter,
        frame: EffectFrameContext,
        time: TimelineTime,
        luma: [f32; 3],
    ) -> Result<Option<Self>, &'static str> {
        if !(1..=2).contains(&shutter.control)
            || !(0.0..=5000.).contains(&shutter.angle)
            || !(1..=256).contains(&shutter.samples)
            || !(5..=100).contains(&shutter.detail)
        {
            return Err("motion blur control is outside its authored range");
        }
        if luma.iter().any(|v| !v.is_finite() || v.abs() > 2.)
            || (luma.iter().sum::<f32>() - 1.).abs() > 0.001
        {
            return Err("motion blur requires working RGB luminance");
        }
        if !frame
            .available_range()
            .contains(time)
            .map_err(|_| "invalid motion blur owner range")?
        {
            return Err("motion blur is outside the owner range");
        }
        if shutter.angle == 0. || shutter.samples == 1 {
            return Ok(None);
        }
        let n = shutter.samples;
        let phase = |j: i64| {
            f64::from(shutter.angle) * (2 * j + 1 - shutter.control * n) as f64 / (720. * n as f64)
        };
        let past = (-phase(0)).ceil() as usize;
        let future = phase(n - 1).max(0.).ceil() as usize;
        let window = MotionWindow::resolve(frame, time, past, future)
            .map_err(|_| "motion blur offsets cannot be represented")?;
        if window.shifts().len() == 1 {
            return Ok(None);
        }
        let current = window.current();
        let mut segments = Vec::with_capacity(window.shifts().len() - 1);
        for sign in [-1isize, 1] {
            let count = if sign < 0 {
                current
            } else {
                window.shifts().len() - current - 1
            };
            for index in 0..count {
                let from =
                    current.checked_add_signed(sign * index as isize).expect("clipped window");
                let to = from.checked_add_signed(sign).expect("clipped window");
                let phases = (0..n)
                    .filter_map(|j| {
                        let magnitude = (phase(j) * sign as f64).min(count as f64);
                        let f = magnitude - index as f64;
                        (f > 0. && f <= 1.).then_some(f as f32)
                    })
                    .collect::<Box<[_]>>();
                // Even a gap between sparse shutter samples must propagate
                // a scene barrier before a more distant pair contributes.
                segments.push(Segment { from, to, phases });
            }
        }
        Ok(Some(Self {
            algorithm: FlowAlgorithm::default(),
            shutter,
            luma,
            window,
            segments: segments.into_boxed_slice(),
        }))
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }
    pub fn window(&self) -> &MotionWindow {
        &self.window
    }
    pub fn samples(&self) -> u32 {
        self.shutter.samples as u32
    }
    pub fn with_algorithm(mut self, algorithm: FlowAlgorithm) -> Self {
        self.algorithm = algorithm;
        self
    }
    pub fn algorithm(&self) -> FlowAlgorithm {
        self.algorithm
    }
    pub fn detail(&self) -> u8 {
        self.shutter.detail as u8
    }
    pub fn luma(&self) -> [f32; 3] {
        self.luma
    }

    pub(crate) fn hash_controls(&self, state: &mut impl Hasher) {
        self.shutter.control.hash(state);
        self.shutter.angle.to_bits().hash(state);
        self.shutter.samples.hash(state);
        self.shutter.detail.hash(state);
        self.luma.map(f32::to_bits).hash(state);
        self.window.hash(state);
        self.algorithm.hash(state);
    }
    pub(crate) fn estimated_cost(&self) -> u32 {
        let spacing = 2 + (100 - self.detail() as u32) * 6 / 95;
        (120 + 1000 / (spacing * spacing)) * self.segments.len() as u32 + 8 * self.samples()
    }
    pub fn scratch_bytes(&self, extent: [u32; 2]) -> Result<u64, FlowError> {
        crate::motion_window::MotionFilter::Blur(self).scratch_bytes(extent)
    }
}

pub(crate) fn author_time_extent(
    effect: &crate::EffectNode,
    frame: Option<EffectFrameContext>,
) -> crate::EffectTemporalInputExtent {
    use crate::{EffectTemporalInputExtent as Extent, EffectTemporalSpan as Span};
    use mondrian_core::PropertyValue;
    let value = |key: &str| {
        let id = crate::EffectType::MotionBlur.parameter_id(key).ok()?;
        if crate::auto_correct::parameter_is_animated(effect, &id) {
            return None;
        }
        effect.evaluate_parameter(&id, TimelineTime::ZERO)
    };
    let angle = match value("shutter_angle") {
        Some(PropertyValue::Float(v)) if (0.0..=5000.).contains(&v) => f64::from(v),
        _ => 5000.,
    };
    let n = match value("shutter_samples") {
        Some(PropertyValue::Int(v)) if (1..=256).contains(&v) => v,
        _ => 256,
    };
    if n == 1 || angle == 0. {
        return Extent::CURRENT_FRAME;
    }
    let Some(frame) = frame else {
        return Extent::UNBOUNDED;
    };
    let fps = frame.frame_rate();
    let span = |count: i64| {
        if count == 0 {
            return Span::None;
        }
        fps.den
            .checked_mul(count)
            .and_then(|n| TimelineTime::new(n, fps.num).ok())
            .map(|v| Span::Finite(v.min(frame.available_range().duration)))
            .unwrap_or(Extent::UNBOUNDED.past)
    };
    let centered = span((angle * (n - 1) as f64 / (720. * n as f64)).ceil() as i64);
    let trailing = span((angle * (2 * n - 1) as f64 / (720. * n as f64)).ceil() as i64);
    match value("shutter_control") {
        Some(PropertyValue::Int(1)) => Extent { past: centered, future: centered },
        Some(PropertyValue::Int(2)) => Extent { past: trailing, future: Span::None },
        _ => Extent { past: trailing, future: centered },
    }
}

pub use crate::motion_window::IntegrationError;

#[inline]
pub(super) fn associated([r, g, b, a]: Pixel) -> Pixel {
    let alpha = a.max(0.);
    [r * alpha, g * alpha, b * alpha, alpha]
}

pub(super) struct ShutterPixel<'a> {
    pub pictures: [&'a [Pixel]; 2],
    pub mask: Option<[f32; 2]>,
    pub base: Pixel,
    pub end: Pixel,
    pub origin: Option<Pixel>,
}

pub(super) fn integrate(
    pair: &FlowPair<'_>,
    p: [u32; 2],
    phases: &[f32],
    ShutterPixel { base, end, origin, pictures, mask }: ShutterPixel<'_>,
    warp: crate::motion_window::WarpWindow,
    accum: &mut Pixel,
) {
    let [l, t, r, b] = warp.bounds;
    let inside = p[0] >= l && p[0] < r && p[1] >= t && p[1] < b;
    let projected =
        |direction| pair.warp_with_tolerance(direction, p, warp.limit_squared).ok().map(|(m, _)| m);
    let start = if inside {
        projected(Direction::Forward)
    } else {
        None
    };
    let finish = if inside && !warp.one_sided {
        projected(Direction::Backward)
    } else {
        None
    };
    let [x, y] = p.map(|v| v as f32);
    for &phase in phases {
        if phase == 1. {
            let sample = associated(end);
            for k in 0..4 {
                accum[k] += sample[k] - base[k];
            }
            continue;
        }
        let mut weighted = [0.; 4];
        let mut weight = 0.;
        for (flow, offset, source) in [
            (start, phase, pictures[0]),
            (finish, 1. - phase, pictures[1]),
        ] {
            if let Some(motion) = flow {
                let [dx, dy] = motion.displacement;
                let mut location = [x - offset * dx, y - offset * dy];
                if warp.nearest {
                    // Keep the original sampling domain. Rounding must never
                    // bring an off-raster sample back onto the image.
                    if location[0] < 0.
                        || location[1] < 0.
                        || location[0] > (pair.extent()[0] - 1) as f32
                        || location[1] > (pair.extent()[1] - 1) as f32
                    {
                        continue;
                    }
                    location = location.map(|v| (v + 0.5).floor());
                }
                if let Ok(sample) = pair.sample_picture(source, location) {
                    let factor = (1. - offset) * motion.confidence;
                    let color = associated(sample);
                    for k in 0..4 {
                        weighted[k] += (color[k] - base[k]) * factor;
                    }
                    weight += factor;
                }
            }
        }
        // Retiming has no privileged center: for missing confidence use
        // associated frame mixing, not a frozen copy of the lower frame.
        if let Some(near) = origin
            && weight < 0.25
        {
            let missing = 0.25 - weight;
            let far = associated(end);
            for k in 0..4 {
                weighted[k] += (near[k] - base[k]) * (missing * (1. - phase))
                    + (far[k] - base[k]) * (missing * phase);
            }
        }
        // Fade a single poorly supported observation into the center rather
        // than amplifying arbitrarily weak matches to full coverage.
        let divisor = weight.max(0.25);
        let influence = mask.map(|[a, b]| a * (1. - phase) + b * phase);
        for k in 0..4 {
            let projected = weighted[k] / divisor;
            accum[k] += if let (Some(mix), Some(near)) = (influence, origin) {
                let linear =
                    (near[k] - base[k]) * (1. - phase) + (associated(end)[k] - base[k]) * phase;
                linear * (1. - mix) + projected * mix
            } else {
                projected
            };
        }
    }
}

/// A complete, private output is returned only after the final checkpoint.
/// Input rasters are in increasing time order and borrowed throughout.
pub fn motion_blur_frame_f32<E>(
    grade: &MotionBlurGrade,
    extent: [u32; 2],
    frames: &[&[Pixel]],
    budget: u64,
    checkpoint: impl FnMut() -> Result<(), E>,
) -> Result<Vec<Pixel>, IntegrationError<E>> {
    crate::motion_window::MotionFilter::Blur(grade).frame(extent, frames, budget, checkpoint)
}

pub(super) fn resolve(current: Pixel, pixel: Pixel, samples: u32) -> Result<Pixel, FlowError> {
    let base = associated(current);
    let value: Pixel = std::array::from_fn(|k| base[k] + pixel[k] / samples as f32);
    if value.iter().any(|v| !v.is_finite()) {
        return Err(FlowError::InvalidFrame);
    }
    let [r, g, b, a] = value;
    Ok(if a > 0. {
        [r / a, g / a, b / a, a]
    } else {
        [0.; 4]
    })
}
