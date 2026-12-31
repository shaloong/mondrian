//! Stateless, bidirectional correspondence between two complete working frames.
//!
//! Inputs have straight coverage and a common actual pixel grid. Pixel centers
//! are integer indices. A direction names the frame in which the query lives.
//! Confidence is local to the pair, never a promise about a longer trajectory.

mod guide;
mod matching;
mod sample;
mod smoothing;
pub use smoothing::FlowSmoothing;
#[cfg(test)]
mod tests;

use guide::Guide;
use matching::Node;
use std::fmt;

const MAX_LEVELS: usize = 6;
const HALO: usize = 3;
const MAX_EDGE: u32 = 16_384;
const FRACTIONS: i32 = 16;
type Pixel = [f32; 4];

/// How to initialize local flow before the final subpixel fit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FlowAlgorithm {
    /// Propagate multiple local block hypotheses through the pyramid.
    #[default]
    PyramidalBlock,
    /// Recover camera translation through the pyramid, then fit local
    /// Lucas–Kanade corrections. Cheaper for pans, less tolerant of
    /// independently moving objects with large relative displacements.
    TranslationLucasKanade,
}

/// Backend-independent work after updating the consensus translation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlowSearch {
    #[default]
    ConsensusOnly,
    Block,
    TranslationRefinement,
}

impl FlowSearch {
    pub fn produces_grid(self) -> bool {
        match self {
            Self::ConsensusOnly => false,
            Self::Block | Self::TranslationRefinement => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Backward,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    /// Endpoint minus origin, in actual-grid pixels.
    pub displacement: [f32; 2],
    /// Includes appearance, support and round-trip consistency.
    pub confidence: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unavailable {
    Cut,
    Outside,
    Ambiguous,
    Occluded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowError {
    InvalidExtent,
    InvalidDetail,
    InvalidCoefficients,
    InvalidFrame,
    Budget { required: u64, available: u64 },
    Allocation,
    Canceled,
}

impl fmt::Display for FlowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match *self {
            Self::InvalidExtent => "invalid motion analysis dimensions",
            Self::InvalidDetail => "motion detail must be between 5 and 100",
            Self::InvalidCoefficients => "invalid working-space luminance coefficients",
            Self::InvalidFrame => "motion analysis needs two full, finite working frames",
            Self::Budget { required, available } => {
                return write!(
                    f,
                    "motion analysis requires {required} bytes, {available} available"
                )
            }
            Self::Allocation => "motion analysis allocation failed",
            Self::Canceled => "motion analysis canceled",
        };
        f.write_str(message)
    }
}

impl std::error::Error for FlowError {}

/// Per-level support of the bounded five-by-five matcher. The neighborhood
/// changes the distance between probes, never the number of candidate reads.
/// Differencing always uses a one-pixel baseline at the selected locations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MatchSupport {
    inner: u16,
    outer: u16,
    compensate: bool,
}

impl Default for MatchSupport {
    fn default() -> Self {
        Self { inner: 1, outer: 2, compensate: false }
    }
}

impl MatchSupport {
    /// Width of the full-resolution neighborhood including the derivative
    /// samples. Symmetric sampling rounds each radius to the closest texel.
    pub fn new(width: u16, compensate: bool) -> Option<Self> {
        (4..=1000).contains(&width).then(|| Self {
            inner: width / 4,
            outer: (width - 1) / 2,
            compensate,
        })
    }

    /// Inner and outer radii of the five symmetric taps on each axis.
    pub fn radii(self) -> [u32; 2] {
        [u32::from(self.inner), u32::from(self.outer)]
    }

    pub fn compensates_brightness(self) -> bool {
        self.compensate
    }

