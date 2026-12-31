//! Strictly ordered temporal neighbors for full-grid motion analysis.
//! Shutters retain subframe phase. Retiming uses the source grid. Endpoints are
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
    /// Reference raster for the resolve. For retiming this is the lower
    /// source frame and need not coincide with the output time.
    pub fn current(&self) -> usize {
        self.current
    }

    pub(crate) fn extent(&self) -> EffectTemporalInputExtent {
        let past = TimelineTime::ZERO
            .checked_sub(self.shifts[0].min(TimelineTime::ZERO))
            .expect("exact small motion window");
        let future = self.shifts[self.shifts.len() - 1].max(TimelineTime::ZERO);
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

/// A fractional position between two actual stage inputs. Exact frame
/// positions are lowered as direct samples and never allocate a flow field.
#[derive(Clone, Debug)]
pub struct InterpolationGrade {
    window: MotionWindow,
    phase: f32,
    algorithm: crate::dense_flow::FlowAlgorithm,
    detail: u8,
    space: mondrian_core::WorkingColorSpace,
    weights: [f32; 3],
}

impl InterpolationGrade {
    pub(crate) fn new(
        shifts: [TimelineTime; 2],
        phase: f32,
        algorithm: crate::dense_flow::FlowAlgorithm,
        detail: u8,
        space: mondrian_core::WorkingColorSpace,
        weights: [f32; 3],
    ) -> Self {
        debug_assert!(shifts[0] < shifts[1] && phase > 0. && phase < 1.);
        Self {
            window: MotionWindow { shifts: Box::new(shifts), current: 0 },
            phase,
            algorithm,
            detail,
            space,
            weights,
        }
    }
    pub fn window(&self) -> &MotionWindow {
        &self.window
    }
    pub fn phase(&self) -> f32 {
        self.phase
    }
    pub(crate) fn hash_controls(&self, state: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        self.window.hash(state);
        self.phase.to_bits().hash(state);
        self.detail.hash(state);
        self.space.hash(state);
        self.weights.map(f32::to_bits).hash(state);
        self.algorithm.hash(state);
    }
    pub(crate) fn estimated_cost(&self) -> u32 {
        let spacing = 2 + (100 - u32::from(self.detail)) * 6 / 95;
        128 + 1000 / (spacing * spacing)
    }
}

/// Owning representation for a frozen temporal command. The scalar renderer
/// only borrows the original node, with no additional heap allocation.
#[derive(Clone, Debug)]
pub enum MotionGrade {
    Blur(std::sync::Arc<MotionBlurGrade>),
    Deblur(std::sync::Arc<MotionDeblurGrade>),
    Interpolate(std::sync::Arc<InterpolationGrade>),
}

impl MotionGrade {
    pub fn filter(&self) -> MotionFilter<'_> {
        match self {
            Self::Blur(g) => MotionFilter::Blur(g),
            Self::Deblur(g) => MotionFilter::Deblur(g),
            Self::Interpolate(g) => MotionFilter::Interpolate(g),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum MotionFilter<'a> {
    Blur(&'a MotionBlurGrade),
    Deblur(&'a MotionDeblurGrade),
    Interpolate(&'a InterpolationGrade),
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
            Self::Interpolate(g) => g.window(),
        }
    }
    /// User-weighted motion guides need not match the colorimetric Y row.
    /// Validate the original working-space binding separately from the guide.
    pub fn accepts_working_space(self, space: mondrian_core::WorkingColorSpace) -> bool {
        match self {
            Self::Interpolate(g) => g.space == space,
            Self::Blur(_) | Self::Deblur(_) => self.luma() == space.luminance_coefficients(),
        }
    }

    /// Coefficients for correspondence search, never applied to output RGB.
    pub fn luma(self) -> [f32; 3] {
        match self {
            Self::Blur(g) => g.luma(),
            Self::Deblur(g) => g.luma(),
            Self::Interpolate(g) => g.weights,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Blur(_) => "motion_blur",
            Self::Deblur(_) => "motion_deblur",
            Self::Interpolate(_) => "motion_interpolate",
        }
    }
    pub fn detail(self) -> u8 {
        match self {
            Self::Blur(g) => g.detail(),
            Self::Deblur(g) => g.detail(),
            Self::Interpolate(g) => g.detail,
        }
    }
    pub fn flow_plan(self, extent: [u32; 2]) -> Result<FlowPlan, FlowError> {
        let algorithm = match self {
            Self::Blur(g) => g.algorithm(),
            Self::Deblur(g) => g.algorithm(),
            Self::Interpolate(g) => g.algorithm,
        };
        FlowPlan::with_algorithm(extent, self.detail(), algorithm)
    }
    pub fn scratch_bytes(self, extent: [u32; 2]) -> Result<u64, FlowError> {
        let p = self.flow_plan(extent)?;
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
            Self::Interpolate(g) => Pair {
                from: 0,
                to: 1,
                phases: std::slice::from_ref(&g.phase),
                decay: 1.,
            },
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
        let plan = self.flow_plan(extent).map_err(Analysis)?;
        let required = plan.peak_bytes() + u64::from(extent[0]) * u64::from(extent[1]) * 16;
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
                if let Self::Interpolate(g) = self {
                    let nearest = frames[usize::from(g.phase >= 0.5)];
                    for (dst, src) in delta.chunks_mut(4096).zip(nearest.chunks(4096)) {
                        checkpoint().map_err(Checkpoint)?;
                        dst.copy_from_slice(src);
                    }
                    checkpoint().map_err(Checkpoint)?;
                    return Ok(delta);
                }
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
                    Self::Blur(_) | Self::Interpolate(_) => crate::motion_blur::integrate(
                        &pair,
                        p,
                        segment.phases,
                        crate::motion_blur::associated(current[i]),
                        endpoint[i],
                        matches!(self, Self::Interpolate(_)),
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
                Self::Interpolate(_) => {
                    crate::motion_blur::resolve(current[i], *pixel, 1).map_err(Analysis)?
                }
            };
        }
        checkpoint().map_err(Checkpoint)?;
        Ok(delta)
    }
}

impl crate::EffectRenderOp {
    /// These operations own every sample edge, including any zero-offset
    /// read. The ordinary graph input must not be charged a second time.
    pub(crate) fn samples_entire_input(&self) -> bool {
        matches!(self, Self::TemporalFrameResample { .. }) || self.motion_filter().is_some()
    }

    pub(crate) fn motion_filter(&self) -> Option<MotionFilter<'_>> {
        match self {
            Self::MotionBlur { grade } => Some(MotionFilter::Blur(grade)),
            Self::MotionDeblur { grade } => Some(MotionFilter::Deblur(grade)),
            Self::MotionInterpolate { grade } => Some(MotionFilter::Interpolate(grade)),
            _ => None,
        }
    }
    pub(crate) fn motion_grade(&self) -> Option<MotionGrade> {
        match self {
            Self::MotionBlur { grade } => Some(MotionGrade::Blur(grade.clone())),
            Self::MotionDeblur { grade } => Some(MotionGrade::Deblur(grade.clone())),
            Self::MotionInterpolate { grade } => Some(MotionGrade::Interpolate(grade.clone())),
            _ => None,
        }
    }
}
