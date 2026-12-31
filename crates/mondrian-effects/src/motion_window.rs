//! Strictly ordered temporal neighbors for full-grid motion analysis.
//! Every sample retains the current subframe phase. Clipped endpoints are
//! represented once, irrespective of how much exposure falls on them.
use crate::{EffectFrameContext, EffectTemporalInputExtent, EffectTemporalSpan};
use mondrian_core::{TimelineTime, TimelineTimeError};

pub const MAX_FRAMES: usize = 15;

#[cfg(test)]
mod graph_tests;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MotionWindow {
    shifts: Box<[TimelineTime]>,
    current: usize,
}

impl MotionWindow {
    pub(crate) fn resolve(
        frame: EffectFrameContext,
        time: TimelineTime,
        past: usize,
        future: usize,
    ) -> Result<Self, TimelineTimeError> {
        let range = frame.available_range();
        if past.saturating_add(future) >= MAX_FRAMES || !range.contains(time)? {
            return Err(TimelineTimeError::Overflow);
        }
        let fps = frame.frame_rate();
        let mut shifts = Vec::with_capacity(past + future + 1);
        for n in -(past as i64)..=future as i64 {
            let delta = TimelineTime::new(
                fps.den.checked_mul(n).ok_or(TimelineTimeError::Overflow)?,
                fps.num,
            )?;
            if range.contains(time.checked_add(delta)?)? {
                shifts.push(delta);
            }
        }
        let current = shifts.partition_point(|v| *v < TimelineTime::ZERO);
        Ok(Self { shifts: shifts.into_boxed_slice(), current })
    }

    pub fn shifts(&self) -> &[TimelineTime] {
        &self.shifts
    }
    pub fn current(&self) -> usize {
        self.current
    }

    pub(crate) fn extent(&self) -> EffectTemporalInputExtent {
        let past = TimelineTime::ZERO
            .checked_sub(self.shifts[0])
            .expect("exact small motion window");
        let future = self.shifts[self.shifts.len() - 1];
        let span = |v: TimelineTime| {
            if v.is_zero() {
                EffectTemporalSpan::None
            } else {
                EffectTemporalSpan::Finite(v)
            }
        };
        EffectTemporalInputExtent { past: span(past), future: span(future) }
    }
}

use crate::dense_flow::{FlowError, FlowPlan};
use crate::{motion_blur::MotionBlurGrade, motion_deblur::MotionDeblurGrade};
type Pixel = [f32; 4];

#[derive(Debug)]
pub enum IntegrationError<E> {
    Checkpoint(E),
    Analysis(FlowError),
    InvalidWindow,
}

/// Owning representation for a frozen temporal command. The scalar renderer
/// only borrows the original node, with no additional heap allocation.
#[derive(Clone, Debug)]
pub enum MotionGrade {
    Blur(std::sync::Arc<MotionBlurGrade>),
    Deblur(std::sync::Arc<MotionDeblurGrade>),
}

