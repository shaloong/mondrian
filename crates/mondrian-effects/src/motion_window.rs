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

/// Optional contributions at each exact owner time. The guide always comes
/// from the stage input, never from the image being warped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub(crate) struct MotionLayers {
    pub warp: bool,
    pub mask: Option<MaskChannel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub(crate) enum MaskChannel {
    Red = 1,
    Green,
    Blue,
    Alpha,
    Luma,
}
impl MaskChannel {
    fn coverage(self, p: Pixel, y: [f32; 3]) -> f32 {
        let v = match self {
            Self::Luma => p[0] * y[0] + p[1] * y[1] + p[2] * y[2],
            _ => p[self as usize - 1],
        };
        v.clamp(0., 1.)
    }
}

/// A shutter over actual mapped instants, with one solve per adjacent pair.
#[derive(Clone, Debug, PartialEq)]
pub struct InterpolationGrade {
    window: MotionWindow,
    segments: Box<[ExposureSegment]>,
    samples: u32,
    algorithm: Option<crate::dense_flow::FlowAlgorithm>,
    smoothing: crate::dense_flow::FlowSmoothing,
    detail: u8,
    warp: WarpPolicy,
    pub(crate) layers: MotionLayers,
    space: mondrian_core::WorkingColorSpace,
    weights: [f32; 3],
}

#[derive(Clone, Debug, PartialEq)]
struct ExposureSegment {
    from: usize,
    to: usize,
    phases: Box<[f32]>,
}

/// One direction of the field or its reliability at a single pair in time.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub(crate) enum FlowView {
    #[default]
    Result,
    Forward,
    Backward,
    Confidence,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WarpPolicy {
    pub view: FlowView,
    pub support: crate::dense_flow::MatchSupport,
    pub bounds: [f32; 4], // left, bottom, right, top (percent)
    pub error_pixels: f32,
    pub one_sided: bool,
    pub nearest: bool,
}

impl Default for WarpPolicy {
    fn default() -> Self {
        Self {
            view: FlowView::Result,
            support: Default::default(),
            bounds: [0., 0., 100., 100.],
            error_pixels: 1.,
            one_sided: false,
            nearest: false,
        }
    }
}

/// Half-open pixel center bounds resolved once. Percentages are authored
/// bottom-up, while the working raster is addressed from the top.
#[derive(Clone, Copy)]
pub(crate) struct WarpWindow {
    view: FlowView,
    pub bounds: [u32; 4],
    pub limit_squared: f32,
    pub one_sided: bool,
    pub nearest: bool,
}

impl WarpWindow {
    fn diagnostic(self, pair: &crate::dense_flow::FlowPair<'_>, p: [u32; 2]) -> Pixel {
        use crate::dense_flow::Direction;
        let direction = if self.view == FlowView::Backward {
            Direction::Backward
        } else {
            Direction::Forward
        };
        let [l, t, r, b] = self.bounds;
        let motion = if (l..r).contains(&p[0]) && (t..b).contains(&p[1]) {
            pair.warp_with_tolerance(direction, p, self.limit_squared).ok()
        } else {
            None
        };
        let (d, q) = motion.map_or(([0.; 2], 0.), |(m, _)| (m.displacement, m.confidence));
        if self.view == FlowView::Confidence {
            [q, q, q, 1.]
        } else {
            [
                (0.5 + d[0] / 64.).clamp(0., 1.),
                (0.5 + d[1] / 64.).clamp(0., 1.),
                q,
                1.,
            ]
        }
    }
}

impl WarpPolicy {
    fn resolve(self, [w, h]: [u32; 2]) -> WarpWindow {
        let edge = |v: f32, n: u32| (f64::from(v) * f64::from(n) / 100. - 0.5).ceil() as u32;
        let [l, b, r, t] = self.bounds;
        WarpWindow {
            view: self.view,
            bounds: [edge(l, w), edge(100. - t, h), edge(r, w), edge(100. - b, h)],
            limit_squared: self.error_pixels * self.error_pixels,
            one_sided: self.one_sided,
            nearest: self.nearest,
        }
    }
}