    fn coarser(self) -> Self {
        Self {
            inner: self.inner.div_ceil(2).max(1),
            outer: self.outer.div_ceil(2).max(2),
            ..self
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Level {
    support: MatchSupport,
    search: FlowSearch,
    width: usize,
    height: usize,
    stride: usize,
    step: usize,
    columns: usize,
    rows: usize,
    offset: usize,
}

impl Level {
    fn new([width, height]: [usize; 2], step: usize, offset: usize) -> Self {
        Self {
            support: MatchSupport::default(),
            search: FlowSearch::default(),
            width,
            height,
            stride: width + HALO * 2,
            step,
            columns: (width - 1).div_ceil(step) + 1,
            rows: (height - 1).div_ceil(step) + 1,
            offset,
        }
    }
    fn area(self) -> usize {
        self.stride * (self.height + 2 * HALO)
    }
    fn len(self) -> usize {
        self.rows * self.columns
    }
    fn consensus_radius(self) -> i32 {
        let bound = if self.offset == 0 { 16 } else { 4 };
        bound.min((self.width.min(self.height) / 2) as i32)
    }
    fn index(self, x: usize, y: usize) -> usize {
        (y + HALO) * self.stride + x + HALO
    }
    fn point(self, x: usize, y: usize) -> [i32; 2] {
        [
            (x * self.step).min(self.width - 1) as i32,
            (y * self.step).min(self.height - 1) as i32,
        ]
    }
    fn contains(self, [x, y]: [i32; 2]) -> bool {
        (x as usize) < self.width && (y as usize) < self.height
    }
}

/// Exact heap payloads for one CPU solve. Excludes borrowed input, caller's
/// output, allocator bookkeeping and fixed-size stack locals.
#[derive(Clone, Copy, Debug)]
pub struct FlowPlan {
    smoothing: FlowSmoothing,
    levels: [Level; MAX_LEVELS],
    depth: usize,
    cells: usize,
    peak: u64,
    work: u64,
}

/// Per-level layout, finest first. The guide image has a three-pixel halo.
/// Both execution backends derive bounds and sampling from this plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlowLevel {
    pub support: MatchSupport,
    pub search: FlowSearch,
    pub extent: [u32; 2],
    pub grid: [u32; 2],
    pub step: u32,
    pub consensus_radius: u32,
}

impl FlowPlan {
    pub fn levels(&self) -> impl ExactSizeIterator<Item = FlowLevel> + DoubleEndedIterator + '_ {
        self.levels[..self.depth].iter().map(|level| FlowLevel {
            support: level.support,
            search: level.search,
            extent: [level.width as u32, level.height as u32],
            grid: [level.columns as u32, level.rows as u32],
            step: level.step as u32,
            consensus_radius: level.consensus_radius() as u32,
        })
    }

    pub fn new(extent: [u32; 2], detail: u8) -> Result<Self, FlowError> {
        Self::with_algorithm(extent, detail, FlowAlgorithm::default())
    }

    pub fn with_algorithm(
        extent: [u32; 2],
        detail: u8,
        algorithm: FlowAlgorithm,
    ) -> Result<Self, FlowError> {
        if !extent.iter().all(|d| (1..=MAX_EDGE).contains(d)) {
            return Err(FlowError::InvalidExtent);
        }
        if !(5..=100).contains(&detail) {
            return Err(FlowError::InvalidDetail);
        }
        let mut levels = [Level::default(); MAX_LEVELS];
        let mut shape = extent.map(|n| n as usize);
        let step = 2 + (100 - detail as usize) * 6 / 95;
        let mut cells = 0;
        let mut depth = 0;
        loop {
            let mut level = Level::new(shape, step.min(if depth == 0 { 8 } else { 4 }), cells);
            level.search = match algorithm {
                FlowAlgorithm::PyramidalBlock => FlowSearch::Block,
                FlowAlgorithm::TranslationLucasKanade if depth == 0 => {
                    FlowSearch::TranslationRefinement
                }
                FlowAlgorithm::TranslationLucasKanade => FlowSearch::ConsensusOnly,
            };
            levels[depth] = level;
            depth += 1;
            cells += level.area();
            if depth == MAX_LEVELS || shape[0].min(shape[1]) < 24 {
                break;
            }
            shape = shape.map(|d| d.div_ceil(2));
        }
        let mut nodes = 0;
        let mut work = 0;
        for (i, level) in levels[..depth].iter().enumerate() {
            let diameter = 2 * level.consensus_radius() as u64 + 1;
            work += 2 * (diameter * diameter + 25) * 16 * 16;
            let candidates = match level.search {
                FlowSearch::ConsensusOnly => continue,
                FlowSearch::TranslationRefinement => 2,
                FlowSearch::Block if i + 1 == depth => 81,
                FlowSearch::Block => 19,
            };
            let parent = levels[..depth]
                .get(i + 1)
                .filter(|p| p.search.produces_grid())
                .map_or(0, |p| p.len());
            nodes = nodes.max(2 * (level.len() + parent));
            work += 2 * level.len() as u64 * (candidates + 1) * 25;
        }
        let peak =
            2 * cells as u64 * size_of::<Guide>() as u64 + nodes as u64 * size_of::<Node>() as u64;
        Ok(Self {
            smoothing: FlowSmoothing::default(),
            levels,
            depth,
            cells,
            peak,
            work,
        })
    }

    /// Set the guide neighborhood on a new analysis plan without rebuilding
    /// pyramid geometry. Coarser levels still see at least a 5x5 footprint.
    pub fn with_match_support(mut self, mut support: MatchSupport) -> Self {
        for level in &mut self.levels[..self.depth] {
            level.support = support;
            support = support.coarser();
        }
        self
    }

    /// Apply the same regularizer to either solver's final grid.
    pub fn with_smoothing(mut self, smoothing: FlowSmoothing) -> Self {
        self.smoothing = smoothing;
        self
    }

    pub fn smoothing(&self) -> FlowSmoothing {
        self.smoothing
    }

    pub fn peak_bytes(&self) -> u64 {
        self.peak
    }
    pub fn retained_bytes(&self) -> u64 {
        2 * self.levels[0].len() as u64 * size_of::<Node>() as u64
    }
    /// Upper bound on matching and local refinement taps for both directions.
    pub fn work_units(&self) -> u64 {
        // The optional cross samples add five reads per 25-probe comparison.
        let matching = if self.levels[0].support.compensate {
            self.work + self.work.div_ceil(5)
        } else {
            self.work
        };
        matching + 2 * self.levels[0].len() as u64 * 5 * u64::from(self.smoothing.iterations())
    }

    /// The cancellation callback is polled between bounded groups of pixels
    /// or search nodes. Errors never publish a partially estimated field.
    pub fn estimate<'a>(
        &self,
        first: &'a [Pixel],
        second: &'a [Pixel],
        luma: [f32; 3],
        budget: u64,
        mut canceled: impl FnMut() -> bool,
    ) -> Result<FlowPair<'a>, FlowError> {
        let base = self.levels[0];
        let pixels = base.width * base.height;
        if first.len() != pixels || second.len() != pixels {
            return Err(FlowError::InvalidFrame);
        }
        if luma.iter().any(|v| !v.is_finite() || v.abs() > 2.)
            || (luma.iter().sum::<f32>() - 1.).abs() > 0.001
        {
            return Err(FlowError::InvalidCoefficients);
        }
        if budget < self.peak {
            return Err(FlowError::Budget { required: self.peak, available: budget });
        }
        check(&mut canceled)?;
        let (a, hist_a) = guide::pyramid(self, first, luma, &mut canceled)?;
        let (b, hist_b) = guide::pyramid(self, second, luma, &mut canceled)?;
        let mut fields = [Vec::new(), Vec::new()];
        let mut dominant = [[0, 0]; 2];
        for i in (0..self.depth).rev() {
            let level = self.levels[i];
            let range = level.offset..level.offset + level.area();
            let views = [&a[range.clone()], &b[range]];
            let mut next = [Vec::new(), Vec::new()];
            for k in 0..2 {
                dominant[k] = matching::translation(
                    level,
                    views[k],
                    views[k ^ 1],
                    dominant[k],
                    &mut canceled,
                )?;
                if !level.search.produces_grid() {
                    continue;
                }
                let parent =
                    (!fields[k].is_empty()).then(|| (self.levels[i + 1], fields[k].as_slice()));
                next[k] = matching::solve(
                    level,
                    views[k],
                    views[k ^ 1],
                    parent,
                    dominant[k],
                    &mut canceled,
                )?;
            }
            fields = next;
        }
        check(&mut canceled)?;
        let cut = guide::is_cut(&hist_a, &hist_b, &fields, &mut canceled)?;
        if !cut {
            for (nodes, camera) in fields.iter_mut().zip(dominant) {
                self.smoothing.apply(base, nodes, camera, &mut canceled)?;
            }
        }
        check(&mut canceled)?;
        Ok(FlowPair {
            level: base,
            fields,
            frames: [first, second],
            luma,
            cut,
        })
    }
}

#[derive(Debug)]
pub struct FlowPair<'a> {
    level: Level,
    fields: [Vec<Node>; 2],
    frames: [&'a [Pixel]; 2],
    luma: [f32; 3],
    cut: bool,
}

impl FlowPair<'_> {
    pub fn is_cut(&self) -> bool {
        self.cut
    }
    pub fn extent(&self) -> [u32; 2] {
        [self.level.width as u32, self.level.height as u32]
    }
}

fn reserve<T>(len: usize) -> Result<Vec<T>, FlowError> {
    let mut out = Vec::new();
    out.try_reserve_exact(len).map_err(|_| FlowError::Allocation)?;
    Ok(out)
}

fn check(cancel: &mut impl FnMut() -> bool) -> Result<(), FlowError> {
    if cancel() {
        Err(FlowError::Canceled)
    } else {
        Ok(())
    }
}