impl MotionGrade {
    pub fn filter(&self) -> MotionFilter<'_> {
        match self {
            Self::Blur(g) => MotionFilter::Blur(g),
            Self::Deblur(g) => MotionFilter::Deblur(g),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum MotionFilter<'a> {
    Blur(&'a MotionBlurGrade),
    Deblur(&'a MotionDeblurGrade),
}

#[derive(Clone, Copy)]
pub struct Pair<'a> {
    pub from: usize,
    pub to: usize,
    pub phases: &'a [f32],
    pub decay: f32,
}

impl<'a> MotionFilter<'a> {
    pub fn window(self) -> &'a MotionWindow {
        match self {
            Self::Blur(g) => g.window(),
            Self::Deblur(g) => g.window(),
        }
    }
    pub fn luma(self) -> [f32; 3] {
        match self {
            Self::Blur(g) => g.luma(),
            Self::Deblur(g) => g.luma(),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Blur(_) => "motion_blur",
            Self::Deblur(_) => "motion_deblur",
        }
    }
    pub fn detail(self) -> u8 {
        match self {
            Self::Blur(g) => g.detail(),
            Self::Deblur(g) => g.detail(),
        }
    }
    pub fn scratch_bytes(self, extent: [u32; 2]) -> Result<u64, FlowError> {
        let p = FlowPlan::new(extent, self.detail())?;
        Ok(p.peak_bytes() + u64::from(extent[0]) * u64::from(extent[1]) * 16)
    }
    /// Nearest to farthest, first past then future. Exposure walks adjacent
    /// segments. Reconstruction always registers directly to the center to
    /// avoid composition drift across occlusions and variable velocity.
    pub fn pairs(self) -> impl ExactSizeIterator<Item = Pair<'a>> {
        let window = self.window();
        let current = window.current();
        (0..window.shifts().len() - 1).map(move |i| match self {
            Self::Blur(g) => {
                let segment = &g.segments()[i];
                Pair {
                    from: segment.from(),
                    to: segment.to(),
                    phases: segment.phases(),
                    decay: 1.,
                }
            }
            Self::Deblur(_) => {
                let to = if i < current { current - 1 - i } else { i + 1 };
                Pair {
                    from: current,
                    to,
                    phases: &[],
                    decay: 1. / current.abs_diff(to) as f32,
                }
            }
        })
    }
    pub(crate) fn frame<E>(
        self,
        extent: [u32; 2],
        frames: &[&[Pixel]],
        budget: u64,
        mut checkpoint: impl FnMut() -> Result<(), E>,
    ) -> Result<Vec<Pixel>, IntegrationError<E>> {
        use IntegrationError::{Analysis, Checkpoint, InvalidWindow};
        let plan = FlowPlan::new(extent, self.detail()).map_err(Analysis)?;
        let required = self.scratch_bytes(extent).map_err(Analysis)?;
        if budget < required {
            return Err(Analysis(FlowError::Budget { required, available: budget }));
        }
        let len = extent[0] as usize * extent[1] as usize;
        if frames.len() != self.window().shifts().len() || frames.iter().any(|f| f.len() != len) {
            return Err(InvalidWindow);
        }
        checkpoint().map_err(Checkpoint)?;
        let current = frames[self.window().current()];
        let mut delta = Vec::new();
        delta.try_reserve_exact(len).map_err(|_| Analysis(FlowError::Allocation))?;
        for row in current.chunks(4096) {
            checkpoint().map_err(Checkpoint)?;
            delta.resize(delta.len() + row.len(), [0.; 4]);
        }
        let mut stopped = [false; 2];
        for segment in self.pairs() {
            let side = usize::from(segment.from < segment.to);
            if stopped[side] {
                continue;
            }
            let mut cancel = None;
            let endpoint = frames[segment.to];
            let flow = plan.estimate(
                frames[segment.from],
                endpoint,
                self.luma(),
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
            if matches!(self, Self::Blur(_)) && segment.phases.is_empty() {
                continue;
            }
            for (i, pixel) in delta.iter_mut().enumerate() {
                if i % 256 == 0 {
                    checkpoint().map_err(Checkpoint)?;
                }
                let p = [i as u32 % extent[0], i as u32 / extent[0]];
                match self {
                    Self::Blur(_) => crate::motion_blur::integrate(
                        &pair,
                        p,
                        segment.phases,
                        crate::motion_blur::associated(current[i]),
                        endpoint[i],
                        pixel,
                    ),
                    Self::Deblur(grade) => {
                        if let Some(value) = grade.correction(&pair, p, current, segment.decay) {
                            for k in 0..4 {
                                pixel[k] += value[k];
                            }
                        }
                    }
                }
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
            *pixel = match self {
                Self::Blur(grade) => {
                    crate::motion_blur::resolve(current[i], *pixel, grade.samples())
                        .map_err(Analysis)?
                }
                Self::Deblur(grade) => grade.resolve(current[i], *pixel),
            };
        }
        checkpoint().map_err(Checkpoint)?;
        Ok(delta)
    }
}

impl crate::EffectRenderOp {
    pub(crate) fn motion_filter(&self) -> Option<MotionFilter<'_>> {
        match self {
            Self::MotionBlur { grade } => Some(MotionFilter::Blur(grade)),
            Self::MotionDeblur { grade } => Some(MotionFilter::Deblur(grade)),
            _ => None,
        }
    }
    pub(crate) fn motion_grade(&self) -> Option<MotionGrade> {
        match self {
            Self::MotionBlur { grade } => Some(MotionGrade::Blur(grade.clone())),
            Self::MotionDeblur { grade } => Some(MotionGrade::Deblur(grade.clone())),
            _ => None,
        }
    }
}