impl InterpolationGrade {
    pub(crate) fn with_warp(mut self, warp: WarpPolicy) -> Self {
        self.warp = warp;
        self
    }
    #[cfg(test)]
    pub(crate) fn new(
        shifts: [TimelineTime; 2],
        phase: f32,
        algorithm: crate::dense_flow::FlowAlgorithm,
        detail: u8,
        space: mondrian_core::WorkingColorSpace,
        weights: [f32; 3],
    ) -> Self {
        debug_assert!(shifts[0] < shifts[1] && phase > 0. && phase < 1.);
        Self::from_samples(
            &[(shifts[0], Some(shifts[1]), phase)],
            Some(algorithm),
            detail,
            space,
            weights,
            crate::dense_flow::FlowSmoothing::default(),
        )
    }

    pub(crate) fn from_samples(
        samples: &[(TimelineTime, Option<TimelineTime>, f32)],
        algorithm: Option<crate::dense_flow::FlowAlgorithm>,
        detail: u8,
        space: mondrian_core::WorkingColorSpace,
        weights: [f32; 3],
        smoothing: crate::dense_flow::FlowSmoothing,
    ) -> Self {
        let mut groups = std::collections::BTreeMap::<_, Vec<f32>>::new();
        let mut shifts = Vec::with_capacity(2 * samples.len());
        for &(from, next, phase) in samples {
            let to = next.unwrap_or(from);
            shifts.extend([from, to]);
            groups.entry((from, to)).or_default().push(phase);
        }
        shifts.sort_unstable();
        shifts.dedup();
        let segments = groups
            .into_iter()
            .map(|((from, to), phases)| ExposureSegment {
                from: shifts.binary_search(&from).expect("group start is a window member"),
                to: shifts.binary_search(&to).expect("group end is a window member"),
                phases: phases.into_boxed_slice(),
            })
            .collect();
        Self {
            window: MotionWindow { shifts: shifts.into_boxed_slice(), current: 0 },
            segments,
            samples: samples.len() as u32,
            algorithm,
            smoothing,
            warp: WarpPolicy::default(),
            layers: MotionLayers::default(),
            detail,
            space,
            weights,
        }
    }
    pub fn window(&self) -> &MotionWindow {
        &self.window
    }
    pub fn samples(&self) -> u32 {
        self.samples
    }
    pub(crate) fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            + size_of_val(self.window.shifts())
            + size_of_val(&*self.segments)
            + self.samples as usize * size_of::<f32>()
    }
    pub(crate) fn hash_controls(&self, state: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        self.window.hash(state);
        self.layers.hash(state);
        self.samples.hash(state);
        self.smoothing.hash(state);
        self.warp.bounds.map(f32::to_bits).hash(state);
        self.warp.error_pixels.to_bits().hash(state);
        self.warp.support.hash(state);
        self.warp.view.hash(state);
        self.warp.one_sided.hash(state);
        self.warp.nearest.hash(state);
        for segment in &self.segments {
            segment.from.hash(state);
            segment.to.hash(state);
            segment.phases.len().hash(state);
            for phase in &segment.phases {
                phase.to_bits().hash(state);
            }
        }
        self.detail.hash(state);
        self.space.hash(state);
        self.weights.map(f32::to_bits).hash(state);
        self.algorithm.hash(state);
    }
    pub(crate) fn estimated_cost(&self) -> u32 {
        let spacing = 2 + (100 - u32::from(self.detail)) * 6 / 95;
        let solves = self
            .segments
            .iter()
            .filter(|s| self.algorithm.is_some() && s.from != s.to)
            .count() as u32;
        solves * (128 + (1000 + 10 * self.smoothing.iterations()) / (spacing * spacing))
            + 8 * self.samples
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

impl Pair<'_> {
    /// A linear exposure depends only on total endpoint weights.
    /// Collapse repeated samples once, outside every pixel and dispatch.
    pub fn linear_weights(&self, cut: bool) -> [f32; 2] {
        let end = if cut {
            self.phases.iter().filter(|&&p| p >= 0.5).count() as f64
        } else {
            self.phases.iter().map(|&p| f64::from(p)).sum::<f64>()
        };
        [(self.phases.len() as f64 - end) as f32, end as f32]
    }
}

