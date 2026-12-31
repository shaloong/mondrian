//! Finite shutter integration over actual adjacent frame pairs. The same
//! resolved phases drive scalar and device evaluation, including owner edges.
use crate::dense_flow::{Direction, FlowError, FlowPair, FlowPlan};
use crate::motion_window::MotionWindow;
use crate::EffectFrameContext;
use mondrian_core::TimelineTime;
use std::hash::{Hash, Hasher};

#[cfg(test)]
mod graph_tests;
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
    }
    pub(crate) fn estimated_cost(&self) -> u32 {
        let spacing = 2 + (100 - self.detail() as u32) * 6 / 95;
        (120 + 1000 / (spacing * spacing)) * self.segments.len() as u32 + 8 * self.samples()
    }
    pub fn scratch_bytes(&self, extent: [u32; 2]) -> Result<u64, FlowError> {
        let p = FlowPlan::new(extent, self.detail())?;
        Ok(p.peak_bytes() + u64::from(extent[0]) * u64::from(extent[1]) * 16)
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

#[derive(Debug)]
pub enum IntegrationError<E> {
    Checkpoint(E),
    Analysis(FlowError),
    InvalidWindow,
}

#[inline]
fn associated([r, g, b, a]: Pixel) -> Pixel {
    let alpha = a.max(0.);
    [r * alpha, g * alpha, b * alpha, alpha]
}

fn integrate(
    pair: &FlowPair<'_>,
    p: [u32; 2],
    phases: &[f32],
    base: Pixel,
    end: Pixel,
    accum: &mut Pixel,
) {
    let projected = |direction| pair.motion(direction, p).ok();
    let start = projected(Direction::Forward);
    let finish = projected(Direction::Backward);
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
            (start, phase, Direction::Backward),
            (finish, 1. - phase, Direction::Forward),
        ] {
            if let Some(motion) = flow {
                let [dx, dy] = motion.displacement;
                if let Ok(sample) = pair.sample(source, [x - offset * dx, y - offset * dy]) {
                    let factor = (1. - offset) * motion.confidence;
                    let color = associated(sample);
                    for k in 0..4 {
                        weighted[k] += (color[k] - base[k]) * factor;
                    }
                    weight += factor;
                }
            }
        }
        // Fade a single poorly supported observation into the center rather
        // than amplifying arbitrarily weak matches to full coverage.
        let divisor = weight.max(0.25);
        for k in 0..4 {
            accum[k] += weighted[k] / divisor;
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
    mut checkpoint: impl FnMut() -> Result<(), E>,
) -> Result<Vec<Pixel>, IntegrationError<E>> {
    use IntegrationError::{Analysis, Checkpoint, InvalidWindow};
    let plan = FlowPlan::new(extent, grade.detail()).map_err(Analysis)?;
    let required = grade.scratch_bytes(extent).map_err(Analysis)?;
    if budget < required {
        return Err(Analysis(FlowError::Budget { required, available: budget }));
    }
    let len = extent[0] as usize * extent[1] as usize;
    if frames.len() != grade.window.shifts().len() || frames.iter().any(|f| f.len() != len) {
        return Err(InvalidWindow);
    }
    checkpoint().map_err(Checkpoint)?;
    let current = frames[grade.window.current()];
    let mut delta = Vec::new();
    delta.try_reserve_exact(len).map_err(|_| Analysis(FlowError::Allocation))?;
    for row in current.chunks(4096) {
        checkpoint().map_err(Checkpoint)?;
        delta.resize(delta.len() + row.len(), [0.; 4]);
    }
    let mut stopped = [false; 2];
    for segment in grade.segments() {
        let side = usize::from(segment.from < segment.to);
        if stopped[side] {
            continue;
        }
        let mut cancel = None;
        let endpoint = frames[segment.to];
        let flow = plan.estimate(
            frames[segment.from],
            endpoint,
            grade.luma,
            plan.peak_bytes(),
            || {
                cancel = checkpoint().err();
                cancel.is_some()
            },
        );
        if let Some(e) = cancel {
            return Err(Checkpoint(e));
        }
        let pair = flow.map_err(Analysis)?;
        if pair.is_cut() {
            stopped[side] = true;
            continue;
        }
        if segment.phases.is_empty() {
            continue;
        }
        for (i, pixel) in delta.iter_mut().enumerate() {
            if i % 256 == 0 {
                checkpoint().map_err(Checkpoint)?;
            }
            let p = [i as u32 % extent[0], i as u32 / extent[0]];
            integrate(
                &pair,
                p,
                &segment.phases,
                associated(current[i]),
                endpoint[i],
                pixel,
            );
        }
    }
    for (i, pixel) in delta.iter_mut().enumerate() {
        if i % 4096 == 0 {
            checkpoint().map_err(Checkpoint)?;
        }
        if *pixel == [0.; 4] {
            *pixel = current[i];
            continue;
        }
        let base = associated(current[i]);
        let value: Pixel = std::array::from_fn(|k| base[k] + pixel[k] / grade.samples() as f32);
        if value.iter().any(|v| !v.is_finite()) {
            return Err(Analysis(FlowError::InvalidFrame));
        }
        let [r, g, b, a] = value;
        *pixel = if a > 0. {
            [r / a, g / a, b / a, a]
        } else {
            [0.; 4]
        };
    }
    checkpoint().map_err(Checkpoint)?;
    Ok(delta)
}