impl<'a> MotionFilter<'a> {
    fn layers(self) -> MotionLayers {
        if let Self::Interpolate(g) = self {
            g.layers
        } else {
            MotionLayers::default()
        }
    }
    /// Within a temporal step each lane follows the same sorted shift list.
    pub fn input_count(self) -> usize {
        let layers = self.layers();
        self.window().shifts().len()
            * (1 + usize::from(layers.warp) + usize::from(layers.mask.is_some()))
    }
    pub fn picture_index(self, tap: usize) -> usize {
        tap + usize::from(self.layers().warp) * self.window().shifts().len()
    }
    pub fn mask_index(self, tap: usize) -> Option<usize> {
        self.layers()
            .mask
            .map(|_| self.picture_index(tap) + self.window().shifts().len())
    }
    pub fn mask_code(self) -> u32 {
        self.layers().mask.map_or(0, |c| c as u32)
    }
    /// Working-space Y coefficients for mask coverage, independent of motion search weights.
    pub fn mask_luma(self) -> [f32; 3] {
        match self {
            Self::Interpolate(grade) => grade.space.luminance_coefficients(),
            Self::Blur(_) | Self::Deblur(_) => self.luma(),
        }
    }
    fn projection(self, extent: [u32; 2]) -> WarpWindow {
        match self {
            Self::Interpolate(grade) => grade.warp,
            Self::Blur(_) | Self::Deblur(_) => WarpPolicy::default(),
        }
        .resolve(extent)
    }
    /// Pack half-open bounds, round-trip tolerance and reconstruction flags.
    pub fn projection_controls(self, extent: [u32; 2]) -> [[u32; 4]; 2] {
        let warp = self.projection(extent);
        [
            warp.bounds,
            [
                warp.limit_squared.to_bits(),
                u32::from(warp.one_sided),
                u32::from(warp.nearest),
                warp.view as u32,
            ],
        ]
    }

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
            Self::Interpolate(g) => g.algorithm.unwrap_or_default(),
        };
        let plan = FlowPlan::with_algorithm(extent, self.detail(), algorithm)?;
        Ok(match self {
            Self::Interpolate(g) => {
                plan.with_match_support(g.warp.support).with_smoothing(g.smoothing)
            }
            _ => plan,
        })
    }
    pub fn needs_flow(self, pair: &Pair<'_>) -> bool {
        pair.from != pair.to && !matches!(self, Self::Interpolate(g) if g.algorithm.is_none())
    }
    pub fn uses_flow(self) -> bool {
        self.pairs().any(|pair| self.needs_flow(&pair))
    }
    pub fn scratch_bytes(self, extent: [u32; 2]) -> Result<u64, FlowError> {
        let field = if self.uses_flow() {
            self.flow_plan(extent)?.peak_bytes()
        } else {
            0
        };
        if extent.contains(&0) {
            return Err(FlowError::InvalidExtent);
        }
        (u64::from(extent[0]) * u64::from(extent[1]))
            .checked_mul(16)
            .and_then(|n| n.checked_add(field))
            .ok_or(FlowError::InvalidExtent)
    }
    /// Nearest to farthest, first past then future. Exposure walks adjacent
    /// segments. Reconstruction always registers directly to the center to
    /// avoid composition drift across occlusions and variable velocity.
    pub fn pairs(self) -> impl ExactSizeIterator<Item = Pair<'a>> {
        let window = self.window();
        let current = window.current();
        let count = match self {
            Self::Interpolate(g) => g.segments.len(),
            _ => window.shifts().len() - 1,
        };
        (0..count).map(move |i| match self {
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
                from: g.segments[i].from,
                to: g.segments[i].to,
                phases: &g.segments[i].phases,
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
        let plan =
            self.uses_flow().then(|| self.flow_plan(extent)).transpose().map_err(Analysis)?;
        let required = self.scratch_bytes(extent).map_err(Analysis)?;
        if budget < required {
            return Err(Analysis(FlowError::Budget { required, available: budget }));
        }
        let len = (extent[0] as usize).checked_mul(extent[1] as usize).ok_or(InvalidWindow)?;
        if frames.len() != self.input_count() || frames.iter().any(|f| f.len() != len) {
            return Err(InvalidWindow);
        }
        checkpoint().map_err(Checkpoint)?;
        let warp = self.projection(extent);
        let mask_luma = self.mask_luma();
        let current = frames[self.picture_index(self.window().current())];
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
            let endpoint = frames[self.picture_index(segment.to)];
            let origin = frames[self.picture_index(segment.from)];
            let masks = self.layers().mask.map(|channel| {
                (
                    channel,
                    [segment.from, segment.to]
                        .map(|i| frames[self.mask_index(i).expect("mask lane")]),
                )
            });
            if !self.needs_flow(&segment) {
                if warp.view != FlowView::Result {
                    let empty = if warp.view == FlowView::Confidence {
                        [0., 0., 0., 1.]
                    } else {
                        [0.5, 0.5, 0., 1.]
                    };
                    for block in delta.chunks_mut(4096) {
                        checkpoint().map_err(Checkpoint)?;
                        block.fill(empty);
                    }
                    return Ok(delta);
                }
                accumulate_linear(
                    &mut delta,
                    current,
                    origin,
                    endpoint,
                    segment.linear_weights(false),
                    &mut checkpoint,
                )?;
                continue;
            }
            let plan = plan.as_ref().ok_or(InvalidWindow)?;
            let flow = plan.estimate(
                frames[segment.from],
                frames[segment.to],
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
            if warp.view != FlowView::Result {
                for (i, pixel) in delta.iter_mut().enumerate() {
                    if i % 256 == 0 {
                        checkpoint().map_err(Checkpoint)?;
                    }
                    *pixel = warp.diagnostic(&pair, [i as u32 % extent[0], i as u32 / extent[0]]);
                }
                checkpoint().map_err(Checkpoint)?;
                return Ok(delta);
            }
            if pair.is_cut() {
                if let Self::Interpolate(g) = self {
                    if g.samples == 1 {
                        let nearest = if segment.phases[0] >= 0.5 {
                            endpoint
                        } else {
                            origin
                        };
                        for (dst, src) in delta.chunks_mut(4096).zip(nearest.chunks(4096)) {
                            checkpoint().map_err(Checkpoint)?;
                            dst.copy_from_slice(src);
                        }
                        checkpoint().map_err(Checkpoint)?;
                        return Ok(delta);
                    }
                    accumulate_linear(
                        &mut delta,
                        current,
                        origin,
                        endpoint,
                        segment.linear_weights(true),
                        &mut checkpoint,
                    )?;
                    continue;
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
                        crate::motion_blur::ShutterPixel {
                            base: crate::motion_blur::associated(current[i]),
                            pictures: [origin, endpoint],
                            mask: masks.map(|(channel, layers)| {
                                layers.map(|src| channel.coverage(src[i], mask_luma))
                            }),
                            end: endpoint[i],
                            origin: matches!(self, Self::Interpolate(_))
                                .then(|| crate::motion_blur::associated(origin[i])),
                        },
                        warp,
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
                Self::Interpolate(g) => {
                    crate::motion_blur::resolve(current[i], *pixel, g.samples).map_err(Analysis)?
                }
            };
        }
        checkpoint().map_err(Checkpoint)?;
        Ok(delta)
    }
}

/// Exact and frame-mixed taps never require optical flow. Across a cut
/// each tap selects its nearest endpoint before exposure integration.
fn accumulate_linear<E>(
    delta: &mut [Pixel],
    current: &[Pixel],
    origin: &[Pixel],
    endpoint: &[Pixel],
    [low, high]: [f32; 2],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), IntegrationError<E>> {
    use crate::motion_blur::associated;
    for (i, pixel) in delta.iter_mut().enumerate() {
        if i % 256 == 0 {
            checkpoint().map_err(IntegrationError::Checkpoint)?;
        }
        let base = associated(current[i]);
        let a = associated(origin[i]);
        let b = associated(endpoint[i]);
        for k in 0..4 {
            pixel[k] += (a[k] - base[k]) * low + (b[k] - base[k]) * high;
        }
    }
    Ok(())
}

impl crate::EffectGraphNodeKind {
    pub(crate) fn motion_grade(&self) -> Option<MotionGrade> {
        match self {
            Self::MultiSource {
                effect: crate::MultiSourceEffect::GuidedMotion(g), ..
            } => Some(MotionGrade::Interpolate(g.clone())),
            Self::UnaryEffect { op, .. } | Self::DomainEffect { op, .. } => op.motion_grade(),
            _ => None,
        }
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
